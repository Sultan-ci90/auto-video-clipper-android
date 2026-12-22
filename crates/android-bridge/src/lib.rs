use std::path::PathBuf;
use std::sync::{mpsc, Mutex, Once};
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use clipper_api::{build_router, spawn_worker, AppState};
use clipper_db::DbPool;
use jni::objects::{JClass, JString};
use jni::sys::jint;
use jni::JNIEnv;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

static LOGGER_INIT: Once = Once::new();
static SERVER_STATE: Mutex<Option<ServerHandle>> = Mutex::new(None);

struct ServerHandle {
    port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Debug, Clone)]
pub struct AndroidServerConfig {
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    pub fonts_dir: PathBuf,
    pub web_dist_dir: PathBuf,
    pub ort_lib_path: Option<PathBuf>,
    pub ffmpeg_bin: Option<PathBuf>,
    pub ffprobe_bin: Option<PathBuf>,
    pub ffmpeg_ld_lib_path: Option<String>,
    pub fontconfig_path: Option<String>,
    pub ssl_cert_file: Option<String>,
    pub ytdlp_bridge_url: Option<String>,
    pub ytdlp_bridge_token: Option<String>,
    pub preferred_port: u16,
}

fn init_logging() {
    LOGGER_INIT.call_once(|| {
        #[cfg(target_os = "android")]
        {
            android_logger::init_once(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Info)
                    .with_tag("AutoClipperRust"),
            );
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .try_init();
        }
    });
}

fn set_env_if_present(key: &str, value: Option<&str>) {
    if let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) {
        std::env::set_var(key, v);
    }
}

fn apply_runtime_env(cfg: &AndroidServerConfig) {
    #[cfg(target_os = "android")]
    std::env::set_var("CLIPPER_PLATFORM", "android");

    if let Some(p) = &cfg.ort_lib_path {
        let s = p.to_string_lossy();
        set_env_if_present("CLIPPER_ORT_DLL", Some(&s));
    }
    if let Some(p) = &cfg.ffmpeg_bin {
        let s = p.to_string_lossy();
        set_env_if_present("CLIPPER_FFMPEG_BIN", Some(&s));
    }
    if let Some(p) = &cfg.ffprobe_bin {
        let s = p.to_string_lossy();
        set_env_if_present("CLIPPER_FFPROBE_BIN", Some(&s));
    }
    set_env_if_present(
        "CLIPPER_FFMPEG_LD_LIBRARY_PATH",
        cfg.ffmpeg_ld_lib_path.as_deref(),
    );
    set_env_if_present("CLIPPER_FONTCONFIG_PATH", cfg.fontconfig_path.as_deref());
    set_env_if_present("CLIPPER_SSL_CERT_FILE", cfg.ssl_cert_file.as_deref());
    set_env_if_present(
        "CLIPPER_YTDLP_BRIDGE_URL",
        cfg.ytdlp_bridge_url.as_deref(),
    );
    set_env_if_present(
        "CLIPPER_YTDLP_BRIDGE_TOKEN",
        cfg.ytdlp_bridge_token.as_deref(),
    );
}

/// Starts the embedded Axum REST/SSE server and single-concurrency worker on a dedicated thread.
/// If a server is already running in this process, returns its already-bound loopback port.
pub fn start_embedded_server(config: AndroidServerConfig) -> Result<u16> {
    init_logging();

    let mut guard = SERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.as_ref() {
        return Ok(existing.port);
    }

    apply_runtime_env(&config);

    let (ready_tx, ready_rx) = mpsc::channel::<Result<u16>>();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let thread = std::thread::Builder::new()
        .name("clipper-embedded-server".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = ready_tx.send(Err(anyhow::anyhow!("failed to build tokio runtime: {err}")));
                    return;
                }
            };

            rt.block_on(async move {
                let startup = async {
                    tokio::fs::create_dir_all(&config.data_dir)
                        .await
                        .with_context(|| {
                            format!("failed to create data dir {}", config.data_dir.display())
                        })?;

                    let db_path = config.data_dir.join("clipper.db");
                    let pool = DbPool::connect_file(&db_path).await.with_context(|| {
                        format!("failed to open sqlite db {}", db_path.display())
                    })?;
                    let repo = pool.repo();

                    let state = AppState::new(
                        repo,
                        config.data_dir,
                        config.models_dir,
                        config.fonts_dir,
                        config.web_dist_dir,
                    );
                    let worker_handle = spawn_worker(state.clone());
                    let router = build_router(state);

                    let listener = match TcpListener::bind(("127.0.0.1", config.preferred_port)).await {
                        Ok(l) => l,
                        Err(_) if config.preferred_port != 0 => {
                            TcpListener::bind(("127.0.0.1", 0))
                                .await
                                .context("failed to bind fallback loopback port")?
                        }
                        Err(e) => return Err(anyhow::anyhow!("failed to bind loopback port: {e}")),
                    };
                    let bound_port = listener.local_addr()?.port();
                    Ok((pool, worker_handle, router, listener, bound_port))
                }
                .await;

                let (pool, worker_handle, router, listener, bound_port) = match startup {
                    Ok(tuple) => tuple,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

                tracing::info!("embedded AutoClipper server listening on http://127.0.0.1:{bound_port}");
                let _ = ready_tx.send(Ok(bound_port));

                let serve_res = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        let _ = shutdown_rx.await;
                        tracing::info!("embedded server shutdown requested");
                    })
                    .await;

                if let Err(err) = serve_res {
                    tracing::error!("embedded HTTP server exited with error: {err}");
                }

                worker_handle.abort();
                pool.close().await;
            });
        })
        .context("failed to spawn embedded server thread")?;

    let bound_port = ready_rx
        .recv()
        .context("embedded server thread exited before reporting readiness")??;

    *guard = Some(ServerHandle {
        port: bound_port,
        shutdown_tx: Some(shutdown_tx),
        thread: Some(thread),
    });

    Ok(bound_port)
}

/// Gracefully shuts down the embedded server thread if it is currently running.
pub fn stop_embedded_server() {
    let handle = {
        let mut guard = SERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };

    if let Some(mut h) = handle {
        if let Some(tx) = h.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(join) = h.thread.take() {
            let _ = join.join();
        }
    }
}

fn read_jstring(env: &mut JNIEnv, input: &JString) -> Option<String> {
    if input.is_null() {
        return None;
    }
    env.get_string(input).ok().map(|s| s.into())
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_autoclipper_android_NativeBridge_startServer(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    models_dir: JString,
    fonts_dir: JString,
    web_dist_dir: JString,
    ort_lib_path: JString,
    ffmpeg_bin: JString,
    ffprobe_bin: JString,
    ffmpeg_ld_lib_path: JString,
    fontconfig_path: JString,
    ssl_cert_file: JString,
    ytdlp_bridge_url: JString,
    ytdlp_bridge_token: JString,
    preferred_port: jint,
) -> jint {
    let Some(data_dir) = read_jstring(&mut env, &data_dir) else {
        return -1;
    };
    let Some(models_dir) = read_jstring(&mut env, &models_dir) else {
        return -1;
    };
    let Some(fonts_dir) = read_jstring(&mut env, &fonts_dir) else {
        return -1;
    };
    let Some(web_dist_dir) = read_jstring(&mut env, &web_dist_dir) else {
        return -1;
    };

    let port_u16 = u16::try_from(preferred_port.max(0)).unwrap_or(0);
    let config = AndroidServerConfig {
        data_dir: PathBuf::from(data_dir),
        models_dir: PathBuf::from(models_dir),
        fonts_dir: PathBuf::from(fonts_dir),
        web_dist_dir: PathBuf::from(web_dist_dir),
        ort_lib_path: read_jstring(&mut env, &ort_lib_path)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from),
        ffmpeg_bin: read_jstring(&mut env, &ffmpeg_bin)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from),
        ffprobe_bin: read_jstring(&mut env, &ffprobe_bin)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from),
        ffmpeg_ld_lib_path: read_jstring(&mut env, &ffmpeg_ld_lib_path),
        fontconfig_path: read_jstring(&mut env, &fontconfig_path),
        ssl_cert_file: read_jstring(&mut env, &ssl_cert_file),
        ytdlp_bridge_url: read_jstring(&mut env, &ytdlp_bridge_url),
        ytdlp_bridge_token: read_jstring(&mut env, &ytdlp_bridge_token),
        preferred_port: port_u16,
    };

    match start_embedded_server(config) {
        Ok(port) => port as jint,
        Err(err) => {
            tracing::error!("NativeBridge_startServer failed: {err:#}");
            -1
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_autoclipper_android_NativeBridge_stopServer(
    _env: JNIEnv,
    _class: JClass,
) {
    stop_embedded_server();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn embedded_server_serves_doctor_and_shuts_down_cleanly() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("clipper_android_bridge_test_{stamp}"));
        std::fs::create_dir_all(&tmp).unwrap();

        let cfg = AndroidServerConfig {
            data_dir: tmp.join("data"),
            models_dir: tmp.join("models"),
            fonts_dir: tmp.join("fonts"),
            web_dist_dir: tmp.join("web"),
            ort_lib_path: None,
            ffmpeg_bin: None,
            ffprobe_bin: None,
            ffmpeg_ld_lib_path: None,
            fontconfig_path: None,
            ssl_cert_file: None,
            ytdlp_bridge_url: None,
            ytdlp_bridge_token: None,
            preferred_port: 0,
        };

        let port = start_embedded_server(cfg).expect("start embedded server");
        assert!(port > 0);

        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to embedded server");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET /api/system/doctor HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200"), "unexpected response: {resp}");
        assert!(resp.contains("\"ffmpeg_ok\""), "missing doctor payload: {resp}");

        stop_embedded_server();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
