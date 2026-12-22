use std::collections::BTreeSet;
use std::fmt::Write as _;

use clipper_core::types::{
    CandidateDraft, FeedbackExample, LayoutMode, SignalScores, SubtitleCue,
};
use serde_json::Value;

use crate::provider::{build_http_client, call_json_llm_and_parse, extract_json_payload};
use crate::{AiConfig, AiError};

const WINDOW_SEC: f64 = 480.0;
const WINDOW_OVERLAP_SEC: f64 = 60.0;
const MAX_WINDOWS_PER_STREAM: usize = 6;
const MAX_FEW_SHOT_PER_POLARITY: usize = 5;
const MAX_SPIKES_IN_PROMPT: usize = 8;
const NEAREST_SIGNAL_MAX_GAP_SEC: f64 = 10.0;

fn format_mm_ss(sec: f64) -> String {
    let total = if sec.is_finite() && sec >= 0.0 {
        sec.floor() as u64
    } else {
        0
    };
    let mins = total / 60;
    let secs = total % 60;
    format!("{mins:02}:{secs:02}")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        return clean;
    }
    let mut out: String = clean.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn top_spikes_in_range(
    series: &[(f64, f64)],
    min_sec: f64,
    max_sec: f64,
) -> Vec<(f64, f64)> {
    let mut in_range: Vec<(f64, f64)> = series
        .iter()
        .copied()
        .filter(|(t, z)| t.is_finite() && z.is_finite() && *t >= min_sec && *t <= max_sec)
        .collect();

    if in_range.is_empty() {
        in_range = series
            .iter()
            .copied()
            .filter(|(t, z)| t.is_finite() && z.is_finite())
            .collect();
    }

    in_range.sort_by(|a, b| b.1.total_cmp(&a.1));
    in_range.truncate(MAX_SPIKES_IN_PROMPT);
    in_range
}

fn append_examples_block(
    out: &mut String,
    label: &str,
    examples: &[FeedbackExample],
) {
    let _ = writeln!(out, "{label}:");
    let slice = &examples[..examples.len().min(MAX_FEW_SHOT_PER_POLARITY)];
    if slice.is_empty() {
        let _ = writeln!(out, "- (none)");
        return;
    }
    for (idx, ex) in slice.iter().enumerate() {
        let _ = writeln!(
            out,
            "- #{}: ({:.1}s) reason=\"{}\" | excerpt=\"{}\"",
            idx + 1,
            ex.duration_sec.max(0.0),
            truncate_chars(&ex.reason, 160),
            truncate_chars(&ex.transcript_excerpt, 240),
        );
    }
}

/// Builds `(system_prompt, user_prompt)` with up to 5 approved + 5 rejected few-shot
/// preference examples, compact `[MM:SS] text` transcript lines, top audio/chat spikes,
/// and strict JSON candidate schema instructions.
pub fn build_scoring_prompt(
    window_cues: &[SubtitleCue],
    audio_z: &[(f64, f64)],
    chat_z: Option<&[(f64, f64)]>,
    approved_examples: &[FeedbackExample],
    rejected_examples: &[FeedbackExample],
) -> (String, String) {
    let system_prompt = concat!(
        "You are an expert short-form vertical video producer (YouTube Shorts, TikTok, Reels). ",
        "Identify standalone, high-retention 20-60 second moments from the transcript window and signal spikes.\n",
        "Return ONLY valid JSON with this exact schema:\n",
        "{\n",
        "  \"candidates\": [\n",
        "    {\n",
        "      \"start_sec\": 120.0,\n",
        "      \"end_sec\": 154.0,\n",
        "      \"score\": 8.5,\n",
        "      \"reason\": \"Why this moment hooks viewers\",\n",
        "      \"hook_banner\": \"SHORT PUNCHY HOOK (MAX 8 WORDS)\",\n",
        "      \"social_title\": \"Compelling clip title\",\n",
        "      \"social_caption\": \"Short engaging caption\",\n",
        "      \"hashtags\": [\"#tag1\", \"#tag2\"],\n",
        "      \"suggested_layout\": \"face|split|blur|auto\"\n",
        "    }\n",
        "  ]\n",
        "}\n",
        "Rules: start_sec and end_sec must be numbers in seconds; score is 0.0 to 10.0; ",
        "suggested_layout must be one of \"face\", \"split\", \"blur\", or \"auto\"; ",
        "match User Preference Memory when available; output JSON only with no extra prose."
    )
    .to_string();

    let min_sec = window_cues
        .iter()
        .map(|c| c.start_sec.max(0.0))
        .fold(f64::INFINITY, f64::min);
    let max_sec = window_cues
        .iter()
        .map(|c| c.end_sec.max(0.0))
        .fold(0.0_f64, f64::max);
    let (win_start, win_end) = if min_sec.is_finite() {
        (min_sec, max_sec.max(min_sec))
    } else {
        (0.0, 0.0)
    };

    let mut user_prompt = String::with_capacity(4096);
    let _ = writeln!(
        user_prompt,
        "User Preference Memory — moments previously APPROVED vs REJECTED"
    );
    append_examples_block(&mut user_prompt, "APPROVED", approved_examples);
    append_examples_block(&mut user_prompt, "REJECTED", rejected_examples);
    let _ = writeln!(user_prompt);

    let _ = writeln!(
        user_prompt,
        "Signal Spikes (window {:.1}s .. {:.1}s):",
        win_start, win_end
    );
    let audio_spikes = top_spikes_in_range(audio_z, win_start, win_end);
    if audio_spikes.is_empty() {
        let _ = writeln!(user_prompt, "- Audio z-score peaks: (none)");
    } else {
        let formatted: Vec<String> = audio_spikes
            .iter()
            .map(|(t, z)| format!("[{}|{t:.1}s] z={z:.2}", format_mm_ss(*t)))
            .collect();
        let _ = writeln!(user_prompt, "- Audio z-score peaks: {}", formatted.join(", "));
    }

    if let Some(cz) = chat_z {
        let chat_spikes = top_spikes_in_range(cz, win_start, win_end);
        if chat_spikes.is_empty() {
            let _ = writeln!(user_prompt, "- Chat z-score peaks: (none)");
        } else {
            let formatted: Vec<String> = chat_spikes
                .iter()
                .map(|(t, z)| format!("[{}|{t:.1}s] z={z:.2}", format_mm_ss(*t)))
                .collect();
            let _ = writeln!(user_prompt, "- Chat z-score peaks: {}", formatted.join(", "));
        }
    }
    let _ = writeln!(user_prompt);

    let _ = writeln!(user_prompt, "Transcript:");
    for cue in window_cues {
        let text = cue.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        let _ = writeln!(user_prompt, "[{}] {}", format_mm_ss(cue.start_sec), text);
    }

    (system_prompt, user_prompt)
}

fn peak_z_in_window(series: &[(f64, f64)], start_sec: f64, end_sec: f64) -> f64 {
    if series.is_empty() {
        return 0.0;
    }

    let mut best: Option<f64> = None;
    for &(t, z) in series {
        if t.is_finite() && z.is_finite() && t >= start_sec && t <= end_sec {
            best = Some(match best {
                Some(cur) => cur.max(z),
                None => z,
            });
        }
    }
    if let Some(val) = best {
        return val;
    }

    let mid = 0.5 * (start_sec + end_sec);
    let nearest = series
        .iter()
        .copied()
        .filter(|(t, z)| t.is_finite() && z.is_finite())
        .min_by(|a, b| (a.0 - mid).abs().total_cmp(&(b.0 - mid).abs()));

    match nearest {
        Some((t, z)) if (t - mid).abs() <= NEAREST_SIGNAL_MAX_GAP_SEC => z,
        _ => 0.0,
    }
}

fn z_to_unit_score(peak_z: f64) -> f64 {
    if peak_z.is_finite() {
        ((peak_z + 1.0) / 5.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn parse_layout_mode(raw: Option<&str>) -> LayoutMode {
    match raw.map(str::trim).unwrap_or("").to_ascii_lowercase().as_str() {
        "face" => LayoutMode::Face,
        "split" => LayoutMode::Split,
        "blur" => LayoutMode::Blur,
        "passthrough" | "passthrough_vertical" => LayoutMode::PassthroughVertical,
        _ => LayoutMode::Auto,
    }
}

fn parse_json_f64(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    let n = if let Some(num) = v.as_f64() {
        num
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<f64>().ok()?
    } else {
        return None;
    };
    if n.is_finite() {
        Some(n)
    } else {
        None
    }
}

/// Parses LLM JSON output (including markdown-fenced JSON) into [`CandidateDraft`] items,
/// normalizing `score` (`0..=10` -> `0..=1`) and computing peak `audio` and optional `chat`
/// signal scores within `[start_sec, end_sec]`.
pub fn parse_llm_candidates_json(
    raw: &str,
    audio_z: &[(f64, f64)],
    chat_z: Option<&[(f64, f64)]>,
) -> Result<Vec<CandidateDraft>, AiError> {
    let json_slice = extract_json_payload(raw);
    let parsed: Value = serde_json::from_str(json_slice)
        .map_err(|e| AiError::Parse(format!("invalid LLM candidates JSON: {e}")))?;

    let items = if let Some(arr) = parsed.as_array() {
        arr
    } else if let Some(arr) = parsed.get("candidates").and_then(|v| v.as_array()) {
        arr
    } else {
        return Err(AiError::Parse(
            "LLM JSON missing `candidates` array".into(),
        ));
    };

    let mut drafts = Vec::with_capacity(items.len());
    for item in items {
        let Some(start_raw) = parse_json_f64(item.get("start_sec")) else {
            continue;
        };
        let Some(end_raw) = parse_json_f64(item.get("end_sec")) else {
            continue;
        };
        let start_sec = start_raw.max(0.0);
        let end_sec = end_raw.max(0.0);
        if end_sec <= start_sec {
            continue;
        }

        let llm_raw = parse_json_f64(item.get("score")).unwrap_or(0.0);
        let llm = (llm_raw / 10.0).clamp(0.0, 1.0);

        let audio = if audio_z.is_empty() {
            0.0
        } else {
            z_to_unit_score(peak_z_in_window(audio_z, start_sec, end_sec))
        };
        let chat = chat_z
            .filter(|s| !s.is_empty())
            .map(|cz| z_to_unit_score(peak_z_in_window(cz, start_sec, end_sec)));

        let final_score = match chat {
            Some(c) => 0.45 * llm + 0.25 * audio + 0.30 * c,
            None => 0.60 * llm + 0.40 * audio,
        };

        let str_field = |key: &str| {
            item.get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string()
        };

        let hashtags = item
            .get("hashtags")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let suggested_layout =
            parse_layout_mode(item.get("suggested_layout").and_then(|v| v.as_str()));

        drafts.push(CandidateDraft {
            start_sec,
            end_sec,
            scores: SignalScores { llm, audio, chat },
            final_score,
            reason: str_field("reason"),
            hook_banner: str_field("hook_banner"),
            social_title: str_field("social_title"),
            social_caption: str_field("social_caption"),
            hashtags,
            suggested_layout,
        });
    }

    Ok(drafts)
}

struct TranscriptWindow {
    cues: Vec<SubtitleCue>,
    signal_score: f64,
}

fn build_windows(
    cues: &[SubtitleCue],
    audio_z: &[(f64, f64)],
    chat_z: Option<&[(f64, f64)]>,
) -> Vec<TranscriptWindow> {
    let t_min = cues
        .iter()
        .map(|c| c.start_sec.max(0.0))
        .fold(f64::INFINITY, f64::min);
    let t_max = cues
        .iter()
        .map(|c| c.end_sec.max(0.0))
        .fold(0.0_f64, f64::max);

    if !t_min.is_finite() {
        return Vec::new();
    }

    let step = WINDOW_SEC - WINDOW_OVERLAP_SEC;
    let mut windows = Vec::new();
    let mut w_start = t_min;

    loop {
        let w_end = w_start + WINDOW_SEC;
        let win_cues: Vec<SubtitleCue> = cues
            .iter()
            .filter(|c| c.end_sec >= w_start && c.start_sec <= w_end)
            .cloned()
            .collect();

        if !win_cues.is_empty() {
            let a_peak = if audio_z.is_empty() {
                0.0
            } else {
                peak_z_in_window(audio_z, w_start, w_end)
            };
            let c_peak = chat_z
                .filter(|s| !s.is_empty())
                .map(|cz| peak_z_in_window(cz, w_start, w_end))
                .unwrap_or(f64::NEG_INFINITY);
            let signal_score = a_peak.max(c_peak);
            windows.push(TranscriptWindow {
                cues: win_cues,
                signal_score,
            });
        }

        if w_end >= t_max {
            break;
        }
        w_start += step;
    }

    windows
}

fn select_capped_windows(windows: Vec<TranscriptWindow>) -> Vec<TranscriptWindow> {
    if windows.len() <= MAX_WINDOWS_PER_STREAM {
        return windows;
    }

    let mut ranked: Vec<usize> = (0..windows.len()).collect();
    ranked.sort_by(|&a, &b| {
        windows[b]
            .signal_score
            .total_cmp(&windows[a].signal_score)
            .then_with(|| a.cmp(&b))
    });

    let mut selected = BTreeSet::new();
    let has_distinct_signal = windows
        .iter()
        .any(|w| (w.signal_score - windows[0].signal_score).abs() > 1e-6);

    if has_distinct_signal {
        // Reserve top 4 peak-signal windows, then fill remaining slots for uniform stream coverage
        for &idx in ranked.iter().take(4) {
            selected.insert(idx);
        }
    } else {
        // Flat/absent signal: evenly anchor first and last windows, then fill gaps uniformly
        selected.insert(0);
        selected.insert(windows.len() - 1);
    }

    while selected.len() < MAX_WINDOWS_PER_STREAM {
        let mut best_idx = None;
        let mut best_key = (0usize, f64::NEG_INFINITY);
        for i in 0..windows.len() {
            if selected.contains(&i) {
                continue;
            }
            let min_dist = selected
                .iter()
                .map(|&s| s.abs_diff(i))
                .min()
                .unwrap_or(windows.len());
            let key = (min_dist, windows[i].signal_score);
            if key.0 > best_key.0
                || (key.0 == best_key.0 && key.1.total_cmp(&best_key.1).is_gt())
            {
                best_key = key;
                best_idx = Some(i);
            }
        }
        let Some(pick) = best_idx else {
            break;
        };
        selected.insert(pick);
    }

    let mut indexed_windows: Vec<Option<TranscriptWindow>> = windows.into_iter().map(Some).collect();
    selected
        .into_iter()
        .filter_map(|idx| indexed_windows[idx].take())
        .collect()
}

/// Chunks transcript into overlapping 8-minute (`480s`, `60s` overlap) windows, caps long
/// streams at 6 highest-signal + uniformly covered windows, queries Gemini -> Groq -> custom
/// OpenAI with HTTP 429 exponential backoff, and parses candidate drafts.
pub async fn score_transcript_candidates(
    cues: &[SubtitleCue],
    audio_z: &[(f64, f64)],
    chat_z: Option<&[(f64, f64)]>,
    approved_examples: &[FeedbackExample],
    rejected_examples: &[FeedbackExample],
    cfg: &AiConfig,
) -> Result<Vec<CandidateDraft>, AiError> {
    if cues.is_empty() {
        return Ok(Vec::new());
    }

    let windows = select_capped_windows(build_windows(cues, audio_z, chat_z));
    if windows.is_empty() {
        return Ok(Vec::new());
    }

    let client = build_http_client()?;
    let mut all_candidates = Vec::new();
    let mut succeeded = 0usize;
    let mut last_err: Option<AiError> = None;

    for win in &windows {
        let (system_prompt, user_prompt) = build_scoring_prompt(
            &win.cues,
            audio_z,
            chat_z,
            approved_examples,
            rejected_examples,
        );

        match call_json_llm_and_parse(
            &client,
            cfg,
            &system_prompt,
            &user_prompt,
            |raw_json| parse_llm_candidates_json(raw_json, audio_z, chat_z),
        )
        .await
        {
            Ok(mut cands) => {
                succeeded += 1;
                all_candidates.append(&mut cands);
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    if succeeded == 0 {
        return Err(last_err.unwrap_or(AiError::MissingCredentials));
    }

    Ok(all_candidates)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use clipper_core::types::LayoutMode;

    use super::*;
    use crate::test_http::spawn_scripted_server;

    fn make_cues(times: &[(f64, f64, &str)]) -> Vec<SubtitleCue> {
        times
            .iter()
            .map(|&(s, e, text)| SubtitleCue {
                start_sec: s,
                end_sec: e,
                text: text.to_string(),
                words: vec![],
            })
            .collect()
    }

    #[test]
    fn build_scoring_prompt_injects_approved_and_rejected_examples_and_caps_at_five_each() {
        let cues = make_cues(&[
            (65.0, 72.0, "Wait what just happened?!"),
            (72.5, 80.0, "No way we actually clutched that 1v4!"),
        ]);
        let audio_z = vec![(70.0, 2.8), (75.0, 3.6)];
        let chat_z = vec![(74.0, 4.1)];

        let approved: Vec<FeedbackExample> = (0..7)
            .map(|i| FeedbackExample {
                action: "approve".into(),
                transcript_excerpt: format!("Approved clutch excerpt #{i}"),
                reason: format!("Approved reason #{i}"),
                duration_sec: 28.0 + i as f64,
            })
            .collect();
        let rejected: Vec<FeedbackExample> = (0..7)
            .map(|i| FeedbackExample {
                action: "reject".into(),
                transcript_excerpt: format!("Rejected filler excerpt #{i}"),
                reason: format!("Rejected reason #{i}"),
                duration_sec: 45.0 + i as f64,
            })
            .collect();

        let (sys, user) =
            build_scoring_prompt(&cues, &audio_z, Some(&chat_z), &approved, &rejected);

        assert!(sys.contains("candidates"));
        assert!(sys.contains("suggested_layout"));
        assert!(user.contains("User Preference Memory"));
        assert!(user.contains("APPROVED"));
        assert!(user.contains("REJECTED"));
        assert!(user.contains("Approved clutch excerpt #0"));
        assert!(user.contains("Approved clutch excerpt #4"));
        assert!(!user.contains("Approved clutch excerpt #5"));
        assert!(user.contains("Rejected filler excerpt #0"));
        assert!(user.contains("Rejected filler excerpt #4"));
        assert!(!user.contains("Rejected filler excerpt #5"));
        assert!(user.contains("[01:05] Wait what just happened?!"));
        assert!(user.contains("3.6"));
        assert!(user.contains("4.1"));
    }

    #[test]
    fn parse_llm_candidates_json_strips_markdown_fences_and_computes_signal_scores() {
        let fenced = r##"```json
        {
          "candidates": [
            {
              "start_sec": 60.0,
              "end_sec": 92.0,
              "score": 8.5,
              "reason": "Insane 1v4 clutch reaction",
              "hook_banner": "1V4 CLUTCH GILA",
              "social_title": "Clutch paling epic",
              "social_caption": "Nonton sampai habis!",
              "hashtags": ["#gaming", "#clutch"],
              "suggested_layout": "split"
            },
            {
              "start_sec": 120.0,
              "end_sec": 145.0,
              "score": 12.0,
              "reason": "Funny reaction",
              "hook_banner": "NGAKAK PARAH",
              "social_title": "Ngakak",
              "social_caption": "Wkwk",
              "hashtags": [],
              "suggested_layout": "face"
            }
          ]
        }
        ```"##;

        let audio_z = vec![(65.0, 1.5), (75.0, 3.0), (130.0, -2.0)];
        let chat_z = vec![(78.0, 4.0), (132.0, 1.5)];

        let drafts = parse_llm_candidates_json(fenced, &audio_z, Some(&chat_z))
            .expect("parse fenced json candidates");
        assert_eq!(drafts.len(), 2);

        assert!((drafts[0].start_sec - 60.0).abs() < 1e-9);
        assert!((drafts[0].end_sec - 92.0).abs() < 1e-9);
        assert!((drafts[0].scores.llm - 0.85).abs() < 1e-9);
        assert!((drafts[0].scores.audio - ((3.0 + 1.0) / 5.0)).abs() < 1e-9);
        assert!((drafts[0].scores.chat.unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(drafts[0].suggested_layout, LayoutMode::Split);
        assert_eq!(drafts[0].hashtags, vec!["#gaming", "#clutch"]);

        assert!((drafts[1].scores.llm - 1.0).abs() < 1e-9);
        assert!((drafts[1].scores.audio - 0.0).abs() < 1e-9);
        assert!((drafts[1].scores.chat.unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(drafts[1].suggested_layout, LayoutMode::Face);
    }

    #[tokio::test]
    async fn score_transcript_candidates_falls_back_from_gemini_429_to_groq() {
        let (gemini_url, gemini_hits, gemini_srv) = spawn_scripted_server(
            vec![
                (429, "Too Many Requests", "rate limit".into()),
                (429, "Too Many Requests", "rate limit".into()),
                (429, "Too Many Requests", "rate limit".into()),
            ],
            |_idx, req| {
                assert!(req.head.starts_with("POST /v1/interactions "));
                let body = String::from_utf8_lossy(&req.body);
                assert!(body.contains("\"model\":\"gemini-4-hydrogen\""));
            },
        )
        .await;

        let groq_payload = serde_json::json!({
            "choices": [{
                "message": {
                    "content": r##"{"candidates":[{"start_sec":10.0,"end_sec":38.0,"score":9.0,"reason":"Peak hype","hook_banner":"MOMEN EPIC","social_title":"Epic","social_caption":"Mantap","hashtags":["#epic"],"suggested_layout":"blur"}]}"##
                }
            }]
        })
        .to_string();

        let (groq_url, groq_hits, groq_srv) = spawn_scripted_server(
            vec![(200, "OK", groq_payload)],
            |_idx, req| {
                assert!(req.head.starts_with("POST /chat/completions "));
                let body = String::from_utf8_lossy(&req.body);
                assert!(body.contains("llama-3.3-70b-versatile"));
                assert!(body.contains("Approved sample"));
            },
        )
        .await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            groq_api_key: Some("groq_key".into()),
            gemini_base_url: Some(gemini_url),
            groq_base_url: Some(groq_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let cues = make_cues(&[(10.0, 20.0, "Here we go"), (20.0, 38.0, "Huge play!")]);
        let audio_z = vec![(25.0, 2.5)];
        let approved = vec![FeedbackExample {
            action: "approve".into(),
            transcript_excerpt: "Approved sample".into(),
            reason: "Great".into(),
            duration_sec: 30.0,
        }];

        let candidates =
            score_transcript_candidates(&cues, &audio_z, None, &approved, &[], &cfg)
                .await
                .expect("should fall back to Groq");

        gemini_srv.await.unwrap();
        groq_srv.await.unwrap();

        assert_eq!(gemini_hits.load(Ordering::SeqCst), 3);
        assert_eq!(groq_hits.load(Ordering::SeqCst), 1);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].suggested_layout, LayoutMode::Blur);
        assert!((candidates[0].scores.llm - 0.9).abs() < 1e-9);
        assert!(candidates[0].scores.chat.is_none());
    }

    #[tokio::test]
    async fn score_transcript_candidates_caps_long_streams_at_six_windows() {
        let cues: Vec<SubtitleCue> = (0..100)
            .map(|min| SubtitleCue {
                start_sec: (min as f64) * 60.0,
                end_sec: (min as f64) * 60.0 + 30.0,
                text: format!("Line at minute {min}"),
                words: vec![],
            })
            .collect();
        let audio_z: Vec<(f64, f64)> = (0..100)
            .map(|min| {
                let z = if min == 15 || min == 55 || min == 85 {
                    4.0
                } else {
                    0.1
                };
                ((min as f64) * 60.0 + 15.0, z)
            })
            .collect();

        let resp_body = serde_json::json!({
            "id": "v1_test_long_stream",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [{
                    "type": "text",
                    "text": r#"{"candidates":[]}"#
                }]
            }]
        })
        .to_string();

        let (gemini_url, gemini_hits, _gemini_srv) = spawn_scripted_server(
            vec![(200, "OK", resp_body); 10],
            |_, _| {},
        )
        .await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            gemini_base_url: Some(gemini_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let _ = score_transcript_candidates(&cues, &audio_z, None, &[], &[], &cfg)
            .await
            .expect("long stream scoring");

        assert_eq!(gemini_hits.load(Ordering::SeqCst), 6);
    }

    #[tokio::test]
    async fn score_transcript_candidates_handles_gemini_thought_part_and_custom_openai_fallback() {
        let (gemini_url, gemini_hits, gemini_srv) = spawn_scripted_server(
            vec![(503, "Service Unavailable", "overloaded".into())],
            |_, _| {},
        )
        .await;

        let custom_resp = serde_json::json!({
            "choices": [{
                "message": {
                    "content": r#"{"candidates":[{"start_sec":5.0,"end_sec":32.0,"score":7.5,"reason":"Nice","hook_banner":"NICE","social_title":"Nice","social_caption":"Cap","hashtags":[],"suggested_layout":"auto"}]}"#
                }
            }]
        })
        .to_string();

        let (custom_url, custom_hits, custom_srv) = spawn_scripted_server(
            vec![(200, "OK", custom_resp)],
            |_, req| {
                assert!(req.head.starts_with("POST /v1/chat/completions "));
                let body = String::from_utf8_lossy(&req.body);
                assert!(body.contains("qwen2.5-32b"));
            },
        )
        .await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            gemini_base_url: Some(gemini_url),
            custom_openai_url: Some(format!("{custom_url}/v1")),
            custom_llm_model: Some("qwen2.5-32b".into()),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let cues = make_cues(&[(5.0, 32.0, "Clutch moment")]);
        let res = score_transcript_candidates(&cues, &[], None, &[], &[], &cfg)
            .await
            .expect("custom openai fallback");
        gemini_srv.await.unwrap();
        custom_srv.await.unwrap();

        assert_eq!(gemini_hits.load(Ordering::SeqCst), 1);
        assert_eq!(custom_hits.load(Ordering::SeqCst), 1);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].suggested_layout, LayoutMode::Auto);
    }

    #[tokio::test]
    async fn score_transcript_candidates_falls_back_from_hydrogen_503_to_flash_lite() {
        let fallback_resp = serde_json::json!({
            "id": "v1_test_fallback",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [{
                    "type": "text",
                    "text": r##"{"candidates":[{"start_sec":12.0,"end_sec":42.0,"score":8.8,"reason":"Big laugh","hook_banner":"NGAKAK","social_title":"Funny clip","social_caption":"Lucu banget","hashtags":["#lucu"],"suggested_layout":"face"}]}"##
                }]
            }]
        })
        .to_string();

        let (gemini_url, gemini_hits, gemini_srv) = spawn_scripted_server(
            vec![
                (503, "Service Unavailable", "high demand".into()),
                (200, "OK", fallback_resp),
            ],
            |idx, req| {
                let body = String::from_utf8_lossy(&req.body);
                if idx == 0 {
                    assert!(body.contains("\"model\":\"gemini-4-hydrogen\""));
                } else {
                    assert!(body.contains("\"model\":\"gemini-3.5-flash-lite\""));
                }
            },
        )
        .await;

        let cfg = AiConfig {
            gemini_api_key: Some("gem_key".into()),
            gemini_base_url: Some(gemini_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let cues = make_cues(&[(12.0, 42.0, "Hilarious reaction")]);
        let res = score_transcript_candidates(&cues, &[], None, &[], &[], &cfg)
            .await
            .expect("should fall back from gemini-4-hydrogen 503 to gemini-3.5-flash-lite");
        gemini_srv.await.unwrap();

        assert_eq!(gemini_hits.load(Ordering::SeqCst), 2);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].suggested_layout, LayoutMode::Face);
        assert!((res[0].scores.llm - 0.88).abs() < 1e-9);
    }

    #[tokio::test]
    async fn score_transcript_candidates_requires_credentials_when_cues_nonempty() {
        let cues = make_cues(&[(0.0, 25.0, "Hello world")]);
        let err = score_transcript_candidates(&cues, &[], None, &[], &[], &AiConfig::default())
            .await
            .expect_err("expected MissingCredentials");
        assert!(matches!(err, AiError::MissingCredentials));
    }
}
