use std::path::{Path, PathBuf};
use std::process::Command;

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolves the FFmpeg executable path from `CLIPPER_FFMPEG_BIN`, falling back to `"ffmpeg"`.
pub fn ffmpeg_bin() -> PathBuf {
    env_non_empty("CLIPPER_FFMPEG_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

/// Resolves the FFprobe executable path from `CLIPPER_FFPROBE_BIN`, falling back to `"ffprobe"`.
pub fn ffprobe_bin() -> PathBuf {
    env_non_empty("CLIPPER_FFPROBE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffprobe"))
}

/// Resolves the yt-dlp executable path from `CLIPPER_YTDLP_BIN`, falling back to `"yt-dlp"`.
pub fn ytdlp_bin() -> PathBuf {
    env_non_empty("CLIPPER_YTDLP_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("yt-dlp"))
}

/// Returns `true` when compiled for Android or when `CLIPPER_PLATFORM=android`.
pub fn is_android_runtime() -> bool {
    if cfg!(target_os = "android") {
        return true;
    }
    env_non_empty("CLIPPER_PLATFORM")
        .is_some_and(|v| v.eq_ignore_ascii_case("android"))
}

/// Returns `(bridge_url, auth_token)` when the Android loopback yt-dlp bridge is configured.
pub fn ytdlp_bridge_config() -> Option<(String, String)> {
    let url = env_non_empty("CLIPPER_YTDLP_BRIDGE_URL")?;
    let token = env_non_empty("CLIPPER_YTDLP_BRIDGE_TOKEN").unwrap_or_default();
    Some((url, token))
}

fn push_unique_path(list: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    if !list.iter().any(|existing| existing == trimmed) {
        list.push(trimmed.to_string());
    }
}

/// Builds a deduplicated `LD_LIBRARY_PATH` merging:
/// 1. `bin_path.parent()` (so `/data/app/.../lib/arm64` is always searchable on Android),
/// 2. `CLIPPER_FFMPEG_LD_LIBRARY_PATH`,
/// 3. any existing `LD_LIBRARY_PATH`.
pub fn resolved_ld_library_path(bin_path: Option<&Path>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(parent) = bin_path.and_then(Path::parent) {
        let s = parent.to_string_lossy();
        push_unique_path(&mut parts, &s);
    }
    if let Some(ld_path) = env_non_empty("CLIPPER_FFMPEG_LD_LIBRARY_PATH") {
        for segment in ld_path.split(':') {
            push_unique_path(&mut parts, segment);
        }
    }
    if let Some(existing) = env_non_empty("LD_LIBRARY_PATH") {
        for segment in existing.split(':') {
            push_unique_path(&mut parts, segment);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(":"))
    }
}

fn apply_media_env_for_bin(cmd: &mut Command, bin_path: Option<&Path>) {
    if let Some(merged) = resolved_ld_library_path(bin_path) {
        cmd.env("LD_LIBRARY_PATH", merged);
    }
    if let Some(fc_path) = env_non_empty("CLIPPER_FONTCONFIG_PATH") {
        cmd.env("FONTCONFIG_PATH", fc_path);
    }
    if let Some(ssl_cert) = env_non_empty("CLIPPER_SSL_CERT_FILE") {
        cmd.env("SSL_CERT_FILE", ssl_cert);
    }
}

/// Builds a `std::process::Command` for FFmpeg/FFprobe with optional Android Termux-style
/// `LD_LIBRARY_PATH` and `FONTCONFIG_PATH` environment variables injected when present.
pub fn apply_media_env(cmd: &mut Command) {
    let ff = ffmpeg_bin();
    apply_media_env_for_bin(cmd, Some(&ff));
}

/// Builds a `std::process::Command` for `ffmpeg` with Android media environment variables.
pub fn ffmpeg_command_std() -> Command {
    let bin = ffmpeg_bin();
    let mut cmd = Command::new(&bin);
    apply_media_env_for_bin(&mut cmd, Some(&bin));
    cmd
}

/// Builds a `std::process::Command` for `ffprobe` with Android media environment variables.
pub fn ffprobe_command_std() -> Command {
    let bin = ffprobe_bin();
    let mut cmd = Command::new(&bin);
    apply_media_env_for_bin(&mut cmd, Some(&bin));
    cmd
}

/// Returns optional `(env_key, value)` pairs for async command launchers (`tokio::process::Command`).
pub fn media_env_overrides() -> Vec<(&'static str, String)> {
    let mut vars = Vec::new();
    let ff = ffmpeg_bin();
    if let Some(merged) = resolved_ld_library_path(Some(&ff)) {
        vars.push(("LD_LIBRARY_PATH", merged));
    }
    if let Some(fc_path) = env_non_empty("CLIPPER_FONTCONFIG_PATH") {
        vars.push(("FONTCONFIG_PATH", fc_path));
    }
    if let Some(ssl_cert) = env_non_empty("CLIPPER_SSL_CERT_FILE") {
        vars.push(("SSL_CERT_FILE", ssl_cert));
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn binary_resolvers_respect_env_and_fallback_to_defaults() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev_ff = std::env::var_os("CLIPPER_FFMPEG_BIN");
        let prev_fp = std::env::var_os("CLIPPER_FFPROBE_BIN");
        let prev_yt = std::env::var_os("CLIPPER_YTDLP_BIN");

        std::env::remove_var("CLIPPER_FFMPEG_BIN");
        std::env::remove_var("CLIPPER_FFPROBE_BIN");
        std::env::remove_var("CLIPPER_YTDLP_BIN");
        assert_eq!(ffmpeg_bin(), PathBuf::from("ffmpeg"));
        assert_eq!(ffprobe_bin(), PathBuf::from("ffprobe"));
        assert_eq!(ytdlp_bin(), PathBuf::from("yt-dlp"));

        std::env::set_var("CLIPPER_FFMPEG_BIN", "  /opt/libffmpeg.so  ");
        std::env::set_var("CLIPPER_FFPROBE_BIN", "/opt/libffprobe.so");
        std::env::set_var("CLIPPER_YTDLP_BIN", "/opt/yt-dlp");
        assert_eq!(ffmpeg_bin(), PathBuf::from("/opt/libffmpeg.so"));
        assert_eq!(ffprobe_bin(), PathBuf::from("/opt/libffprobe.so"));
        assert_eq!(ytdlp_bin(), PathBuf::from("/opt/yt-dlp"));

        match prev_ff {
            Some(v) => std::env::set_var("CLIPPER_FFMPEG_BIN", v),
            None => std::env::remove_var("CLIPPER_FFMPEG_BIN"),
        }
        match prev_fp {
            Some(v) => std::env::set_var("CLIPPER_FFPROBE_BIN", v),
            None => std::env::remove_var("CLIPPER_FFPROBE_BIN"),
        }
        match prev_yt {
            Some(v) => std::env::set_var("CLIPPER_YTDLP_BIN", v),
            None => std::env::remove_var("CLIPPER_YTDLP_BIN"),
        }
    }

    #[test]
    fn android_platform_and_bridge_config_parse_env() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev_plat = std::env::var_os("CLIPPER_PLATFORM");
        let prev_url = std::env::var_os("CLIPPER_YTDLP_BRIDGE_URL");
        let prev_tok = std::env::var_os("CLIPPER_YTDLP_BRIDGE_TOKEN");

        std::env::set_var("CLIPPER_PLATFORM", "android");
        assert!(is_android_runtime());

        std::env::remove_var("CLIPPER_YTDLP_BRIDGE_URL");
        std::env::remove_var("CLIPPER_YTDLP_BRIDGE_TOKEN");
        assert!(ytdlp_bridge_config().is_none());

        std::env::set_var("CLIPPER_YTDLP_BRIDGE_URL", "http://127.0.0.1:43210/exec");
        std::env::set_var("CLIPPER_YTDLP_BRIDGE_TOKEN", "secret-tok");
        assert_eq!(
            ytdlp_bridge_config(),
            Some((
                "http://127.0.0.1:43210/exec".to_string(),
                "secret-tok".to_string()
            ))
        );

        match prev_plat {
            Some(v) => std::env::set_var("CLIPPER_PLATFORM", v),
            None => std::env::remove_var("CLIPPER_PLATFORM"),
        }
        match prev_url {
            Some(v) => std::env::set_var("CLIPPER_YTDLP_BRIDGE_URL", v),
            None => std::env::remove_var("CLIPPER_YTDLP_BRIDGE_URL"),
        }
        match prev_tok {
            Some(v) => std::env::set_var("CLIPPER_YTDLP_BRIDGE_TOKEN", v),
            None => std::env::remove_var("CLIPPER_YTDLP_BRIDGE_TOKEN"),
        }
    }

    #[test]
    fn resolved_ld_library_path_includes_bin_parent_and_deduplicates() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev_ff_ld = std::env::var_os("CLIPPER_FFMPEG_LD_LIBRARY_PATH");
        let prev_ld = std::env::var_os("LD_LIBRARY_PATH");

        std::env::remove_var("CLIPPER_FFMPEG_LD_LIBRARY_PATH");
        std::env::remove_var("LD_LIBRARY_PATH");

        let bin = Path::new("/data/app/test/lib/arm64/libffmpeg.so");
        assert_eq!(
            resolved_ld_library_path(Some(bin)),
            Some("/data/app/test/lib/arm64".to_string())
        );

        std::env::set_var(
            "CLIPPER_FFMPEG_LD_LIBRARY_PATH",
            "/data/app/test/lib/arm64:/data/user/0/app/no_backup/ffmpeg/usr/lib",
        );
        std::env::set_var(
            "LD_LIBRARY_PATH",
            "/data/user/0/app/no_backup/ffmpeg/usr/lib:/system/lib64",
        );
        assert_eq!(
            resolved_ld_library_path(Some(bin)),
            Some(
                "/data/app/test/lib/arm64:/data/user/0/app/no_backup/ffmpeg/usr/lib:/system/lib64"
                    .to_string()
            )
        );

        match prev_ff_ld {
            Some(v) => std::env::set_var("CLIPPER_FFMPEG_LD_LIBRARY_PATH", v),
            None => std::env::remove_var("CLIPPER_FFMPEG_LD_LIBRARY_PATH"),
        }
        match prev_ld {
            Some(v) => std::env::set_var("LD_LIBRARY_PATH", v),
            None => std::env::remove_var("LD_LIBRARY_PATH"),
        }
    }
}
