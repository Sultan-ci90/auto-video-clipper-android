use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod llm;
mod provider;
pub mod transcribe;
pub mod translate;

pub use llm::*;
pub use transcribe::*;
pub use translate::*;

/// Error type for 3-tier ASR transcription, multi-provider LLM scoring, and cue translation.
#[derive(Debug, Error)]
pub enum AiError {
    #[error("missing AI provider credentials")]
    MissingCredentials,

    #[error("AI provider returned HTTP {status}: {body}")]
    HttpStatus { status: u16, body: String },

    #[error("AI provider rate limited: {0}")]
    RateLimited(String),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("process error: {0}")]
    Process(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
}

/// Configuration for cloud/local ASR and multi-provider LLM scoring & translation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConfig {
    pub gemini_api_key: Option<String>,
    pub groq_api_key: Option<String>,
    pub custom_openai_url: Option<String>,
    pub custom_openai_key: Option<String>,
    pub custom_llm_model: Option<String>,
    pub whisper_cli_path: Option<PathBuf>,
    pub whisper_model_path: Option<PathBuf>,
    pub gemini_base_url: Option<String>,
    pub groq_base_url: Option<String>,
    pub retry_base_delay_ms: Option<u64>,
}

#[cfg(test)]
pub(crate) mod test_http {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    pub struct RecordedRequest {
        pub head: String,
        pub body: Vec<u8>,
    }

    pub async fn read_http_request(stream: &mut TcpStream) -> RecordedRequest {
        let mut buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 2048];
        let mut header_end = None;

        loop {
            let n = stream.read(&mut tmp).await.expect("read request bytes");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }

        let header_end = header_end.expect("expected complete HTTP headers");
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();

        let content_length = head
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        while buf.len() < header_end + content_length {
            let n = stream.read(&mut tmp).await.expect("read request body");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let body = buf[header_end..buf.len().min(header_end + content_length)].to_vec();
        RecordedRequest { head, body }
    }

    pub async fn spawn_scripted_server<F>(
        responses: Vec<(u16, &'static str, String)>,
        verify: F,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)
    where
        F: Fn(usize, &RecordedRequest) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock listener");
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let verify = Arc::new(verify);

        let handle = tokio::spawn(async move {
            for (idx, (status, reason, body)) in responses.into_iter().enumerate() {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let req = read_http_request(&mut sock).await;
                hits_clone.fetch_add(1, Ordering::SeqCst);
                verify(idx, &req);

                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        (format!("http://{addr}"), hits, handle)
    }
}
