use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clipper_core::ass::regroup_words_into_short_cues;
use clipper_core::types::{SubtitleCue, TranscriptResult, WordTiming};
use serde_json::Value;
use tokio::process::Command;

use crate::provider::{
    build_http_client, groq_base_url, non_empty, openai_transcribe_url, retry_delay,
};
use crate::{AiConfig, AiError};

const MAX_GROQ_CHUNK_BYTES: u64 = 20 * 1024 * 1024;
const WHISPER_MODEL: &str = "whisper-large-v3-turbo";
const TIER2_MAX_RETRIES: usize = 3;
const REGROUP_MAX_WORDS: usize = 6;
const REGROUP_MAX_GAP_SEC: f64 = 0.5;
const WORD_ASSIGN_MAX_GAP_SEC: f64 = 0.5;

static TMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, AiError> {
        let seq = TMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), seq));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sanitize_offset(offset: f64) -> f64 {
    if offset.is_finite() && offset >= 0.0 {
        offset
    } else {
        0.0
    }
}

fn parse_finite_nonneg(val: Option<&Value>) -> Option<f64> {
    let v = val?.as_f64()?;
    if v.is_finite() {
        Some(v.max(0.0))
    } else {
        None
    }
}

fn parse_word_array(arr: &[Value], offset: f64) -> Vec<WordTiming> {
    let mut words = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(raw_word) = item
            .get("word")
            .or_else(|| item.get("text"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let cleaned = collapse_whitespace(raw_word);
        if cleaned.is_empty() {
            continue;
        }
        let Some(start) = parse_finite_nonneg(item.get("start")) else {
            continue;
        };
        let end = parse_finite_nonneg(item.get("end")).unwrap_or(start);
        let start_sec = start + offset;
        let end_sec = (end + offset).max(start_sec);
        words.push(WordTiming {
            word: cleaned,
            start_sec,
            end_sec,
        });
    }
    words
}

fn assign_words_to_segments(cues: &mut [SubtitleCue], words: Vec<WordTiming>) {
    if cues.is_empty() || words.is_empty() {
        return;
    }

    for word in words {
        let mid = 0.5 * (word.start_sec + word.end_sec);
        let mut best_idx: Option<usize> = None;
        let mut best_score = (f64::INFINITY, f64::INFINITY);

        for (idx, cue) in cues.iter().enumerate() {
            let gap = if mid < cue.start_sec {
                cue.start_sec - mid
            } else if mid > cue.end_sec {
                mid - cue.end_sec
            } else {
                0.0
            };
            if gap > WORD_ASSIGN_MAX_GAP_SEC {
                continue;
            }
            let center_dist = (mid - 0.5 * (cue.start_sec + cue.end_sec)).abs();
            let score = (gap, center_dist);
            if score < best_score {
                best_score = score;
                best_idx = Some(idx);
            }
        }

        if let Some(idx) = best_idx {
            cues[idx].words.push(word);
        }
    }
}

/// Parses OpenAI / Groq `verbose_json` responses into a [`TranscriptResult`], shifting all
/// timestamps by `time_offset_sec` and attaching word timings into their enclosing segment cues
/// (or regrouping via [`regroup_words_into_short_cues`] when only `words[]` are present).
pub fn parse_groq_verbose_json(
    raw: &str,
    time_offset_sec: f64,
) -> Result<TranscriptResult, AiError> {
    let root: Value = serde_json::from_str(raw)
        .map_err(|e| AiError::Parse(format!("invalid Groq verbose_json: {e}")))?;
    let obj = root
        .as_object()
        .ok_or_else(|| AiError::Parse("Groq verbose_json root must be a JSON object".into()))?;

    if !obj.contains_key("segments") && !obj.contains_key("words") && !obj.contains_key("text") {
        return Err(AiError::Parse(
            "Groq verbose_json missing segments, words, and text".into(),
        ));
    }

    let offset = sanitize_offset(time_offset_sec);
    let language = obj
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let top_words = obj
        .get("words")
        .and_then(|v| v.as_array())
        .map(|arr| parse_word_array(arr, offset))
        .unwrap_or_default();

    let segments = obj.get("segments").and_then(|v| v.as_array());
    let mut cues = Vec::new();

    if let Some(segs) = segments.filter(|s| !s.is_empty()) {
        for seg in segs {
            let Some(seg_start_raw) = parse_finite_nonneg(seg.get("start")) else {
                continue;
            };
            let seg_end_raw = parse_finite_nonneg(seg.get("end")).unwrap_or(seg_start_raw);
            let start_sec = seg_start_raw + offset;
            let end_sec = (seg_end_raw + offset).max(start_sec);

            let seg_words = seg
                .get("words")
                .and_then(|v| v.as_array())
                .map(|arr| parse_word_array(arr, offset))
                .unwrap_or_default();

            let mut text = seg
                .get("text")
                .and_then(|v| v.as_str())
                .map(collapse_whitespace)
                .unwrap_or_default();
            if text.is_empty() && !seg_words.is_empty() {
                text = seg_words
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            if text.is_empty() && seg_words.is_empty() && top_words.is_empty() {
                continue;
            }

            cues.push(SubtitleCue {
                start_sec,
                end_sec,
                text,
                words: seg_words,
            });
        }

        if !top_words.is_empty() && cues.iter().all(|c| c.words.is_empty()) {
            assign_words_to_segments(&mut cues, top_words);
        }

        for cue in &mut cues {
            if cue.text.is_empty() && !cue.words.is_empty() {
                cue.text = cue
                    .words
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }
        cues.retain(|c| !c.text.is_empty() || !c.words.is_empty());
    } else if !top_words.is_empty() {
        cues = regroup_words_into_short_cues(&top_words, REGROUP_MAX_WORDS, REGROUP_MAX_GAP_SEC);
    } else if let Some(text) = obj
        .get("text")
        .and_then(|v| v.as_str())
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
    {
        let duration = parse_finite_nonneg(obj.get("duration")).unwrap_or(2.0).max(0.1);
        cues.push(SubtitleCue {
            start_sec: offset,
            end_sec: offset + duration,
            text,
            words: Vec::new(),
        });
    }

    let has_word_timestamps = cues.iter().any(|c| !c.words.is_empty());
    Ok(TranscriptResult {
        language,
        has_word_timestamps,
        cues,
    })
}

/// Concatenates cues across multiple chunk transcripts in order.
pub fn merge_transcript_chunks(chunks: Vec<TranscriptResult>) -> TranscriptResult {
    let mut language = String::new();
    let mut cues = Vec::new();
    let mut non_empty_count = 0usize;
    let mut flagged_word_count = 0usize;

    for chunk in chunks {
        if language.is_empty() && !chunk.language.trim().is_empty() {
            language = chunk.language.trim().to_string();
        }
        if !chunk.cues.is_empty() {
            non_empty_count += 1;
            if chunk.has_word_timestamps {
                flagged_word_count += 1;
            }
            cues.extend(chunk.cues);
        }
    }

    let has_word_timestamps = cues.iter().any(|c| !c.words.is_empty())
        || (non_empty_count > 0 && flagged_word_count == non_empty_count);

    TranscriptResult {
        language,
        has_word_timestamps,
        cues,
    }
}

fn is_whisper_special_token(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || (trimmed.starts_with("[_") && trimmed.ends_with(']'))
        || (trimmed.starts_with("<|") && trimmed.ends_with("|>"))
        || trimmed.eq_ignore_ascii_case("[BLANK_AUDIO]")
}

fn is_punctuation_only(tok: &str) -> bool {
    !tok.is_empty() && tok.chars().all(|c| !c.is_alphanumeric())
}

fn parse_whisper_offsets_ms(obj: &Value) -> Option<(f64, f64)> {
    let offsets = obj.get("offsets")?;
    let from_ms = offsets.get("from").and_then(|v| v.as_f64())?;
    let to_ms = offsets.get("to").and_then(|v| v.as_f64())?;
    if !from_ms.is_finite() || !to_ms.is_finite() {
        return None;
    }
    let start = (from_ms / 1000.0).max(0.0);
    let end = (to_ms / 1000.0).max(start);
    Some((start, end))
}

fn parse_whisper_tokens(tokens: &[Value]) -> Vec<WordTiming> {
    let raw_tokens: Vec<(&str, f64, f64)> = tokens
        .iter()
        .filter_map(|tok| {
            let text = tok.get("text").and_then(|v| v.as_str())?;
            if is_whisper_special_token(text) {
                return None;
            }
            let (start, end) = parse_whisper_offsets_ms(tok)?;
            Some((text, start, end))
        })
        .collect();

    if raw_tokens.is_empty() {
        return Vec::new();
    }

    let has_leading_space = raw_tokens
        .iter()
        .any(|(t, _, _)| t.starts_with(' ') || t.starts_with('\t'));

    let mut words: Vec<WordTiming> = Vec::new();
    for (raw, start, end) in raw_tokens {
        let piece = raw.trim();
        if piece.is_empty() {
            continue;
        }
        let starts_new_word = if has_leading_space {
            raw.starts_with(' ') || raw.starts_with('\t') || words.is_empty()
        } else {
            words.is_empty() || !is_punctuation_only(piece)
        };

        if starts_new_word {
            words.push(WordTiming {
                word: piece.to_string(),
                start_sec: start,
                end_sec: end,
            });
        } else if let Some(prev) = words.last_mut() {
            prev.word.push_str(piece);
            prev.end_sec = prev.end_sec.max(end);
        }
    }
    words
}

/// Parses `whisper-cli -ojf` JSON output (`transcription[].{offsets.{from,to}, text, tokens[]}`).
pub fn parse_whisper_cpp_json(raw: &str) -> Result<TranscriptResult, AiError> {
    let root: Value = serde_json::from_str(raw)
        .map_err(|e| AiError::Parse(format!("invalid whisper.cpp JSON: {e}")))?;

    let transcription = root
        .get("transcription")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AiError::Parse("whisper.cpp JSON missing `transcription` array".into()))?;

    let language = root
        .get("result")
        .and_then(|r| r.get("language"))
        .or_else(|| root.get("params").and_then(|p| p.get("language")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let mut cues = Vec::new();
    for seg in transcription {
        let Some((start_sec, end_sec)) = parse_whisper_offsets_ms(seg) else {
            continue;
        };
        let words = seg
            .get("tokens")
            .and_then(|v| v.as_array())
            .map(|arr| parse_whisper_tokens(arr))
            .unwrap_or_default();

        let raw_text = seg
            .get("text")
            .and_then(|v| v.as_str())
            .map(collapse_whitespace)
            .unwrap_or_default();
        if raw_text.eq_ignore_ascii_case("[BLANK_AUDIO]") {
            continue;
        }
        let text = if !raw_text.is_empty() {
            raw_text
        } else {
            words
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        if text.is_empty() && words.is_empty() {
            continue;
        }

        cues.push(SubtitleCue {
            start_sec,
            end_sec,
            text,
            words,
        });
    }

    let has_word_timestamps = cues.iter().any(|c| !c.words.is_empty());
    Ok(TranscriptResult {
        language,
        has_word_timestamps,
        cues,
    })
}

async fn run_command_checked(program: &Path, args: &[String]) -> Result<std::process::Output, AiError> {
    let mut cmd = Command::new(program);
    for (k, v) in clipper_core::runtime::media_env_overrides() {
        cmd.env(k, v);
    }
    let output = cmd.args(args).output().await.map_err(|e| {
        AiError::Process(format!("failed to spawn `{}`: {e}", program.display()))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(AiError::Process(format!(
            "`{}` exited with {:?}: {detail}",
            program.display(),
            output.status.code()
        )));
    }

    Ok(output)
}

async fn probe_audio_duration_sec(path: &Path) -> Result<f64, AiError> {
    let args = vec![
        "-v".to_string(),
        "error".to_string(),
        "-show_entries".to_string(),
        "format=duration".to_string(),
        "-of".to_string(),
        "default=noprint_wrappers=1:nokey=1".to_string(),
        path.to_string_lossy().into_owned(),
    ];
    let ffprobe = clipper_core::runtime::ffprobe_bin();
    let output = run_command_checked(&ffprobe, &args).await?;
    let raw = String::from_utf8_lossy(&output.stdout);
    let dur: f64 = raw.trim().parse().map_err(|e| {
        AiError::Parse(format!("failed to parse ffprobe duration `{}`: {e}", raw.trim()))
    })?;
    if !dur.is_finite() || dur <= 0.0 {
        return Err(AiError::Parse(format!(
            "invalid non-positive ffprobe duration: {dur}"
        )));
    }
    Ok(dur)
}

fn collect_sorted_chunks(dir: &Path) -> Result<Vec<PathBuf>, AiError> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file())
        .collect();
    paths.sort();
    Ok(paths)
}

async fn slice_ogg_chunks(
    ffmpeg: &Path,
    audio_ogg_path: &Path,
    tmp_dir: &Path,
    total_dur: f64,
    seg_sec: u64,
    reencode: bool,
) -> Result<Vec<PathBuf>, AiError> {
    let input_str = audio_ogg_path.to_string_lossy().into_owned();
    let step = seg_sec.max(1) as f64;
    let mut offset = 0.0_f64;
    let mut idx = 0usize;
    let mut chunks = Vec::new();

    while offset < total_dur - 0.05 && idx < 500 {
        let out_path = tmp_dir.join(format!("chunk_{idx:03}.ogg"));
        let out_str = out_path.to_string_lossy().into_owned();
        let mut args = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-ss".into(),
            format!("{offset:.3}"),
            "-t".into(),
            seg_sec.max(1).to_string(),
            "-i".into(),
            input_str.clone(),
            "-vn".into(),
        ];
        if reencode {
            args.extend([
                "-ac".into(),
                "1".into(),
                "-ar".into(),
                "16000".into(),
                "-c:a".into(),
                "libopus".into(),
                "-b:a".into(),
                "32k".into(),
            ]);
        } else {
            args.extend(["-c:a".into(), "copy".into()]);
        }
        args.push(out_str);

        run_command_checked(ffmpeg, &args).await?;
        let has_data = std::fs::metadata(&out_path)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false);
        if !has_data {
            let _ = std::fs::remove_file(&out_path);
            break;
        }
        chunks.push(out_path);
        offset += step;
        idx += 1;
    }

    Ok(chunks)
}

async fn split_audio_into_ogg_chunks(
    audio_ogg_path: &Path,
    tmp_dir: &Path,
    max_bytes: u64,
    file_size: u64,
) -> Result<Vec<PathBuf>, AiError> {
    let total_dur = probe_audio_duration_sec(audio_ogg_path).await.unwrap_or(3600.0);
    let bytes_per_sec = (file_size as f64 / total_dur.max(0.1)).max(1.0);
    let target_bytes = (max_bytes as f64 * 0.80).max(1024.0);
    let copy_seg_sec = (target_bytes / bytes_per_sec).floor().clamp(1.0, 3600.0) as u64;

    let ffmpeg = clipper_core::runtime::ffmpeg_bin();
    let copy_res = slice_ogg_chunks(&ffmpeg, audio_ogg_path, tmp_dir, total_dur, copy_seg_sec, false).await;
    if let Ok(chunks) = copy_res {
        if !chunks.is_empty()
            && chunks
                .iter()
                .all(|p| std::fs::metadata(p).map(|m| m.len() <= max_bytes).unwrap_or(false))
        {
            return Ok(chunks);
        }
    }

    for p in collect_sorted_chunks(tmp_dir)? {
        let _ = std::fs::remove_file(p);
    }

    let opus_seg_sec = ((max_bytes as f64 * 0.75) / 4_500.0)
        .floor()
        .clamp(1.0, 3600.0) as u64;
    let chunks = slice_ogg_chunks(&ffmpeg, audio_ogg_path, tmp_dir, total_dur, opus_seg_sec, true).await?;
    if chunks.is_empty() {
        return Err(AiError::Process("ffmpeg produced zero audio chunks".into()));
    }
    Ok(chunks)
}

async fn upload_whisper_chunk(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &str,
    chunk_path: &Path,
    time_offset_sec: f64,
    cfg: &AiConfig,
) -> Result<TranscriptResult, AiError> {
    let bytes = tokio::fs::read(chunk_path).await?;
    let filename = chunk_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audio.ogg")
        .to_string();

    let total_attempts = TIER2_MAX_RETRIES + 1;
    for attempt in 0..total_attempts {
        let file_part = reqwest::multipart::Part::bytes(bytes.clone())
            .file_name(filename.clone())
            .mime_str("audio/ogg")
            .map_err(AiError::Network)?;

        let form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("model", WHISPER_MODEL)
            .text("response_format", "verbose_json")
            .text("timestamp_granularities[]", "word")
            .text("timestamp_granularities[]", "segment");

        let resp = client
            .post(endpoint)
            .bearer_auth(api_key)
            .multipart(form)
            .send()
            .await?;

        let status = resp.status().as_u16();
        let body = resp.text().await?;

        if status == 429 {
            if attempt + 1 < total_attempts {
                tokio::time::sleep(retry_delay(cfg, attempt)).await;
                continue;
            }
            return Err(AiError::RateLimited(body));
        }

        if !(200..300).contains(&status) {
            return Err(AiError::HttpStatus { status, body });
        }

        return parse_groq_verbose_json(&body, time_offset_sec);
    }

    Err(AiError::RateLimited("whisper retry limit reached".into()))
}

fn resolve_tier2_endpoint_and_key(cfg: &AiConfig) -> Option<(String, &str)> {
    if let Some(key) = non_empty(cfg.groq_api_key.as_ref()) {
        return Some((openai_transcribe_url(groq_base_url(cfg)), key));
    }
    if let (Some(url), Some(key)) = (
        non_empty(cfg.custom_openai_url.as_ref()),
        non_empty(cfg.custom_openai_key.as_ref()),
    ) {
        return Some((openai_transcribe_url(url), key));
    }
    None
}

async fn transcribe_tier2_with_limit(
    audio_ogg_path: &Path,
    cfg: &AiConfig,
    max_chunk_bytes: u64,
) -> Result<TranscriptResult, AiError> {
    let (endpoint, api_key) =
        resolve_tier2_endpoint_and_key(cfg).ok_or(AiError::MissingCredentials)?;
    let client = build_http_client()?;
    let file_size = tokio::fs::metadata(audio_ogg_path).await?.len();

    if file_size <= max_chunk_bytes {
        return upload_whisper_chunk(&client, &endpoint, api_key, audio_ogg_path, 0.0, cfg).await;
    }

    let tmp_dir = TempDirGuard::create("clipper_ai_ogg_chunks")?;
    let chunks =
        split_audio_into_ogg_chunks(audio_ogg_path, tmp_dir.path(), max_chunk_bytes, file_size)
            .await?;

    let mut results = Vec::with_capacity(chunks.len());
    let mut cumulative_offset_sec = 0.0;
    for chunk in chunks {
        let dur = probe_audio_duration_sec(&chunk).await?;
        let part = upload_whisper_chunk(
            &client,
            &endpoint,
            api_key,
            &chunk,
            cumulative_offset_sec,
            cfg,
        )
        .await?;
        results.push(part);
        cumulative_offset_sec += dur;
    }

    Ok(merge_transcript_chunks(results))
}

async fn transcribe_tier3_whisper_cpp(
    audio_ogg_path: &Path,
    cfg: &AiConfig,
) -> Result<TranscriptResult, AiError> {
    let cli_path = cfg
        .whisper_cli_path
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(AiError::MissingCredentials)?;
    let model_path = cfg
        .whisper_model_path
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(AiError::MissingCredentials)?;

    let tmp_dir = TempDirGuard::create("clipper_ai_whisper_cpp")?;
    let wav_path = tmp_dir.path().join("input_16k.wav");
    let wav_str = wav_path.to_string_lossy().into_owned();

    let ffmpeg_args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        audio_ogg_path.to_string_lossy().into_owned(),
        "-vn".into(),
        "-ac".into(),
        "1".into(),
        "-ar".into(),
        "16000".into(),
        "-c:a".into(),
        "pcm_s16le".into(),
        wav_str.clone(),
    ];
    let ffmpeg = clipper_core::runtime::ffmpeg_bin();
    run_command_checked(&ffmpeg, &ffmpeg_args).await?;

    let whisper_args = vec![
        "-m".into(),
        model_path.to_string_lossy().into_owned(),
        "-f".into(),
        wav_str.clone(),
        "-ojf".into(),
    ];
    let output = run_command_checked(cli_path, &whisper_args).await?;

    let json_sidecar = PathBuf::from(format!("{wav_str}.json"));
    let json_alt = wav_path.with_extension("json");
    let raw_json = if json_sidecar.is_file() {
        tokio::fs::read_to_string(&json_sidecar).await?
    } else if json_alt.is_file() {
        tokio::fs::read_to_string(&json_alt).await?
    } else {
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    parse_whisper_cpp_json(&raw_json)
}

pub(crate) async fn transcribe_audio_with_chunk_limit(
    existing_native: Option<TranscriptResult>,
    audio_ogg_path: &Path,
    require_words: bool,
    cfg: &AiConfig,
    max_chunk_bytes: u64,
) -> Result<TranscriptResult, AiError> {
    let fallback_native = existing_native.filter(|t| !t.cues.is_empty());
    if let Some(ref native) = fallback_native {
        if !require_words || native.has_word_timestamps {
            return Ok(native.clone());
        }
    }

    let mut last_err: Option<AiError> = None;

    if resolve_tier2_endpoint_and_key(cfg).is_some() {
        match transcribe_tier2_with_limit(audio_ogg_path, cfg, max_chunk_bytes).await {
            Ok(transcript) => return Ok(transcript),
            Err(err) => last_err = Some(err),
        }
    }

    if cfg
        .whisper_cli_path
        .as_ref()
        .is_some_and(|p| !p.as_os_str().is_empty())
        && cfg
            .whisper_model_path
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty())
    {
        match transcribe_tier3_whisper_cpp(audio_ogg_path, cfg).await {
            Ok(transcript) => return Ok(transcript),
            Err(err) => last_err = Some(err),
        }
    }

    if let Some(native) = fallback_native {
        return Ok(native);
    }

    Err(last_err.unwrap_or(AiError::MissingCredentials))
}

/// Executes 3-tier zero-cost ASR:
/// 1. Native captions short-circuit (0 API calls when non-empty and satisfying `require_words`).
/// 2. Cloud Whisper (`groq_api_key` or `custom_openai_url` + key) with >20 MB FFmpeg chunking and 429 retry/backoff.
/// 3. Local `whisper-cli -ojf` CPU fallback.
/// Falls back to non-empty `existing_native` if Tiers 2 and 3 fail.
pub async fn transcribe_audio_tiered(
    existing_native: Option<TranscriptResult>,
    audio_ogg_path: &Path,
    require_words: bool,
    cfg: &AiConfig,
) -> Result<TranscriptResult, AiError> {
    transcribe_audio_with_chunk_limit(
        existing_native,
        audio_ogg_path,
        require_words,
        cfg,
        MAX_GROQ_CHUNK_BYTES,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use clipper_core::types::{SubtitleCue, WordTiming};

    use super::*;
    use crate::test_http::spawn_scripted_server;

    fn sample_native_without_words() -> TranscriptResult {
        TranscriptResult {
            language: "en".into(),
            has_word_timestamps: false,
            cues: vec![SubtitleCue {
                start_sec: 1.0,
                end_sec: 3.0,
                text: "Native line".into(),
                words: vec![],
            }],
        }
    }

    fn sample_native_with_words() -> TranscriptResult {
        TranscriptResult {
            language: "en".into(),
            has_word_timestamps: true,
            cues: vec![SubtitleCue {
                start_sec: 1.0,
                end_sec: 2.0,
                text: "Hello world".into(),
                words: vec![
                    WordTiming {
                        word: "Hello".into(),
                        start_sec: 1.0,
                        end_sec: 1.4,
                    },
                    WordTiming {
                        word: "world".into(),
                        start_sec: 1.5,
                        end_sec: 2.0,
                    },
                ],
            }],
        }
    }

    #[test]
    fn parse_groq_verbose_json_attaches_words_to_segments_and_applies_offset() {
        let raw = r#"{
            "task": "transcribe",
            "language": "english",
            "duration": 5.0,
            "text": "First cue here. Second cue!",
            "words": [
                { "word": "First", "start": 0.1, "end": 0.5 },
                { "word": "cue", "start": 0.55, "end": 0.9 },
                { "word": "here.", "start": 0.95, "end": 1.4 },
                { "word": "Second", "start": 2.2, "end": 2.7 },
                { "word": "cue!", "start": 2.75, "end": 3.3 }
            ],
            "segments": [
                { "id": 0, "start": 0.0, "end": 1.5, "text": " First cue here." },
                { "id": 1, "start": 2.0, "end": 3.5, "text": " Second cue!" }
            ]
        }"#;

        let parsed = parse_groq_verbose_json(raw, 120.0).expect("parse groq verbose json");
        assert_eq!(parsed.language, "english");
        assert!(parsed.has_word_timestamps);
        assert_eq!(parsed.cues.len(), 2);

        assert!((parsed.cues[0].start_sec - 120.0).abs() < 1e-9);
        assert!((parsed.cues[0].end_sec - 121.5).abs() < 1e-9);
        assert_eq!(parsed.cues[0].text, "First cue here.");
        assert_eq!(parsed.cues[0].words.len(), 3);
        assert_eq!(parsed.cues[0].words[0].word, "First");
        assert!((parsed.cues[0].words[0].start_sec - 120.1).abs() < 1e-9);
        assert!((parsed.cues[0].words[2].end_sec - 121.4).abs() < 1e-9);

        assert!((parsed.cues[1].start_sec - 122.0).abs() < 1e-9);
        assert!((parsed.cues[1].end_sec - 123.5).abs() < 1e-9);
        assert_eq!(parsed.cues[1].words.len(), 2);
        assert_eq!(parsed.cues[1].words[1].word, "cue!");
        assert!((parsed.cues[1].words[1].end_sec - 123.3).abs() < 1e-9);
    }

    #[test]
    fn parse_groq_verbose_json_regroups_words_when_segments_missing_and_merges_chunks() {
        let chunk0_raw = r#"{
            "language": "id",
            "words": [
                { "word": "Ini", "start": 0.0, "end": 0.3 },
                { "word": "momen", "start": 0.3, "end": 0.7 },
                { "word": "gila!", "start": 0.7, "end": 1.1 },
                { "word": "Lanjut", "start": 2.5, "end": 2.9 },
                { "word": "lagi", "start": 2.9, "end": 3.2 }
            ]
        }"#;
        let chunk1_raw = r#"{
            "language": "id",
            "segments": [
                { "start": 0.2, "end": 1.4, "text": "Penutup epic" }
            ],
            "words": [
                { "word": "Penutup", "start": 0.2, "end": 0.8 },
                { "word": "epic", "start": 0.8, "end": 1.4 }
            ]
        }"#;

        let c0 = parse_groq_verbose_json(chunk0_raw, 0.0).expect("chunk 0");
        assert!(c0.has_word_timestamps);
        assert_eq!(c0.cues.len(), 2);
        assert_eq!(c0.cues[0].text, "Ini momen gila!");
        assert_eq!(c0.cues[1].text, "Lanjut lagi");

        let c1 = parse_groq_verbose_json(chunk1_raw, 3600.0).expect("chunk 1");
        let merged = merge_transcript_chunks(vec![c0, c1]);
        assert_eq!(merged.language, "id");
        assert!(merged.has_word_timestamps);
        assert_eq!(merged.cues.len(), 3);
        assert!((merged.cues[2].start_sec - 3600.2).abs() < 1e-9);
        assert!((merged.cues[2].words[1].end_sec - 3601.4).abs() < 1e-9);
    }

    #[test]
    fn parse_whisper_cpp_json_extracts_cues_and_bpe_words() {
        let raw = r#"{
            "result": { "language": "en" },
            "transcription": [
                {
                    "offsets": { "from": 500, "to": 2400 },
                    "text": " Amazing clutch!",
                    "tokens": [
                        { "text": "[_BEG_]", "offsets": { "from": 500, "to": 500 } },
                        { "text": " Ama", "offsets": { "from": 500, "to": 900 } },
                        { "text": "zing", "offsets": { "from": 900, "to": 1300 } },
                        { "text": " clutch", "offsets": { "from": 1350, "to": 2100 } },
                        { "text": "!", "offsets": { "from": 2100, "to": 2200 } }
                    ]
                },
                {
                    "offsets": { "from": 3000, "to": 4500 },
                    "text": " Let's go",
                    "tokens": [
                        { "text": " Let's", "offsets": { "from": 3000, "to": 3600 } },
                        { "text": " go", "offsets": { "from": 3650, "to": 4300 } }
                    ]
                }
            ]
        }"#;

        let parsed = parse_whisper_cpp_json(raw).expect("parse whisper.cpp json");
        assert_eq!(parsed.language, "en");
        assert!(parsed.has_word_timestamps);
        assert_eq!(parsed.cues.len(), 2);

        assert!((parsed.cues[0].start_sec - 0.5).abs() < 1e-9);
        assert!((parsed.cues[0].end_sec - 2.4).abs() < 1e-9);
        assert_eq!(parsed.cues[0].text, "Amazing clutch!");
        assert_eq!(parsed.cues[0].words.len(), 2);
        assert_eq!(parsed.cues[0].words[0].word, "Amazing");
        assert!((parsed.cues[0].words[0].start_sec - 0.5).abs() < 1e-9);
        assert!((parsed.cues[0].words[0].end_sec - 1.3).abs() < 1e-9);
        assert_eq!(parsed.cues[0].words[1].word, "clutch!");
        assert!((parsed.cues[0].words[1].end_sec - 2.2).abs() < 1e-9);

        assert_eq!(parsed.cues[1].words.len(), 2);
        assert_eq!(parsed.cues[1].words[0].word, "Let's");
        assert_eq!(parsed.cues[1].words[1].word, "go");
    }

    #[tokio::test]
    async fn tier1_short_circuits_with_zero_http_calls_when_native_satisfies_require_words() {
        let (base_url, hits, _server) = spawn_scripted_server(vec![], |_, _| {}).await;
        let cfg = AiConfig {
            groq_api_key: Some("gsk_test".into()),
            groq_base_url: Some(base_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let missing_path = std::env::temp_dir().join("clipper_ai_nonexistent_tier1.ogg");

        let res = transcribe_audio_tiered(
            Some(sample_native_with_words()),
            &missing_path,
            true,
            &cfg,
        )
        .await
        .expect("tier 1 short-circuit with words");
        assert_eq!(res.cues.len(), 1);
        assert!(res.has_word_timestamps);
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let res_no_words = transcribe_audio_tiered(
            Some(sample_native_without_words()),
            &missing_path,
            false,
            &cfg,
        )
        .await
        .expect("tier 1 short-circuit without requiring words");
        assert_eq!(res_no_words.cues[0].text, "Native line");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn tier2_groq_retries_429_and_parses_multipart_verbose_json() {
        let tmp_dir = TempDirGuard::create("clipper_ai_t2_retry").unwrap();
        let ogg_path = tmp_dir.path().join("sample.ogg");
        std::fs::write(&ogg_path, b"OggS-fake-audio-payload").unwrap();

        let ok_body = r#"{
            "language": "en",
            "segments": [{ "start": 0.0, "end": 1.6, "text": "Boom headshot" }],
            "words": [
                { "word": "Boom", "start": 0.0, "end": 0.6 },
                { "word": "headshot", "start": 0.6, "end": 1.6 }
            ]
        }"#
        .to_string();

        let (base_url, hits, server) = spawn_scripted_server(
            vec![
                (429, "Too Many Requests", r#"{"error":"rate_limit"}"#.into()),
                (429, "Too Many Requests", r#"{"error":"rate_limit"}"#.into()),
                (200, "OK", ok_body),
            ],
            |_idx, req| {
                assert!(req.head.starts_with("POST /audio/transcriptions "));
                let head_lower = req.head.to_ascii_lowercase();
                assert!(head_lower.contains("authorization: bearer gsk_mock_key"));
                assert!(head_lower.contains("multipart/form-data"));
                let body_str = String::from_utf8_lossy(&req.body);
                assert!(body_str.contains("whisper-large-v3-turbo"));
                assert!(body_str.contains("verbose_json"));
                assert!(body_str.contains("OggS-fake-audio-payload"));
            },
        )
        .await;

        let cfg = AiConfig {
            groq_api_key: Some("gsk_mock_key".into()),
            groq_base_url: Some(base_url),
            retry_base_delay_ms: Some(2),
            ..Default::default()
        };

        let result = transcribe_audio_tiered(
            Some(sample_native_without_words()),
            &ogg_path,
            true,
            &cfg,
        )
        .await
        .expect("tier 2 retry then succeed");
        server.await.unwrap();

        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(result.has_word_timestamps);
        assert_eq!(result.cues.len(), 1);
        assert_eq!(result.cues[0].words.len(), 2);
        assert_eq!(result.cues[0].words[1].word, "headshot");
    }

    #[tokio::test]
    async fn tier2_rate_limited_falls_back_gracefully_to_existing_native_when_tier3_unavailable() {
        let tmp_dir = TempDirGuard::create("clipper_ai_fb_native").unwrap();
        let ogg_path = tmp_dir.path().join("sample.ogg");
        std::fs::write(&ogg_path, b"OggS-fake").unwrap();

        let (base_url, hits, server) = spawn_scripted_server(
            vec![
                (429, "Too Many Requests", "rl".into()),
                (429, "Too Many Requests", "rl".into()),
                (429, "Too Many Requests", "rl".into()),
                (429, "Too Many Requests", "rl".into()),
            ],
            |_, _| {},
        )
        .await;

        let cfg = AiConfig {
            groq_api_key: Some("gsk_mock_key".into()),
            groq_base_url: Some(base_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let native = sample_native_without_words();
        let res = transcribe_audio_tiered(Some(native.clone()), &ogg_path, true, &cfg)
            .await
            .expect("should gracefully fall back to existing native captions");
        server.await.unwrap();

        assert_eq!(hits.load(Ordering::SeqCst), 4);
        assert_eq!(res, native);
    }

    #[tokio::test]
    async fn tier2_splits_oversized_ogg_and_applies_ffprobe_cumulative_offsets() {
        let tmp_dir = TempDirGuard::create("clipper_ai_chunk_split").unwrap();
        let ogg_path = tmp_dir.path().join("long.ogg");

        // Synthesize a 4-second 32k opus OGG (~16 KB) via real FFmpeg
        let gen_args = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "sine=frequency=440:duration=4.0".into(),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            "16000".into(),
            "-c:a".into(),
            "libopus".into(),
            "-b:a".into(),
            "32k".into(),
            ogg_path.to_string_lossy().into_owned(),
        ];
        run_command_checked(Path::new("ffmpeg"), &gen_args)
            .await
            .expect("generate synthetic ogg");

        let size = std::fs::metadata(&ogg_path).unwrap().len();
        assert!(size > 4_000, "expected >4KB ogg, got {size}");

        let chunk_resp = |word: &str| {
            format!(
                r#"{{"language":"en","segments":[{{"start":0.1,"end":0.9,"text":"{word}"}}],"words":[{{"word":"{word}","start":0.1,"end":0.9}}]}}"#
            )
        };
        let (base_url, hits, _server) = spawn_scripted_server(
            vec![
                (200, "OK", chunk_resp("Part0")),
                (200, "OK", chunk_resp("Part1")),
                (200, "OK", chunk_resp("Part2")),
                (200, "OK", chunk_resp("Part3")),
                (200, "OK", chunk_resp("Part4")),
                (200, "OK", chunk_resp("Part5")),
            ],
            |_, req| {
                assert!(req.head.starts_with("POST /audio/transcriptions "));
            },
        )
        .await;

        let cfg = AiConfig {
            groq_api_key: Some("gsk_mock".into()),
            groq_base_url: Some(base_url),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        // Force splitting by setting chunk threshold below file size
        let threshold = (size / 2).max(2_500);
        let merged = transcribe_audio_with_chunk_limit(None, &ogg_path, true, &cfg, threshold)
            .await
            .expect("multi-chunk upload and merge");

        let num_chunks = hits.load(Ordering::SeqCst);
        assert!(num_chunks >= 2, "expected multiple chunks, got {num_chunks}");
        assert_eq!(merged.cues.len(), num_chunks);
        assert!(merged.has_word_timestamps);
        // Second chunk offset must be > 0.5s (cumulative ffprobe duration of first chunk)
        assert!(
            merged.cues[1].start_sec > 0.5,
            "expected shifted offset on chunk 1, got {}",
            merged.cues[1].start_sec
        );
    }

    #[tokio::test]
    async fn tier3_falls_back_to_whisper_cli_when_tier2_fails() {
        let tmp_dir = TempDirGuard::create("clipper_ai_t3_whisper").unwrap();
        let ogg_path = tmp_dir.path().join("clip.ogg");
        let model_path = tmp_dir.path().join("ggml-tiny.bin");
        std::fs::write(&model_path, b"fake-model").unwrap();

        let gen_args = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "sine=frequency=440:duration=0.6".into(),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            "16000".into(),
            "-c:a".into(),
            "libopus".into(),
            ogg_path.to_string_lossy().into_owned(),
        ];
        run_command_checked(Path::new("ffmpeg"), &gen_args)
            .await
            .expect("generate ogg for tier 3");

        #[cfg(windows)]
        let cli_path = {
            let p = tmp_dir.path().join("mock_whisper.cmd");
            std::fs::write(
                &p,
                "@echo off\r\nsetlocal\r\n:loop\r\nif \"%~1\"==\"\" goto done\r\nif \"%~1\"==\"-f\" set WAV=%~2\r\nshift\r\ngoto loop\r\n:done\r\necho {\"result\":{\"language\":\"id\"},\"transcription\":[{\"offsets\":{\"from\":0,\"to\":600},\"text\":\" Mantap jiwa\",\"tokens\":[{\"text\":\" Mantap\",\"offsets\":{\"from\":0,\"to\":300}},{\"text\":\" jiwa\",\"offsets\":{\"from\":300,\"to\":600}}]}]} > \"%WAV%.json\"\r\n",
            )
            .unwrap();
            p
        };

        #[cfg(not(windows))]
        let cli_path = {
            use std::os::unix::fs::PermissionsExt;
            let p = tmp_dir.path().join("mock_whisper.sh");
            std::fs::write(
                &p,
                "#!/bin/sh\nWAV=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-f\" ]; then WAV=\"$2\"; shift 2; else shift; fi\ndone\nprintf '{\"result\":{\"language\":\"id\"},\"transcription\":[{\"offsets\":{\"from\":0,\"to\":600},\"text\":\" Mantap jiwa\",\"tokens\":[{\"text\":\" Mantap\",\"offsets\":{\"from\":0,\"to\":300}},{\"text\":\" jiwa\",\"offsets\":{\"from\":300,\"to\":600}}]}]}' > \"$WAV.json\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let (base_url, _hits, server) = spawn_scripted_server(
            vec![(500, "Internal Server Error", "down".into())],
            |_, _| {},
        )
        .await;

        let cfg = AiConfig {
            groq_api_key: Some("gsk_mock".into()),
            groq_base_url: Some(base_url),
            whisper_cli_path: Some(cli_path),
            whisper_model_path: Some(model_path),
            retry_base_delay_ms: Some(1),
            ..Default::default()
        };

        let res = transcribe_audio_tiered(None, &ogg_path, true, &cfg)
            .await
            .expect("tier 3 whisper-cli fallback");
        server.await.unwrap();

        assert_eq!(res.language, "id");
        assert!(res.has_word_timestamps);
        assert_eq!(res.cues.len(), 1);
        assert_eq!(res.cues[0].text, "Mantap jiwa");
        assert_eq!(res.cues[0].words.len(), 2);
        assert_eq!(res.cues[0].words[0].word, "Mantap");
    }

    #[tokio::test]
    async fn transcribe_returns_missing_credentials_without_native_or_providers() {
        let missing = std::env::temp_dir().join("clipper_ai_none.ogg");
        let err = transcribe_audio_tiered(None, &missing, true, &AiConfig::default())
            .await
            .expect_err("expected MissingCredentials");
        assert!(matches!(err, AiError::MissingCredentials));
    }
}
