use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use clipper_core::runtime::{apply_media_env, ytdlp_bin, ytdlp_bridge_config};
use serde::{Deserialize, Serialize};

use crate::{MediaError, Result};

const BRIDGE_IO_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Serialize)]
struct BridgeExecRequest<'a> {
    args: &'a [String],
    cwd: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BridgeExecResponse {
    exit_code: i32,
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    stderr: String,
}

fn parse_loopback_http_url(url: &str) -> Result<(String, String)> {
    let stripped = url
        .strip_prefix("http://")
        .ok_or_else(|| MediaError::InvalidInput(format!("yt-dlp bridge URL must use http://: {url}")))?;
    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/exec"),
    };
    let host_only = host_port
        .strip_prefix('[')
        .and_then(|s| s.split_once(']').map(|(h, _)| h))
        .or_else(|| host_port.split(':').next())
        .unwrap_or("");
    if host_only != "127.0.0.1" && !host_only.eq_ignore_ascii_case("localhost") && host_only != "::1" {
        return Err(MediaError::InvalidInput(format!(
            "yt-dlp bridge URL must point to loopback, got host `{host_only}`"
        )));
    }
    Ok((host_port.to_string(), path.to_string()))
}

fn decode_http_response_body(raw: &[u8]) -> Result<Vec<u8>> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4))
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)))
        .ok_or_else(|| MediaError::Parse("malformed HTTP response from yt-dlp bridge".into()))?;

    let header_str = String::from_utf8_lossy(&raw[..header_end.0]);
    let status_line = header_str.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            MediaError::Parse(format!(
                "invalid HTTP status line from yt-dlp bridge: `{status_line}`"
            ))
        })?;
    let body = &raw[header_end.0 + header_end.1..];

    let is_chunked = header_str.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let decoded = if is_chunked {
        decode_chunked_body(body)?
    } else {
        body.to_vec()
    };

    if !(200..300).contains(&status_code) {
        return Err(MediaError::CommandFailed {
            program: "yt-dlp-bridge".into(),
            message: format!(
                "HTTP {status_code}: {}",
                String::from_utf8_lossy(&decoded).trim()
            ),
        });
    }
    Ok(decoded)
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = input.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let len_str = String::from_utf8_lossy(&input[..pos]);
        let hex = len_str.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(hex, 16)
            .map_err(|e| MediaError::Parse(format!("invalid chunk length `{hex}`: {e}")))?;
        input = &input[pos + 2..];
        if len == 0 {
            break;
        }
        if input.len() < len {
            return Err(MediaError::Parse("truncated chunked response body".into()));
        }
        out.extend_from_slice(&input[..len]);
        input = &input[len..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

fn exec_via_bridge(url: &str, token: &str, args: &[String], cwd: Option<&Path>) -> Result<CmdOutput> {
    let (host_port, path) = parse_loopback_http_url(url)?;
    let req_body = serde_json::to_vec(&BridgeExecRequest {
        args,
        cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
    })?;

    let mut stream = TcpStream::connect(&host_port).map_err(|e| MediaError::CommandFailed {
        program: "yt-dlp-bridge".into(),
        message: format!("failed to connect to `{host_port}`: {e}"),
    })?;
    let _ = stream.set_read_timeout(Some(BRIDGE_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut header = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        req_body.len()
    );
    if !token.is_empty() {
        header.push_str(&format!("X-Clipper-Token: {token}\r\n"));
    }
    header.push_str("\r\n");

    stream.write_all(header.as_bytes())?;
    stream.write_all(&req_body)?;
    stream.flush()?;

    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp)?;
    let body = decode_http_response_body(&raw_resp)?;
    let parsed: BridgeExecResponse = serde_json::from_slice(&body)?;

    Ok(CmdOutput {
        success: parsed.exit_code == 0,
        exit_code: Some(parsed.exit_code),
        stdout: parsed.stdout.into_bytes(),
        stderr: parsed.stderr.into_bytes(),
    })
}

/// Executes `yt-dlp` via the Android loopback HTTP bridge when `CLIPPER_YTDLP_BRIDGE_URL`
/// is set, or spawns the configured `yt-dlp` executable directly on desktop/Linux.
pub fn exec_ytdlp(args: &[String], cwd: Option<&Path>) -> Result<CmdOutput> {
    if let Some((url, token)) = ytdlp_bridge_config() {
        return exec_via_bridge(&url, &token, args, cwd);
    }

    let program = ytdlp_bin();
    let mut cmd = Command::new(&program);
    apply_media_env(&mut cmd);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = cmd.args(args).output().map_err(|e| MediaError::CommandFailed {
        program: program.to_string_lossy().into_owned(),
        message: format!("failed to spawn `{}`: {e}", program.display()),
    })?;

    Ok(CmdOutput {
        success: output.status.success(),
        exit_code: output.status.code(),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn exec_via_bridge_sends_json_and_token_and_parses_response() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock bridge");
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/exec");

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = conn.read(&mut buf).expect("read request");
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.contains("POST /exec HTTP/1.1"));
            assert!(req.contains("X-Clipper-Token: test-secret"));
            assert!(req.contains("\"--version\""));

            let resp_body = r#"{"exit_code":0,"stdout":"2026.12.01\n","stderr":""}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            conn.write_all(resp.as_bytes()).expect("write response");
            conn.flush().expect("flush");
        });

        let args = vec!["--version".to_string()];
        let out = exec_via_bridge(&url, "test-secret", &args, None).expect("bridge call");
        assert!(out.success);
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "2026.12.01\n");
        assert!(out.stderr.is_empty());

        server.join().expect("server thread");
    }

    #[test]
    fn exec_via_bridge_rejects_non_loopback_host() {
        let args = vec!["--version".to_string()];
        let err = exec_via_bridge("http://example.com:8080/exec", "tok", &args, None)
            .expect_err("non-loopback must fail");
        assert!(err.to_string().contains("loopback"));
    }
}
