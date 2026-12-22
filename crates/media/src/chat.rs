use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::ytdlp::VideoMetadata;
use crate::{MediaError, Result};

const TWITCH_GQL_URL: &str = "https://gql.twitch.tv/gql";
const TWITCH_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const TWITCH_COMMENTS_SHA256: &str =
    "b70a3591ff0f4e0313d126c6a1502d79a1c02baebb288227c582044aa76adf6a";
const TWITCH_MAX_PAGES: usize = 60;
const TWITCH_WALL_BUDGET: Duration = Duration::from_secs(15);

fn extract_yt_message_text(msg_val: Option<&Value>) -> String {
    let Some(msg) = msg_val else {
        return String::new();
    };
    if let Some(simple) = msg.get("simpleText").and_then(|v| v.as_str()) {
        return simple.trim().to_string();
    }
    let Some(runs) = msg.get("runs").and_then(|v| v.as_array()) else {
        return String::new();
    };
    let mut out = String::new();
    for run in runs {
        if let Some(text) = run.get("text").and_then(|v| v.as_str()) {
            out.push_str(text);
        } else if let Some(shortcut) = run
            .get("emoji")
            .and_then(|e| e.get("shortcuts"))
            .and_then(|s| s.get(0))
            .and_then(|v| v.as_str())
        {
            out.push_str(shortcut);
        }
    }
    out.trim().to_string()
}

fn parse_offset_msec(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    let ms = if let Some(num) = v.as_f64() {
        num
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<f64>().ok()?
    } else {
        return None;
    };
    if ms.is_finite() && ms >= 0.0 {
        Some(ms / 1000.0)
    } else {
        None
    }
}

/// Parses newline-delimited YouTube `live_chat.json3` into `(offset_sec, text, is_superchat)` tuples,
/// ignoring malformed lines and pre-stream negative offsets.
pub fn parse_youtube_live_chat_json3(raw: &str) -> Vec<(f64, String, bool)> {
    let mut messages = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(replay) = val.get("replayChatItemAction") else {
            continue;
        };
        let Some(offset_sec) = parse_offset_msec(replay.get("videoOffsetTimeMsec")) else {
            continue;
        };
        let Some(actions) = replay.get("actions").and_then(|v| v.as_array()) else {
            continue;
        };

        for action in actions {
            let Some(item) = action.get("addChatItemAction").and_then(|a| a.get("item")) else {
                continue;
            };
            if let Some(renderer) = item.get("liveChatTextMessageRenderer") {
                let text = extract_yt_message_text(renderer.get("message"));
                if !text.is_empty() {
                    messages.push((offset_sec, text, false));
                }
            } else if let Some(renderer) = item.get("liveChatPaidMessageRenderer") {
                let mut text = extract_yt_message_text(renderer.get("message"));
                if text.is_empty() {
                    text = extract_yt_message_text(renderer.get("purchaseAmountText"));
                }
                if text.is_empty() {
                    text = "superchat".to_string();
                }
                messages.push((offset_sec, text, true));
            }
        }
    }

    messages
}

/// Parses a Twitch GQL `VideoCommentsByOffsetOrCursor` response into `(messages, next_cursor)`.
pub fn parse_twitch_gql_page(raw: &str) -> Result<(Vec<(f64, String, bool)>, Option<String>)> {
    let parsed: Value = serde_json::from_str(raw)?;
    let root = match &parsed {
        Value::Array(arr) => arr
            .first()
            .ok_or_else(|| MediaError::Parse("empty Twitch GQL array response".into()))?,
        Value::Object(_) => &parsed,
        _ => {
            return Err(MediaError::Parse(
                "unexpected Twitch GQL JSON root type".into(),
            ))
        }
    };

    let Some(comments) = root
        .get("data")
        .and_then(|d| d.get("video"))
        .and_then(|v| v.get("comments"))
        .filter(|c| !c.is_null())
    else {
        return Ok((Vec::new(), None));
    };

    let mut messages = Vec::new();
    let mut last_cursor = None;

    if let Some(edges) = comments.get("edges").and_then(|e| e.as_array()) {
        for edge in edges {
            if let Some(cursor) = edge
                .get("cursor")
                .and_then(|c| c.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                last_cursor = Some(cursor.to_string());
            }

            let Some(node) = edge.get("node") else {
                continue;
            };
            let Some(offset_sec) = node
                .get("contentOffsetSeconds")
                .and_then(|v| v.as_f64())
                .filter(|t| t.is_finite() && *t >= 0.0)
            else {
                continue;
            };

            let Some(msg) = node.get("message") else {
                continue;
            };
            let mut text = String::new();
            let mut is_superchat = false;
            if let Some(fragments) = msg.get("fragments").and_then(|f| f.as_array()) {
                for frag in fragments {
                    if let Some(frag_text) = frag.get("text").and_then(|t| t.as_str()) {
                        text.push_str(frag_text);
                    }
                    if frag.get("cheermote").is_some_and(|c| !c.is_null()) {
                        is_superchat = true;
                    }
                }
            } else if let Some(body) = msg
                .get("text")
                .or_else(|| msg.get("body"))
                .and_then(|t| t.as_str())
            {
                text.push_str(body);
            }

            let trimmed = text.trim();
            if !trimmed.is_empty() {
                messages.push((offset_sec, trimmed.to_string(), is_superchat));
            }
        }
    }

    let has_next = comments
        .get("pageInfo")
        .and_then(|p| p.get("hasNextPage"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false);

    let next_cursor = if has_next { last_cursor } else { None };
    Ok((messages, next_cursor))
}

pub(crate) async fn fetch_twitch_gql_from_endpoint(
    endpoint: &str,
    raw_video_id: &str,
    max_pages: usize,
    wall_budget: Duration,
) -> Vec<(f64, String, bool)> {
    let video_id = raw_video_id.trim().trim_start_matches(['v', 'V']);
    if video_id.is_empty() {
        return Vec::new();
    }

    let Ok(client) = reqwest::Client::builder()
        .timeout(wall_budget)
        .build()
    else {
        return Vec::new();
    };

    let deadline = tokio::time::Instant::now() + wall_budget;
    let mut cursor: Option<String> = None;
    let mut all_messages = Vec::new();

    for _ in 0..max_pages {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }

        let variables = match cursor.as_deref() {
            Some(c) => json!({ "videoID": video_id, "cursor": c }),
            None => json!({ "videoID": video_id, "contentOffsetSeconds": 0 }),
        };
        let payload = json!({
            "operationName": "VideoCommentsByOffsetOrCursor",
            "variables": variables,
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": TWITCH_COMMENTS_SHA256
                }
            }
        });

        let req_fut = async {
            let resp = client
                .post(endpoint)
                .header("Client-Id", TWITCH_CLIENT_ID)
                .json(&payload)
                .send()
                .await?;
            if !resp.status().is_success() {
                return Err(MediaError::Parse(format!(
                    "twitch gql HTTP {}",
                    resp.status()
                )));
            }
            let body = resp.text().await?;
            Ok::<String, MediaError>(body)
        };

        let Ok(Ok(body)) = tokio::time::timeout(remaining, req_fut).await else {
            break;
        };
        let Ok((page_msgs, next_cursor)) = parse_twitch_gql_page(&body) else {
            break;
        };

        all_messages.extend(page_msgs);
        match next_cursor {
            Some(next) if cursor.as_deref() != Some(next.as_str()) => {
                cursor = Some(next);
            }
            _ => break,
        }
    }

    all_messages
}

/// Fetches optional livechat replay for YouTube (from `yt_chat_path`) or Twitch VODs (GQL with 15s cap);
/// returns empty `Vec` gracefully for Kick/TikTok/IG/X or on any network/parse error.
pub async fn fetch_optional_livechat(
    meta: &VideoMetadata,
    yt_chat_path: Option<&Path>,
) -> Vec<(f64, String, bool)> {
    if let Some(path) = yt_chat_path {
        if let Ok(raw) = tokio::fs::read_to_string(path).await {
            return parse_youtube_live_chat_json3(&raw);
        }
        return Vec::new();
    }

    if meta.platform.eq_ignore_ascii_case("twitch") {
        return fetch_twitch_gql_from_endpoint(
            TWITCH_GQL_URL,
            &meta.video_id,
            TWITCH_MAX_PAGES,
            TWITCH_WALL_BUDGET,
        )
        .await;
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parse_youtube_live_chat_json3_parses_text_superchat_and_ignores_malformed() {
        let ndjson = concat!(
            "{\"replayChatItemAction\":{\"actions\":[{\"addChatItemAction\":{\"item\":{\"liveChatTextMessageRenderer\":{\"message\":{\"runs\":[{\"text\":\"WKWKWK \"},{\"text\":\"gila\"}]}}}}}],\"videoOffsetTimeMsec\":\"12500\"}}\n",
            "{ this is malformed json\n",
            "{\"replayChatItemAction\":{\"actions\":[{\"addChatItemAction\":{\"item\":{\"liveChatPaidMessageRenderer\":{\"message\":{\"runs\":[{\"text\":\"Mantap bang!\"}]},\"purchaseAmountText\":{\"simpleText\":\"IDR 50,000\"}}}}}],\"videoOffsetTimeMsec\":45200}}\n",
            "{\"replayChatItemAction\":{\"actions\":[{\"addChatItemAction\":{\"item\":{\"liveChatTextMessageRenderer\":{\"message\":{\"runs\":[{\"text\":\"prestream\"}]}}}}}],\"videoOffsetTimeMsec\":\"-3000\"}}\n"
        );

        let msgs = parse_youtube_live_chat_json3(ndjson);
        assert_eq!(msgs.len(), 2);
        assert!((msgs[0].0 - 12.5).abs() < 1e-6);
        assert_eq!(msgs[0].1, "WKWKWK gila");
        assert!(!msgs[0].2);

        assert!((msgs[1].0 - 45.2).abs() < 1e-6);
        assert_eq!(msgs[1].1, "Mantap bang!");
        assert!(msgs[1].2);
    }

    #[test]
    fn parse_twitch_gql_page_parses_messages_and_next_cursor_and_last_page() {
        let page1 = r#"{
            "data": {
                "video": {
                    "comments": {
                        "edges": [
                            {
                                "cursor": "cursor-1",
                                "node": {
                                    "contentOffsetSeconds": 42,
                                    "message": {
                                        "fragments": [
                                            { "text": "LMAO " },
                                            { "text": "KEKW" }
                                        ]
                                    }
                                }
                            },
                            {
                                "cursor": "cursor-2",
                                "node": {
                                    "contentOffsetSeconds": 45,
                                    "message": {
                                        "fragments": [{ "text": "POGGERS" }]
                                    }
                                }
                            }
                        ],
                        "pageInfo": { "hasNextPage": true }
                    }
                }
            }
        }"#;
        let (msgs1, next1) = parse_twitch_gql_page(page1).expect("page1");
        assert_eq!(msgs1.len(), 2);
        assert!((msgs1[0].0 - 42.0).abs() < 1e-6);
        assert_eq!(msgs1[0].1, "LMAO KEKW");
        assert!(!msgs1[0].2);
        assert_eq!(next1.as_deref(), Some("cursor-2"));

        let page2 = r#"[{
            "data": {
                "video": {
                    "comments": {
                        "edges": [
                            {
                                "cursor": "cursor-3",
                                "node": {
                                    "contentOffsetSeconds": 60,
                                    "message": {
                                        "fragments": [{ "text": "GG" }]
                                    }
                                }
                            }
                        ],
                        "pageInfo": { "hasNextPage": false }
                    }
                }
            }
        }]"#;
        let (msgs2, next2) = parse_twitch_gql_page(page2).expect("page2");
        assert_eq!(msgs2.len(), 1);
        assert!((msgs2[0].0 - 60.0).abs() < 1e-6);
        assert_eq!(msgs2[0].1, "GG");
        assert_eq!(next2, None);
    }

    #[tokio::test]
    async fn fetch_optional_livechat_returns_empty_for_other_platforms_and_paginates_mock_twitch() {
        for platform in ["kick", "tiktok", "instagram", "x"] {
            let meta = VideoMetadata {
                platform: platform.into(),
                video_id: "123".into(),
                channel_id: None,
                channel_name: "C".into(),
                title: "T".into(),
                duration_sec: 100.0,
                original_lang: None,
                has_live_chat: false,
                available_manual_subs: vec![],
                available_auto_subs: vec![],
            };
            assert!(fetch_optional_livechat(&meta, None).await.is_empty());
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for page in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                assert!(req.contains("client-id: kimne78kx3ncx6brgo4mv6wki5h1ko"));

                let body = if page == 0 {
                    r#"{"data":{"video":{"comments":{"edges":[{"cursor":"c1","node":{"contentOffsetSeconds":10,"message":{"fragments":[{"text":"first"}]}}}],"pageInfo":{"hasNextPage":true}}}}}"#
                } else {
                    assert!(req.contains("\"cursor\":\"c1\""));
                    r#"{"data":{"video":{"comments":{"edges":[{"cursor":"c2","node":{"contentOffsetSeconds":20,"message":{"fragments":[{"text":"second"}]}}}],"pageInfo":{"hasNextPage":false}}}}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let endpoint = format!("http://{addr}/gql");
        let msgs = fetch_twitch_gql_from_endpoint(&endpoint, "v987654", 60, Duration::from_secs(5))
            .await;
        server.await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0], (10.0, "first".to_string(), false));
        assert_eq!(msgs[1], (20.0, "second".to_string(), false));
    }

    #[tokio::test]
    async fn fetch_optional_livechat_reads_youtube_file_and_handles_missing_or_http_error() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_media_chat_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let chat_file = tmp_dir.join("chat.live_chat.json");
        std::fs::write(
            &chat_file,
            "{\"replayChatItemAction\":{\"actions\":[{\"addChatItemAction\":{\"item\":{\"liveChatTextMessageRenderer\":{\"message\":{\"runs\":[{\"text\":\"gg!\"}]}}}}}],\"videoOffsetTimeMsec\":\"5000\"}}\n",
        )
        .unwrap();

        let yt_meta = VideoMetadata {
            platform: "youtube".into(),
            video_id: "yt1".into(),
            channel_id: None,
            channel_name: "C".into(),
            title: "T".into(),
            duration_sec: 100.0,
            original_lang: None,
            has_live_chat: true,
            available_manual_subs: vec!["live_chat".into()],
            available_auto_subs: vec![],
        };
        let loaded = fetch_optional_livechat(&yt_meta, Some(&chat_file)).await;
        assert_eq!(loaded, vec![(5.0, "gg!".to_string(), false)]);

        let missing = fetch_optional_livechat(&yt_meta, Some(&tmp_dir.join("missing.json"))).await;
        assert!(missing.is_empty());

        // Mock HTTP 500 error on Twitch GQL should gracefully return empty Vec
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });
        let err_msgs = fetch_twitch_gql_from_endpoint(
            &format!("http://{addr}/gql"),
            "12345",
            60,
            Duration::from_secs(2),
        )
        .await;
        assert!(err_msgs.is_empty());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
