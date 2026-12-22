use std::collections::HashMap;

use clipper_core::ass::map_translated_text_to_cue_words;
use clipper_core::types::SubtitleCue;
use serde_json::{json, Value};

use crate::provider::{build_http_client, call_json_llm_and_parse, extract_json_payload};
use crate::{AiConfig, AiError};

const TRANSLATION_BATCH_SIZE: usize = 60;

fn target_language_instruction(target_lang: &str) -> String {
    let trimmed = target_lang.trim();
    if trimmed.eq_ignore_ascii_case("id") || trimmed.eq_ignore_ascii_case("indonesian") {
        "Indonesian (natural, punchy Bahasa Indonesia for short-form social captions)".to_string()
    } else if trimmed.is_empty() {
        "English".to_string()
    } else {
        trimmed.to_string()
    }
}

fn build_translation_prompts(batch: &[(usize, &SubtitleCue)], target_lang: &str) -> (String, String) {
    let lang_desc = target_language_instruction(target_lang);
    let system_prompt = format!(
        "You translate subtitle cues into {lang_desc} for fast-paced short-form vertical captions.\n\
         Rules:\n\
         - Keep each cue natural, concise, and punchy so it fits karaoke captions cleanly.\n\
         - Preserve every cue index `i` one-to-one (never merge or drop cues).\n\
         - Return ONLY valid JSON matching: {{ \"translations\": [{{ \"i\": 0, \"text\": \"...\" }}] }}"
    );

    let items: Vec<Value> = batch
        .iter()
        .map(|&(idx, cue)| json!({ "i": idx, "text": cue.text }))
        .collect();
    let user_prompt = json!({
        "target_language": target_lang.trim(),
        "cues": items,
    })
    .to_string();

    (system_prompt, user_prompt)
}

fn parse_translations_json(
    raw: &str,
    expected_len: usize,
) -> Result<HashMap<usize, String>, AiError> {
    let json_slice = extract_json_payload(raw);
    let root: Value = serde_json::from_str(json_slice)
        .map_err(|e| AiError::Parse(format!("invalid translation JSON: {e}")))?;

    let arr = root
        .get("translations")
        .and_then(|v| v.as_array())
        .or_else(|| root.as_array())
        .ok_or_else(|| AiError::Parse("translation JSON missing `translations` array".into()))?;

    let mut out = HashMap::with_capacity(arr.len());
    for item in arr {
        let Some(idx) = item
            .get("i")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .map(|n| n as usize)
        else {
            continue;
        };
        let Some(text) = item.get("text").and_then(|v| v.as_str()) else {
            continue;
        };
        let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !cleaned.is_empty() {
            out.insert(idx, cleaned);
        }
    }

    if expected_len > 0 && out.is_empty() {
        return Err(AiError::Parse(
            "LLM returned empty translations array for non-empty cue batch".into(),
        ));
    }

    Ok(out)
}

/// Translates subtitle cues in indexed batches into `target_lang` (e.g. `"id"` for Indonesian),
/// calling the Gemini -> Groq/OpenAI fallback chain and remapping each cue via
/// [`map_translated_text_to_cue_words`] while preserving exact cue count and `[start_sec, end_sec]`.
pub async fn translate_cues_preserving_timing(
    cues: &[SubtitleCue],
    target_lang: &str,
    cfg: &AiConfig,
) -> Result<Vec<SubtitleCue>, AiError> {
    if cues.is_empty() {
        return Ok(Vec::new());
    }

    let client = build_http_client()?;
    let mut translated_map: HashMap<usize, String> = HashMap::with_capacity(cues.len());

    let indexed: Vec<(usize, &SubtitleCue)> = cues.iter().enumerate().collect();
    for batch in indexed.chunks(TRANSLATION_BATCH_SIZE) {
        let (system_prompt, user_prompt) = build_translation_prompts(batch, target_lang);
        let expected_len = batch.len();
        let batch_map = call_json_llm_and_parse(
            &client,
            cfg,
            &system_prompt,
            &user_prompt,
            |raw| parse_translations_json(raw, expected_len),
        )
        .await?;
        translated_map.extend(batch_map);
    }

    let result = cues
        .iter()
        .enumerate()
        .map(|(idx, orig)| {
            let text = translated_map
                .get(&idx)
                .map(String::as_str)
                .unwrap_or(orig.text.as_str());
            map_translated_text_to_cue_words(orig, text)
        })
        .collect();

    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use clipper_core::types::WordTiming;

    use super::*;
    use crate::test_http::spawn_scripted_server;

    #[tokio::test]
    async fn translate_empty_cues_returns_empty_with_zero_api_calls() {
        let (base_url, hits, _srv) = spawn_scripted_server(vec![], |_, _| {}).await;
        let cfg = AiConfig {
            gemini_api_key: Some("gem".into()),
            gemini_base_url: Some(base_url),
            ..Default::default()
        };

        let out = translate_cues_preserving_timing(&[], "id", &cfg)
            .await
            .expect("empty translation");
        assert!(out.is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn translate_cues_to_indonesian_preserves_count_timing_and_falls_back_missing_index() {
        let cues = vec![
            SubtitleCue {
                start_sec: 10.0,
                end_sec: 16.0,
                text: "Let's go right now".into(),
                words: vec![WordTiming {
                    word: "Let's".into(),
                    start_sec: 10.0,
                    end_sec: 11.5,
                }],
            },
            SubtitleCue {
                start_sec: 16.5,
                end_sec: 20.5,
                text: "Hold the line!".into(),
                words: vec![],
            },
        ];

        let gemini_resp = serde_json::json!({
            "id": "v1_test_translate",
            "status": "completed",
            "steps": [
                {
                    "type": "thought",
                    "summary": [{ "type": "text", "text": "thinking internally..." }]
                },
                {
                    "type": "model_output",
                    "content": [{
                        "type": "text",
                        "text": r#"```json
                        {
                          "translations": [
                            { "i": 0, "text": "Ayo gaskeun sekarang" }
                          ]
                        }
                        ```"#
                    }]
                }
            ]
        })
        .to_string();

        let (gemini_url, hits, server) = spawn_scripted_server(
            vec![(200, "OK", gemini_resp)],
            |_idx, req| {
                let body = String::from_utf8_lossy(&req.body);
                assert!(body.contains("Let's go right now"));
                assert!(body.contains("Hold the line!"));
            },
        )
        .await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            gemini_base_url: Some(gemini_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let translated = translate_cues_preserving_timing(&cues, "id", &cfg)
            .await
            .expect("translate cues");
        server.await.unwrap();

        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(translated.len(), 2);

        assert!((translated[0].start_sec - 10.0).abs() < 1e-12);
        assert!((translated[0].end_sec - 16.0).abs() < 1e-12);
        assert_eq!(translated[0].text, "Ayo gaskeun sekarang");
        assert_eq!(translated[0].words.len(), 3);
        assert!((translated[0].words[0].start_sec - 10.0).abs() < 1e-12);
        assert!((translated[0].words[2].end_sec - 16.0).abs() < 1e-12);

        assert!((translated[1].start_sec - 16.5).abs() < 1e-12);
        assert!((translated[1].end_sec - 20.5).abs() < 1e-12);
        assert_eq!(translated[1].text, "Hold the line!");
        assert_eq!(translated[1].words.len(), 3);
    }

    #[tokio::test]
    async fn translate_cues_falls_back_from_gemini_to_groq_on_error() {
        let cues = vec![SubtitleCue {
            start_sec: 0.0,
            end_sec: 2.0,
            text: "No way!".into(),
            words: vec![],
        }];

        let (gemini_url, gemini_hits, gemini_srv) = spawn_scripted_server(
            vec![(500, "Internal Server Error", "oops".into())],
            |_, _| {},
        )
        .await;

        let groq_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "content": r#"{"translations":[{"i":0,"text":"Gak mungkin!"}]}"#
                }
            }]
        })
        .to_string();
        let (groq_url, groq_hits, groq_srv) =
            spawn_scripted_server(vec![(200, "OK", groq_resp)], |_, _| {}).await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            groq_api_key: Some("groq_key".into()),
            gemini_base_url: Some(gemini_url),
            groq_base_url: Some(groq_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let out = translate_cues_preserving_timing(&cues, "id", &cfg)
            .await
            .expect("translate fallback to groq");
        gemini_srv.await.unwrap();
        groq_srv.await.unwrap();

        assert_eq!(gemini_hits.load(Ordering::SeqCst), 1);
        assert_eq!(groq_hits.load(Ordering::SeqCst), 1);
        assert_eq!(out[0].text, "Gak mungkin!");
        assert!((out[0].start_sec - 0.0).abs() < 1e-12);
        assert!((out[0].end_sec - 2.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn translate_cues_falls_back_when_gemini_returns_empty_translations_array() {
        let cues = vec![
            SubtitleCue {
                start_sec: 1.0,
                end_sec: 3.0,
                text: "Wait for it!".into(),
                words: vec![],
            },
            SubtitleCue {
                start_sec: 3.2,
                end_sec: 5.5,
                text: "Let's go!".into(),
                words: vec![],
            },
        ];

        let gemini_empty = serde_json::json!({
            "id": "v1_test_empty",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [{
                    "type": "text",
                    "text": r#"{"translations": []}"#
                }]
            }]
        })
        .to_string();
        let (gemini_url, gemini_hits, gemini_srv) =
            spawn_scripted_server(vec![(200, "OK", gemini_empty)], |_, _| {}).await;

        let groq_valid = serde_json::json!({
            "choices": [{
                "message": {
                    "content": r#"{"translations":[{"i":0,"text":"Tunggu sebentar!"},{"i":1,"text":"Ayo gas!"}]}"#
                }
            }]
        })
        .to_string();
        let (groq_url, groq_hits, groq_srv) =
            spawn_scripted_server(vec![(200, "OK", groq_valid)], |_, _| {}).await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            groq_api_key: Some("groq_key".into()),
            gemini_base_url: Some(gemini_url),
            groq_base_url: Some(groq_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let out = translate_cues_preserving_timing(&cues, "id", &cfg)
            .await
            .expect("empty translations array from Gemini should fall back to Groq");
        gemini_srv.await.unwrap();
        groq_srv.await.unwrap();

        assert_eq!(gemini_hits.load(Ordering::SeqCst), 1);
        assert_eq!(groq_hits.load(Ordering::SeqCst), 1);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "Tunggu sebentar!");
        assert_eq!(out[1].text, "Ayo gas!");
    }

    #[tokio::test]
    async fn translate_cues_requires_credentials_when_nonempty() {
        let cues = vec![SubtitleCue {
            start_sec: 0.0,
            end_sec: 2.0,
            text: "Hello".into(),
            words: vec![],
        }];
        let err = translate_cues_preserving_timing(&cues, "id", &AiConfig::default())
            .await
            .expect_err("expected MissingCredentials");
        assert!(matches!(err, AiError::MissingCredentials));
    }
}
