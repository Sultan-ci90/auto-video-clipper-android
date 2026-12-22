use std::time::Duration;

use serde_json::{json, Value};

use crate::{AiConfig, AiError};

const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
const DEFAULT_GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";
const GEMINI_MODEL: &str = "gemini-4-hydrogen";
const GEMINI_FALLBACK_MODEL: &str = "gemini-3.5-flash-lite";
const GEMINI_API_REVISION: &str = "2026-05-20";
const GROQ_LLM_MODEL: &str = "llama-3.3-70b-versatile";
const DEFAULT_CUSTOM_LLM_MODEL: &str = "gpt-4o-mini";
const DEFAULT_RETRY_BASE_DELAY_MS: u64 = 1_000;
const HTTP_TIMEOUT_SECS: u64 = 120;
const LLM_MAX_ATTEMPTS: usize = 3;

pub(crate) fn non_empty(opt: Option<&String>) -> Option<&str> {
    opt.map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn build_http_client() -> Result<reqwest::Client, AiError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
        .map_err(AiError::Network)
}

pub(crate) fn retry_delay(cfg: &AiConfig, attempt: usize) -> Duration {
    let base_ms = cfg
        .retry_base_delay_ms
        .unwrap_or(DEFAULT_RETRY_BASE_DELAY_MS);
    let factor = 1u64.checked_shl(attempt.min(10) as u32).unwrap_or(1024);
    Duration::from_millis(base_ms.saturating_mul(factor))
}

pub(crate) fn gemini_interactions_url(cfg: &AiConfig) -> String {
    let base = non_empty(cfg.gemini_base_url.as_ref())
        .unwrap_or(DEFAULT_GEMINI_BASE_URL)
        .trim_end_matches('/');
    if base.ends_with("/interactions") {
        base.to_string()
    } else if base.ends_with("/v1") || base.ends_with("/v1beta") {
        format!("{base}/interactions")
    } else {
        format!("{base}/v1/interactions")
    }
}

pub(crate) fn groq_base_url(cfg: &AiConfig) -> &str {
    non_empty(cfg.groq_base_url.as_ref())
        .unwrap_or(DEFAULT_GROQ_BASE_URL)
        .trim_end_matches('/')
}

pub(crate) fn openai_chat_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if let Some(prefix) = trimmed.strip_suffix("/audio/transcriptions") {
        format!("{prefix}/chat/completions")
    } else {
        format!("{trimmed}/chat/completions")
    }
}

pub(crate) fn openai_transcribe_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
        format!("{prefix}/audio/transcriptions")
    } else {
        format!("{trimmed}/audio/transcriptions")
    }
}

pub(crate) fn strip_markdown_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let content_start = match after_open.find('\n') {
            Some(nl) => &after_open[nl + 1..],
            None => after_open,
        };
        let without_close = content_start
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(content_start);
        without_close.trim()
    } else {
        trimmed
    }
}

pub(crate) fn extract_json_payload(raw: &str) -> &str {
    let stripped = strip_markdown_fences(raw);
    if stripped.starts_with('{') || stripped.starts_with('[') {
        return stripped;
    }
    if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
        if start <= end {
            return &stripped[start..=end];
        }
    }
    if let (Some(start), Some(end)) = (stripped.find('['), stripped.rfind(']')) {
        if start <= end {
            return &stripped[start..=end];
        }
    }
    stripped
}

fn extract_gemini_text(raw_body: &str) -> Result<String, AiError> {
    let root: Value = serde_json::from_str(raw_body)
        .map_err(|e| AiError::Parse(format!("invalid Gemini JSON envelope: {e}")))?;

    if let Some(status) = root.get("status").and_then(|v| v.as_str()) {
        if matches!(status, "failed" | "cancelled") {
            return Err(AiError::Parse(format!(
                "Gemini interaction ended with status `{status}`"
            )));
        }
    }

    let steps = root
        .get("steps")
        .and_then(|s| s.as_array())
        .ok_or_else(|| AiError::Parse("Gemini response missing `steps` array".into()))?;

    let mut out = String::new();
    for step in steps {
        if step.get("type").and_then(|v| v.as_str()) != Some("model_output") {
            continue;
        }
        if let Some(content) = step.get("content").and_then(|c| c.as_array()) {
            for item in content {
                if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                        out.push_str(text);
                    }
                }
            }
        }
    }

    if out.trim().is_empty() {
        return Err(AiError::Parse(
            "Gemini response contained no non-empty model_output text".into(),
        ));
    }
    Ok(out)
}

fn extract_openai_chat_text(raw_body: &str) -> Result<String, AiError> {
    let root: Value = serde_json::from_str(raw_body)
        .map_err(|e| AiError::Parse(format!("invalid OpenAI chat JSON envelope: {e}")))?;

    let content = root
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .ok_or_else(|| AiError::Parse("chat response missing choices[0].message.content".into()))?;

    if let Some(s) = content.as_str() {
        if !s.trim().is_empty() {
            return Ok(s.to_string());
        }
    } else if let Some(arr) = content.as_array() {
        let mut combined = String::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                combined.push_str(t);
            }
        }
        if !combined.trim().is_empty() {
            return Ok(combined);
        }
    }

    Err(AiError::Parse(
        "chat response contained empty message content".into(),
    ))
}

#[derive(Clone, Copy)]
enum LlmProvider<'a> {
    Gemini { api_key: &'a str, model: &'a str },
    OpenAiCompat {
        url: &'a str,
        api_key: Option<&'a str>,
        model: &'a str,
    },
}

async fn send_json_post_with_retry<F>(
    cfg: &AiConfig,
    max_attempts: usize,
    mut build_req: F,
) -> Result<String, AiError>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        let resp = build_req().send().await?;
        let status = resp.status().as_u16();
        let body = resp.text().await?;

        if status == 429 {
            if attempt + 1 < attempts {
                tokio::time::sleep(retry_delay(cfg, attempt)).await;
                continue;
            }
            return Err(AiError::RateLimited(body));
        }

        if !(200..300).contains(&status) {
            return Err(AiError::HttpStatus { status, body });
        }

        return Ok(body);
    }

    Err(AiError::RateLimited("exhausted retry attempts".into()))
}

async fn call_provider(
    client: &reqwest::Client,
    cfg: &AiConfig,
    provider: LlmProvider<'_>,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<String, AiError> {
    match provider {
        LlmProvider::Gemini { api_key, model } => {
            let url = gemini_interactions_url(cfg);
            let payload = json!({
                "model": model,
                "system_instruction": system_prompt,
                "input": user_prompt,
                "store": false,
                "generation_config": {
                    "thinking_level": "low"
                },
                "response_format": {
                    "type": "text",
                    "mime_type": "application/json"
                }
            });
            let body = send_json_post_with_retry(cfg, LLM_MAX_ATTEMPTS, || {
                client
                    .post(&url)
                    .header("x-goog-api-key", api_key)
                    .header("Api-Revision", GEMINI_API_REVISION)
                    .json(&payload)
            })
            .await?;
            extract_gemini_text(&body)
        }
        LlmProvider::OpenAiCompat {
            url,
            api_key,
            model,
        } => {
            let payload = json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ],
                "response_format": { "type": "json_object" },
                "temperature": 0.2
            });
            let body = send_json_post_with_retry(cfg, LLM_MAX_ATTEMPTS, || {
                let req = client.post(url).json(&payload);
                match api_key {
                    Some(k) => req.bearer_auth(k),
                    None => req,
                }
            })
            .await?;
            extract_openai_chat_text(&body)
        }
    }
}

pub(crate) async fn call_json_llm_and_parse<T, F>(
    client: &reqwest::Client,
    cfg: &AiConfig,
    system_prompt: &str,
    user_prompt: &str,
    mut parse_fn: F,
) -> Result<T, AiError>
where
    F: FnMut(&str) -> Result<T, AiError>,
{
    let groq_chat = openai_chat_url(groq_base_url(cfg));
    let custom_chat = non_empty(cfg.custom_openai_url.as_ref()).map(openai_chat_url);
    let custom_model =
        non_empty(cfg.custom_llm_model.as_ref()).unwrap_or(DEFAULT_CUSTOM_LLM_MODEL);

    let mut providers: Vec<LlmProvider<'_>> = Vec::new();
    if let Some(api_key) = non_empty(cfg.gemini_api_key.as_ref()) {
        providers.push(LlmProvider::Gemini {
            api_key,
            model: GEMINI_MODEL,
        });
        providers.push(LlmProvider::Gemini {
            api_key,
            model: GEMINI_FALLBACK_MODEL,
        });
    }
    if let Some(api_key) = non_empty(cfg.groq_api_key.as_ref()) {
        providers.push(LlmProvider::OpenAiCompat {
            url: &groq_chat,
            api_key: Some(api_key),
            model: GROQ_LLM_MODEL,
        });
    }
    if let Some(url) = custom_chat.as_deref() {
        providers.push(LlmProvider::OpenAiCompat {
            url,
            api_key: non_empty(cfg.custom_openai_key.as_ref()),
            model: custom_model,
        });
    }

    if providers.is_empty() {
        return Err(AiError::MissingCredentials);
    }

    let mut last_err: Option<AiError> = None;
    for provider in providers {
        match call_provider(client, cfg, provider, system_prompt, user_prompt).await {
            Ok(raw_text) => match parse_fn(&raw_text) {
                Ok(parsed) => return Ok(parsed),
                Err(err) => last_err = Some(err),
            },
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or(AiError::MissingCredentials))
}
