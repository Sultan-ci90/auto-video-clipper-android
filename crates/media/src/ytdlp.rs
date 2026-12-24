use std::path::{Path, PathBuf};

use clipper_core::ass::normalize_non_overlapping_cues;
use clipper_core::runtime::{ffmpeg_command_std, ffprobe_command_std, is_android_runtime};
use clipper_core::types::{SubtitleCue, TranscriptResult, WordTiming};
use serde::{Deserialize, Serialize};

use crate::ytdlp_exec::{exec_ytdlp, CmdOutput};
use crate::{MediaError, Result};

const LONG_VIDEO_THRESHOLD_SEC: f64 = 900.0;
const DEFAULT_MISSING_DURATION_SEC: f64 = 2.0;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CookieAuth {
    #[default]
    None,
    CookiesFile(PathBuf),
    FirefoxBrowser,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoMetadata {
    pub platform: String,
    pub video_id: String,
    pub channel_id: Option<String>,
    pub channel_name: String,
    pub title: String,
    pub duration_sec: f64,
    pub original_lang: Option<String>,
    pub has_live_chat: bool,
    pub available_manual_subs: Vec<String>,
    pub available_auto_subs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryAssets {
    pub full_video_path: Option<PathBuf>,
    pub audio_ogg_path: PathBuf,
    pub caption_path: Option<PathBuf>,
    pub caption_format: Option<String>,
    pub live_chat_path: Option<PathBuf>,
}

fn extract_url_host(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_scheme = match trimmed.find("://") {
        Some(idx) => &trimmed[idx + 3..],
        None => trimmed,
    };
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let host_port = match authority.rfind('@') {
        Some(at_idx) => &authority[at_idx + 1..],
        None => authority,
    };
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => &host_port[..end + 2],
            None => host_port,
        }
    } else {
        match host_port.find(':') {
            Some(colon_idx) => &host_port[..colon_idx],
            None => host_port,
        }
    };
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn needs_browser_impersonation(url: &str) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "kick.com"
        || host.ends_with(".kick.com")
        || host == "tiktok.com"
        || host.ends_with(".tiktok.com")
}

fn is_youtube_url(url: &str) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtu.be"
        || host.ends_with(".youtu.be")
}

/// Validates that `raw` is a safe `http://` or `https://` URL without control characters or leading `-`.
pub fn validate_source_url(raw: &str) -> Result<&str> {
    if raw.chars().any(|c| c.is_control()) {
        return Err(MediaError::InvalidInput(
            "url must not contain control characters".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MediaError::InvalidInput("url must not be empty".into()));
    }
    if trimmed.starts_with('-') {
        return Err(MediaError::InvalidInput(
            "url must not start with `-`".into(),
        ));
    }
    let has_http_scheme = trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !has_http_scheme {
        return Err(MediaError::InvalidInput(
            "url must start with http:// or https://".into(),
        ));
    }
    if extract_url_host(trimmed).is_none() {
        return Err(MediaError::InvalidInput(
            "url must include a valid host".into(),
        ));
    }
    Ok(trimmed)
}

/// Builds common `yt-dlp` CLI arguments including Kick/TikTok `--impersonate chrome` and cookie auth.
pub fn build_ytdlp_base_args(url: &str, auth: &CookieAuth) -> Vec<String> {
    let mut args = vec!["--no-playlist".to_string(), "--no-warnings".to_string()];

    if needs_browser_impersonation(url) {
        args.push("--impersonate".to_string());
        args.push("chrome".to_string());
    }

    if is_youtube_url(url) {
        if !is_android_runtime() {
            // Enable Node.js JS runtime for yt-dlp EJS challenges on desktop.
            args.push("--js-runtimes".to_string());
            args.push("node".to_string());
        }
        // Exclude `visionos` whose DASH URLs return HTTP 403 Forbidden when FFmpeg opens them for section slicing.
        args.push("--extractor-args".to_string());
        args.push("youtube:player_client=default,-visionos".to_string());
    }

    match auth {
        CookieAuth::None => {}
        CookieAuth::CookiesFile(path) => {
            args.push("--cookies".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        CookieAuth::FirefoxBrowser => {
            args.push("--cookies-from-browser".to_string());
            args.push("firefox".to_string());
        }
    }

    args
}

/// Validates `url` as `http(s)` and builds a complete `yt-dlp` argument vector with `"--"` immediately preceding `url`.
pub fn build_ytdlp_command_args(
    url: &str,
    auth: &CookieAuth,
    extra_args: &[&str],
) -> Result<Vec<String>> {
    if is_android_runtime() && matches!(auth, CookieAuth::FirefoxBrowser) {
        return Err(MediaError::InvalidInput(
            "Firefox browser cookies are not supported on Android; import a cookies.txt file instead.".into(),
        ));
    }
    let clean_url = validate_source_url(url)?;
    let mut args = build_ytdlp_base_args(clean_url, auth);
    args.extend(extra_args.iter().map(|s| (*s).to_string()));
    args.push("--".to_string());
    args.push(clean_url.to_string());
    Ok(args)
}

fn non_empty_str<'a>(val: Option<&'a serde_json::Value>) -> Option<&'a str> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn first_non_empty_field(obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| non_empty_str(obj.get(*k)).map(ToString::to_string))
}

fn normalize_platform(obj: &serde_json::Map<String, serde_json::Value>) -> String {
    for key in ["extractor_key", "extractor", "webpage_url_domain", "webpage_url"] {
        if let Some(raw) = non_empty_str(obj.get(key)) {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("youtube") {
                return "youtube".to_string();
            }
            if lower.contains("twitch") {
                return "twitch".to_string();
            }
            if lower.contains("kick") {
                return "kick".to_string();
            }
            if lower.contains("tiktok") {
                return "tiktok".to_string();
            }
            if lower.contains("instagram") {
                return "instagram".to_string();
            }
            if lower.contains("twitter") || lower == "x" || lower.contains("x.com") {
                return "x".to_string();
            }
        }
    }
    first_non_empty_field(obj, &["extractor", "extractor_key"])
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "unknown".to_string())
}

fn sorted_object_keys(val: Option<&serde_json::Value>) -> Vec<String> {
    let Some(map) = val.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort();
    keys
}

/// Parses raw JSON output from `yt-dlp --dump-single-json` into `VideoMetadata`.
pub fn parse_ytdlp_metadata_json(raw: &str) -> Result<VideoMetadata> {
    let val: serde_json::Value = serde_json::from_str(raw)?;
    let obj = val
        .as_object()
        .ok_or_else(|| MediaError::Parse("yt-dlp metadata root must be a JSON object".into()))?;

    let platform = normalize_platform(obj);
    let video_id = first_non_empty_field(obj, &["id", "display_id"]).unwrap_or_default();
    let channel_id = first_non_empty_field(obj, &["channel_id", "uploader_id"]);
    let channel_name = first_non_empty_field(
        obj,
        &["channel", "uploader", "creator", "uploader_id", "channel_id"],
    )
    .unwrap_or_else(|| "Unknown".to_string());
    let title = first_non_empty_field(obj, &["title", "fulltitle"])
        .unwrap_or_else(|| "Untitled".to_string());
    let duration_sec = obj
        .get("duration")
        .and_then(|v| v.as_f64())
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);
    let original_lang = first_non_empty_field(obj, &["language"]);

    let available_manual_subs = sorted_object_keys(obj.get("subtitles"));
    let available_auto_subs = sorted_object_keys(obj.get("automatic_captions"));

    let has_live_chat = available_manual_subs
        .iter()
        .any(|s| s.eq_ignore_ascii_case("live_chat"))
        || available_auto_subs
            .iter()
            .any(|s| s.eq_ignore_ascii_case("live_chat"))
        || (platform == "twitch" && !video_id.is_empty());

    Ok(VideoMetadata {
        platform,
        video_id,
        channel_id,
        channel_name,
        title,
        duration_sec,
        original_lang,
        has_live_chat,
        available_manual_subs,
        available_auto_subs,
    })
}

fn run_command_output(program: &str, args: &[String]) -> Result<CmdOutput> {
    if program == "yt-dlp" {
        return exec_ytdlp(args, None);
    }
    let mut cmd = match program {
        "ffmpeg" => ffmpeg_command_std(),
        "ffprobe" => ffprobe_command_std(),
        other => std::process::Command::new(other),
    };
    let output = cmd.args(args).output().map_err(|e| {
        MediaError::CommandFailed {
            program: program.to_string(),
            message: format!("failed to spawn `{program}`: {e}"),
        }
    })?;
    Ok(CmdOutput {
        success: output.status.success(),
        exit_code: output.status.code(),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

fn run_command_checked(program: &str, args: &[String]) -> Result<CmdOutput> {
    let output = run_command_output(program, args)?;
    if !output.success {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(MediaError::CommandFailed {
            program: program.to_string(),
            message: msg,
        });
    }
    Ok(output)
}

/// Probes video metadata via `yt-dlp --dump-single-json --no-playlist --no-warnings`.
pub fn probe_metadata(url: &str, auth: &CookieAuth) -> Result<VideoMetadata> {
    let args = build_ytdlp_command_args(url, auth, &["--dump-single-json"])?;

    let output = run_command_checked("yt-dlp", &args)?;
    let raw = String::from_utf8_lossy(&output.stdout);
    parse_ytdlp_metadata_json(&raw)
}

fn is_valid_caption_lang(lang: &str) -> bool {
    let t = lang.trim();
    !t.is_empty() && !t.eq_ignore_ascii_case("live_chat") && !t.eq_ignore_ascii_case("all")
}

fn base_lang_code(lang: &str) -> String {
    lang.trim()
        .to_ascii_lowercase()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_string()
}

fn find_matching_track(tracks: &[String], orig: &str) -> Option<String> {
    let orig_trimmed = orig.trim();
    if let Some(exact) = tracks
        .iter()
        .find(|t| is_valid_caption_lang(t) && t.trim().eq_ignore_ascii_case(orig_trimmed))
    {
        return Some(exact.clone());
    }

    let orig_lower = orig_trimmed.to_ascii_lowercase();
    let full_orig_suffix = format!("{orig_lower}-orig");
    if let Some(orig_track) = tracks
        .iter()
        .find(|t| is_valid_caption_lang(t) && t.trim().eq_ignore_ascii_case(&full_orig_suffix))
    {
        return Some(orig_track.clone());
    }

    let orig_base = base_lang_code(orig_trimmed);
    if orig_base.is_empty() {
        return None;
    }

    let orig_suffix = format!("{orig_base}-orig");
    if let Some(orig_track) = tracks
        .iter()
        .find(|t| is_valid_caption_lang(t) && t.trim().eq_ignore_ascii_case(&orig_suffix))
    {
        return Some(orig_track.clone());
    }

    tracks
        .iter()
        .find(|t| is_valid_caption_lang(t) && base_lang_code(t) == orig_base)
        .cloned()
}

/// Selects at most ONE original-language caption track `(lang_code, is_auto)` to prevent HTTP 429 bans.
pub fn select_primary_caption_lang(meta: &VideoMetadata) -> Option<(String, bool)> {
    if let Some(orig) = meta
        .original_lang
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(lang) = find_matching_track(&meta.available_manual_subs, orig) {
            return Some((lang, false));
        }
        if let Some(lang) = find_matching_track(&meta.available_auto_subs, orig) {
            return Some((lang, true));
        }
    }

    meta.available_manual_subs
        .iter()
        .find(|t| is_valid_caption_lang(t))
        .map(|t| (t.clone(), false))
}

fn collapse_whitespace(raw: &str) -> String {
    raw.replace('\u{00a0}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_non_speech_bracket_tag(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Profanity censor tokens like "[ __ ]" contain underscores -> handled separately as "***"
    if trimmed.chars().all(|c| c == '_' || c.is_whitespace()) {
        return false;
    }
    // Strip sound/stage annotations like [tertawa], [musik], [berteriak], [tepuk tangan], [Applause], [Music]
    trimmed
        .chars()
        .all(|c| c.is_alphabetic() || c.is_whitespace() || matches!(c, '-' | '/' | '♪' | '♫'))
}

/// Cleans platform auto-caption segment text: normalizes NBSP, collapses YouTube `[ __ ]` profanity
/// placeholders into a single `***` token, and removes non-speech annotations like `[tertawa]` / `[musik]`.
pub fn clean_caption_segment_text(raw: &str) -> String {
    let normalized = raw.replace('\u{00a0}', " ");
    let mut out = String::with_capacity(normalized.len());
    let mut rest = normalized.as_str();

    while let Some(open_idx) = rest.find('[') {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 1..];
        let Some(close_idx) = after_open.find(']') else {
            out.push('[');
            out.push_str(after_open);
            rest = "";
            break;
        };
        let inner = &after_open[..close_idx];
        let inner_trimmed = inner.trim();
        if !inner_trimmed.is_empty()
            && inner_trimmed.chars().all(|c| c == '_' || c.is_whitespace())
        {
            out.push_str(" *** ");
        } else if is_non_speech_bracket_tag(inner_trimmed) {
            out.push(' ');
        } else {
            out.push('[');
            out.push_str(inner);
            out.push(']');
        }
        rest = &after_open[close_idx + 1..];
    }
    out.push_str(rest);

    let stripped_notes: String = out
        .chars()
        .filter(|&c| !matches!(c, '♪' | '♫'))
        .collect();
    collapse_whitespace(&stripped_notes)
}

pub fn natural_asr_word_hold_sec(tokens: &[&str]) -> f64 {
    if tokens.len() == 1 {
        let chars = tokens[0].chars().count() as f64;
        (0.35 + 0.06 * chars).clamp(0.45, 0.85)
    } else {
        (0.48 * tokens.len() as f64).clamp(0.60, 2.50)
    }
}

#[derive(Deserialize)]
struct Json3Root {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    events: Vec<Json3Event>,
}

#[derive(Deserialize)]
struct Json3Event {
    #[serde(rename = "tStartMs")]
    t_start_ms: Option<f64>,
    #[serde(rename = "dDurationMs")]
    d_duration_ms: Option<f64>,
    #[serde(default)]
    segs: Vec<Json3Seg>,
}

#[derive(Deserialize)]
struct Json3Seg {
    #[serde(default)]
    utf8: String,
    #[serde(rename = "tOffsetMs")]
    t_offset_ms: Option<f64>,
}

fn push_timed_words(
    tokens: &[&str],
    span_start: f64,
    span_end: f64,
    out: &mut Vec<WordTiming>,
) {
    if tokens.is_empty() {
        return;
    }
    let dur = (span_end - span_start).max(0.0);
    let total_chars: usize = tokens.iter().map(|t| t.chars().count().max(1)).sum();
    let mut cursor = span_start;
    for (idx, token) in tokens.iter().enumerate() {
        let end = if idx + 1 == tokens.len() {
            span_end.max(cursor)
        } else {
            let frac = token.chars().count().max(1) as f64 / total_chars.max(1) as f64;
            cursor + dur * frac
        };
        out.push(WordTiming {
            word: (*token).to_string(),
            start_sec: cursor,
            end_sec: end,
        });
        cursor = end;
    }
}

/// Parses YouTube `json3` subtitles, marking `has_word_timestamps = true` ONLY when `segs[].tOffsetMs` exists,
/// stripping non-speech tags (`[tertawa]`, `[musik]`, etc.), normalizing `[ __ ]` -> `***`, and clamping
/// rolling 2-line `dDurationMs` durations so cues and words never overlap.
pub fn parse_youtube_json3(json_str: &str) -> Result<TranscriptResult> {
    let root: Json3Root = serde_json::from_str(json_str)?;
    let has_word_timestamps = root
        .events
        .iter()
        .any(|ev| ev.segs.iter().any(|s| s.t_offset_ms.is_some()));

    struct PreparedJson3Event {
        start_sec: f64,
        raw_end_sec: f64,
        clean_text: String,
        cue_has_offsets: bool,
        word_groups: Vec<(Vec<String>, f64)>,
    }

    let mut prepared: Vec<PreparedJson3Event> = Vec::new();

    for ev in &root.events {
        let Some(t_start_ms) = ev.t_start_ms.filter(|t| t.is_finite() && *t >= 0.0) else {
            continue;
        };
        if ev.segs.is_empty() {
            continue;
        }

        let start_sec = t_start_ms / 1000.0;
        let mut word_groups: Vec<(Vec<String>, f64)> = Vec::new();
        let mut cleaned_parts: Vec<String> = Vec::new();
        let mut max_offset_sec = 0.0_f64;

        for seg in &ev.segs {
            let cleaned_seg = clean_caption_segment_text(&seg.utf8);
            if cleaned_seg.is_empty() {
                continue;
            }
            cleaned_parts.push(cleaned_seg.clone());
            if has_word_timestamps {
                let words: Vec<String> = cleaned_seg
                    .split_whitespace()
                    .map(ToString::to_string)
                    .collect();
                if words.is_empty() {
                    continue;
                }
                let offset_sec = seg
                    .t_offset_ms
                    .filter(|o| o.is_finite() && *o >= 0.0)
                    .unwrap_or(0.0)
                    / 1000.0;
                max_offset_sec = max_offset_sec.max(offset_sec);
                word_groups.push((words, start_sec + offset_sec));
            }
        }

        let clean_text = collapse_whitespace(&cleaned_parts.join(" "));
        if clean_text.is_empty() {
            continue;
        }

        let raw_end_sec = match ev.d_duration_ms {
            Some(d) if d.is_finite() && d >= 0.0 => (start_sec + d / 1000.0).max(start_sec),
            _ => start_sec + max_offset_sec.max(DEFAULT_MISSING_DURATION_SEC),
        };
        let cue_has_offsets = ev.segs.iter().any(|s| s.t_offset_ms.is_some());

        prepared.push(PreparedJson3Event {
            start_sec,
            raw_end_sec,
            clean_text,
            cue_has_offsets,
            word_groups,
        });
    }

    prepared.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));

    let mut cues = Vec::with_capacity(prepared.len());
    for idx in 0..prepared.len() {
        let ev = &prepared[idx];
        let next_ev_start = prepared.get(idx + 1).map(|next| next.start_sec);

        let mut end_sec = match next_ev_start {
            Some(ns) => ev.raw_end_sec.min(ns.max(ev.start_sec)),
            None => ev.raw_end_sec,
        };

        let mut words = Vec::new();
        if has_word_timestamps {
            let total_word_count: usize = ev.word_groups.iter().map(|g| g.0.len()).sum();
            if ev.cue_has_offsets || total_word_count == 1 {
                for i in 0..ev.word_groups.len() {
                    let (ref toks, seg_start) = ev.word_groups[i];
                    let clamped_start = seg_start.max(ev.start_sec);
                    let raw_boundary = if i + 1 < ev.word_groups.len() {
                        ev.word_groups[i + 1].1.max(clamped_start)
                    } else {
                        end_sec.max(clamped_start)
                    };
                    let tok_refs: Vec<&str> = toks.iter().map(String::as_str).collect();
                    let capped_end = raw_boundary
                        .min(clamped_start + natural_asr_word_hold_sec(&tok_refs))
                        .max(clamped_start);
                    push_timed_words(&tok_refs, clamped_start, capped_end, &mut words);
                }
                if let Some(last) = words.last() {
                    end_sec = last.end_sec.max(ev.start_sec);
                }
            }
        }

        let cue_start = words
            .first()
            .map(|w| w.start_sec)
            .unwrap_or(ev.start_sec);

        cues.push(SubtitleCue {
            start_sec: cue_start,
            end_sec: end_sec.max(cue_start),
            text: ev.clean_text.clone(),
            words,
        });
    }

    let cues = normalize_non_overlapping_cues(cues);

    Ok(TranscriptResult {
        language: root.language.unwrap_or_default().trim().to_string(),
        has_word_timestamps,
        cues,
    })
}

fn parse_vtt_timestamp(raw: &str) -> Option<f64> {
    let cleaned = raw.trim().replace(',', ".");
    let parts: Vec<&str> = cleaned.split(':').collect();
    let secs = match parts.as_slice() {
        [hh, mm, ss] => {
            let h: f64 = hh.parse().ok()?;
            let m: f64 = mm.parse().ok()?;
            let s: f64 = ss.parse().ok()?;
            if h < 0.0 || m < 0.0 || s < 0.0 {
                return None;
            }
            h * 3600.0 + m * 60.0 + s
        }
        [mm, ss] => {
            let m: f64 = mm.parse().ok()?;
            let s: f64 = ss.parse().ok()?;
            if m < 0.0 || s < 0.0 {
                return None;
            }
            m * 60.0 + s
        }
        _ => return None,
    };
    if secs.is_finite() {
        Some(secs)
    } else {
        None
    }
}

fn decode_basic_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

struct ParsedVttLine {
    text: String,
    spans: Vec<(String, f64)>,
    saw_inline_ts: bool,
    explicit_end: Option<f64>,
}

fn parse_vtt_payload_line(line: &str, default_ts: f64, cue_start: f64) -> ParsedVttLine {
    let mut cur_ts = default_ts.max(cue_start);
    let mut saw_inline_ts = false;
    let mut explicit_end = None;
    let mut spans: Vec<(String, f64)> = Vec::new();
    let mut buf = String::new();
    let mut plain = String::new();

    let mut rest = line;
    while let Some(open_idx) = rest.find('<') {
        let before = &rest[..open_idx];
        if !before.is_empty() {
            let decoded = decode_basic_entities(before);
            buf.push_str(&decoded);
            plain.push_str(&decoded);
        }
        let after_open = &rest[open_idx + 1..];
        let Some(close_idx) = after_open.find('>') else {
            // Unclosed `<`: treat remaining literally
            let decoded = decode_basic_entities(after_open);
            buf.push('<');
            buf.push_str(&decoded);
            plain.push('<');
            plain.push_str(&decoded);
            rest = "";
            break;
        };
        let tag_inner = &after_open[..close_idx];
        if let Some(ts) = parse_vtt_timestamp(tag_inner) {
            saw_inline_ts = true;
            let clamped = ts.max(cue_start);
            if !buf.trim().is_empty() {
                spans.push((std::mem::take(&mut buf), cur_ts));
            } else {
                buf.clear();
            }
            cur_ts = clamped;
            explicit_end = Some(clamped);
        }
        rest = &after_open[close_idx + 1..];
    }

    if !rest.is_empty() {
        let decoded = decode_basic_entities(rest);
        buf.push_str(&decoded);
        plain.push_str(&decoded);
    }
    if !buf.trim().is_empty() {
        spans.push((buf, cur_ts));
        explicit_end = None;
    }

    ParsedVttLine {
        text: collapse_whitespace(&plain),
        spans,
        saw_inline_ts,
        explicit_end,
    }
}

/// Parses WebVTT subtitles (`HH:MM:SS.mmm` or `MM:SS.mmm`), stripping HTML tags, extracting inline
/// `<HH:MM:SS.mmm>` word timings when present, and deduplicating rolling YouTube VTT cue overlaps.
pub fn parse_vtt(vtt_str: &str) -> Result<TranscriptResult> {
    let normalized = vtt_str
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut lines = normalized.lines().peekable();
    while let Some(line) = lines.peek() {
        if line.trim().is_empty() {
            lines.next();
        } else {
            break;
        }
    }

    let Some(first_line) = lines.next() else {
        return Err(MediaError::Parse("empty WebVTT input".into()));
    };
    if !first_line.trim_start().starts_with("WEBVTT") {
        return Err(MediaError::Parse("missing WEBVTT header".into()));
    }

    let mut language = String::new();
    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed
            .strip_prefix("Language:")
            .or_else(|| trimmed.strip_prefix("language:"))
        {
            language = rest.trim().to_string();
        }
    }

    // Group remaining lines into blank-line-separated blocks
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current_block: Vec<&str> = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            if !current_block.is_empty() {
                blocks.push(std::mem::take(&mut current_block));
            }
        } else {
            current_block.push(line);
        }
    }
    if !current_block.is_empty() {
        blocks.push(current_block);
    }

    struct RawCue {
        start_sec: f64,
        end_sec: f64,
        text: String,
        cue_had_inline_ts: bool,
        spans: Vec<(String, f64)>,
        explicit_end: Option<f64>,
    }

    let mut raw_cues: Vec<RawCue> = Vec::new();
    let mut prev_raw_lines: Vec<String> = Vec::new();
    let mut prev_kept_text: Option<String> = None;
    let mut any_word_timestamps = false;

    for block in blocks {
        let first = block[0].trim_start();
        if first.starts_with("NOTE") || first.starts_with("STYLE") || first.starts_with("REGION") {
            continue;
        }

        let Some(ts_line_idx) = block.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let ts_line = block[ts_line_idx];
        let Some((left, right_all)) = ts_line.split_once("-->") else {
            continue;
        };
        let Some(cue_start) = parse_vtt_timestamp(left) else {
            continue;
        };
        let Some(right_tok) = right_all.split_whitespace().next() else {
            continue;
        };
        let Some(cue_end) = parse_vtt_timestamp(right_tok) else {
            continue;
        };
        let cue_end = cue_end.max(cue_start);

        let payload_lines = &block[ts_line_idx + 1..];
        let mut parsed_lines: Vec<ParsedVttLine> = payload_lines
            .iter()
            .map(|l| parse_vtt_payload_line(l, cue_start, cue_start))
            .filter(|pl| !pl.text.is_empty())
            .collect();

        if parsed_lines.is_empty() {
            continue;
        }

        let current_raw_texts: Vec<String> = parsed_lines.iter().map(|p| p.text.clone()).collect();
        let max_k = prev_raw_lines.len().min(current_raw_texts.len());
        let mut overlap_k = 0;
        for k in (1..=max_k).rev() {
            if prev_raw_lines[prev_raw_lines.len() - k..] == current_raw_texts[..k] {
                overlap_k = k;
                break;
            }
        }
        prev_raw_lines = current_raw_texts;

        if overlap_k > 0 {
            parsed_lines.drain(..overlap_k);
        }

        let combined_text = parsed_lines
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let combined_text = collapse_whitespace(&combined_text);

        if combined_text.is_empty() || prev_kept_text.as_deref() == Some(combined_text.as_str()) {
            if let Some(last) = raw_cues.last_mut() {
                if cue_start <= last.end_sec + 0.05 {
                    last.end_sec = last.end_sec.max(cue_end);
                }
            }
            continue;
        }

        let cue_had_inline_ts = parsed_lines.iter().any(|p| p.saw_inline_ts);
        any_word_timestamps |= cue_had_inline_ts;

        let explicit_end = parsed_lines.last().and_then(|p| p.explicit_end);
        let spans: Vec<(String, f64)> = if cue_had_inline_ts {
            parsed_lines.into_iter().flat_map(|p| p.spans).collect()
        } else {
            Vec::new()
        };

        prev_kept_text = Some(combined_text.clone());
        raw_cues.push(RawCue {
            start_sec: cue_start,
            end_sec: cue_end,
            text: combined_text,
            cue_had_inline_ts,
            spans,
            explicit_end,
        });
    }

    let mut cues = Vec::with_capacity(raw_cues.len());
    for raw_idx in 0..raw_cues.len() {
        let raw = &raw_cues[raw_idx];
        let next_start = raw_cues.get(raw_idx + 1).map(|n| n.start_sec);
        let cleaned_text = clean_caption_segment_text(&raw.text);
        if cleaned_text.is_empty() {
            continue;
        }
        let clamped_cue_end = match next_start {
            Some(ns) => raw.end_sec.min(ns.max(raw.start_sec)),
            None => raw.end_sec,
        };
        let mut words = Vec::new();
        if any_word_timestamps {
            if raw.cue_had_inline_ts {
                let mut grouped: Vec<(Vec<String>, f64)> = Vec::new();
                for (text, ts) in &raw.spans {
                    let cleaned_span = clean_caption_segment_text(text);
                    let toks: Vec<String> = cleaned_span
                        .split_whitespace()
                        .map(ToString::to_string)
                        .collect();
                    if !toks.is_empty() {
                        let clamped_ts = ts.max(raw.start_sec);
                        if let Some(last) = grouped.last_mut() {
                            if (last.1 - clamped_ts).abs() < 1e-6 {
                                last.0.extend(toks);
                                continue;
                            }
                        }
                        grouped.push((toks, clamped_ts));
                    }
                }
                let final_end = raw
                    .explicit_end
                    .unwrap_or(clamped_cue_end)
                    .min(clamped_cue_end)
                    .max(raw.start_sec);
                for i in 0..grouped.len() {
                    let span_start = grouped[i].1;
                    let raw_boundary = if i + 1 < grouped.len() {
                        grouped[i + 1].1.max(span_start)
                    } else {
                        final_end.max(span_start)
                    };
                    let refs: Vec<&str> = grouped[i].0.iter().map(String::as_str).collect();
                    let span_end = raw_boundary
                        .min(span_start + natural_asr_word_hold_sec(&refs))
                        .max(span_start);
                    push_timed_words(&refs, span_start, span_end, &mut words);
                }
            } else {
                let toks: Vec<&str> = cleaned_text.split_whitespace().collect();
                if toks.len() == 1 {
                    let capped_end = clamped_cue_end
                        .min(raw.start_sec + natural_asr_word_hold_sec(&toks))
                        .max(raw.start_sec);
                    words.push(WordTiming {
                        word: toks[0].to_string(),
                        start_sec: raw.start_sec,
                        end_sec: capped_end,
                    });
                }
            }
        }

        let effective_end = words
            .last()
            .map(|w| w.end_sec.max(raw.start_sec))
            .unwrap_or(clamped_cue_end);

        cues.push(SubtitleCue {
            start_sec: raw.start_sec,
            end_sec: effective_end,
            text: cleaned_text,
            words,
        });
    }

    let cues = normalize_non_overlapping_cues(cues);

    Ok(TranscriptResult {
        language,
        has_word_timestamps: any_word_timestamps,
        cues,
    })
}

fn find_file_with_prefix_and_exts(dir: &Path, prefix: &str, exts: &[&str]) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .filter(|path| {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            name.starts_with(prefix)
        })
        .collect();
    matches.sort();

    for preferred_ext in exts {
        if let Some(found) = matches.iter().find(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(preferred_ext))
        }) {
            return Some(found.clone());
        }
    }
    if exts.is_empty() {
        matches.into_iter().next()
    } else {
        None
    }
}

/// Returns `true` if `media_path` contains at least one audio stream according to `ffprobe`.
pub fn has_audio_stream(media_path: &Path) -> bool {
    ffprobe_command_std()
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "csv=p=0",
        ])
        .arg(media_path)
        .output()
        .is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
}

fn convert_to_opus_16k_ogg(input_path: &Path, output_ogg: &Path) -> Result<()> {
    let args = vec![
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-i".to_string(),
        input_path.to_string_lossy().into_owned(),
        "-vn".to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        "16000".to_string(),
        "-c:a".to_string(),
        "libopus".to_string(),
        "-b:a".to_string(),
        "32k".to_string(),
        output_ogg.to_string_lossy().into_owned(),
    ];
    run_command_checked("ffmpeg", &args)?;
    Ok(())
}

fn write_silent_wav_mono_16k(path: &Path, duration_sec: f64) -> Result<()> {
    use std::io::Write;

    let sample_rate: u32 = 16_000;
    let total_samples = ((duration_sec.max(0.1) * sample_rate as f64).round() as u64).max(1);
    let data_bytes_u64 = total_samples.saturating_mul(2);
    let data_bytes = data_bytes_u64.min(u32::MAX as u64 - 36) as u32;
    let riff_size = data_bytes.saturating_add(36);

    let mut file = std::fs::File::create(path)?;
    file.write_all(b"RIFF")?;
    file.write_all(&riff_size.to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?; // PCM
    file.write_all(&1u16.to_le_bytes())?; // mono
    file.write_all(&sample_rate.to_le_bytes())?;
    file.write_all(&(sample_rate * 2).to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())?;

    let zeros = vec![0u8; 32 * 1024];
    let mut remaining = data_bytes as usize;
    while remaining > 0 {
        let chunk = remaining.min(zeros.len());
        file.write_all(&zeros[..chunk])?;
        remaining -= chunk;
    }
    file.flush()?;
    Ok(())
}

/// Extracts mono 16 kHz Opus `.ogg` audio from `media_path`, or synthesizes a silent `.ogg`
/// of matching duration when `media_path` has no audio stream.
pub fn extract_or_synthesize_audio_ogg(
    media_path: &Path,
    output_ogg: &Path,
    duration_hint_sec: f64,
) -> Result<()> {
    if has_audio_stream(media_path) {
        return convert_to_opus_16k_ogg(media_path, output_ogg);
    }

    let probed_dur = crate::doctor::probe_video_stream_info(media_path)
        .ok()
        .map(|info| info.duration_sec)
        .filter(|d| d.is_finite() && *d > 0.0);
    let dur = probed_dur
        .or_else(|| {
            (duration_hint_sec.is_finite() && duration_hint_sec > 0.0)
                .then_some(duration_hint_sec)
        })
        .unwrap_or(1.0)
        .max(0.1);

    let tmp_wav = output_ogg.with_extension("silent.wav");
    let write_res = write_silent_wav_mono_16k(&tmp_wav, dur);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_wav);
        return Err(err);
    }

    let args = vec![
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-i".to_string(),
        tmp_wav.to_string_lossy().into_owned(),
        "-c:a".to_string(),
        "libopus".to_string(),
        "-b:a".to_string(),
        "32k".to_string(),
        output_ogg.to_string_lossy().into_owned(),
    ];
    let encode_res = run_command_checked("ffmpeg", &args);
    let _ = std::fs::remove_file(&tmp_wav);
    encode_res?;
    Ok(())
}

fn best_effort_download_caption(
    url: &str,
    meta: &VideoMetadata,
    out_dir: &Path,
    auth: &CookieAuth,
) -> (Option<PathBuf>, Option<String>) {
    let Some((lang, is_auto)) = select_primary_caption_lang(meta) else {
        return (None, None);
    };

    let out_tmpl = out_dir.join("sub.%(ext)s");
    let out_tmpl_str = out_tmpl.to_string_lossy().into_owned();
    let sub_flag = if is_auto {
        "--write-auto-subs"
    } else {
        "--write-subs"
    };
    let Ok(args) = build_ytdlp_command_args(
        url,
        auth,
        &[
            "--skip-download",
            "--force-overwrites",
            sub_flag,
            "--sub-langs",
            &lang,
            "--sub-format",
            "json3/vtt",
            "--sleep-subtitles",
            "1",
            "-o",
            &out_tmpl_str,
        ],
    ) else {
        return (None, None);
    };

    let _ = run_command_output("yt-dlp", &args);

    if let Some(path) = find_file_with_prefix_and_exts(out_dir, "sub.", &["json3", "vtt"]) {
        let fmt = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        (Some(path), fmt)
    } else {
        (None, None)
    }
}

fn best_effort_download_youtube_live_chat(
    url: &str,
    meta: &VideoMetadata,
    out_dir: &Path,
    auth: &CookieAuth,
) -> Option<PathBuf> {
    if !(meta.has_live_chat && meta.platform == "youtube") {
        return None;
    }

    let out_tmpl = out_dir.join("chat.%(ext)s");
    let out_tmpl_str = out_tmpl.to_string_lossy().into_owned();
    let Ok(args) = build_ytdlp_command_args(
        url,
        auth,
        &[
            "--skip-download",
            "--force-overwrites",
            "--write-subs",
            "--sub-langs",
            "live_chat",
            "--sleep-subtitles",
            "1",
            "-o",
            &out_tmpl_str,
        ],
    ) else {
        return None;
    };

    let _ = run_command_output("yt-dlp", &args);
    find_file_with_prefix_and_exts(out_dir, "chat.", &["json3", "json"])
}

/// Downloads discovery assets: audio-only (`16kHz` mono `32k` `.ogg`) + single-lang caption + chat
/// when `duration_sec > 900.0`, or full `<=1080p` video + extracted/silent `.ogg` + caption/chat when `<= 900.0`.
pub fn download_discovery_assets(
    url: &str,
    meta: &VideoMetadata,
    out_dir: &Path,
    auth: &CookieAuth,
) -> Result<DiscoveryAssets> {
    let clean_url = validate_source_url(url)?;
    std::fs::create_dir_all(out_dir)?;

    let audio_ogg_path = out_dir.join("audio_16k.ogg");
    let full_video_path = if meta.duration_sec > LONG_VIDEO_THRESHOLD_SEC {
        let raw_tmpl = out_dir.join("discovery_audio_raw.%(ext)s");
        let raw_tmpl_str = raw_tmpl.to_string_lossy().into_owned();
        let args = build_ytdlp_command_args(
            clean_url,
            auth,
            &["--force-overwrites", "-f", "ba/b", "-o", &raw_tmpl_str],
        )?;
        run_command_checked("yt-dlp", &args)?;

        let raw_audio = find_file_with_prefix_and_exts(out_dir, "discovery_audio_raw.", &[])
            .ok_or_else(|| MediaError::CommandFailed {
                program: "yt-dlp".into(),
                message: "audio download produced no output file".into(),
            })?;
        extract_or_synthesize_audio_ogg(&raw_audio, &audio_ogg_path, meta.duration_sec)?;
        let _ = std::fs::remove_file(&raw_audio);
        None
    } else {
        let video_tmpl = out_dir.join("source_video.%(ext)s");
        let video_tmpl_str = video_tmpl.to_string_lossy().into_owned();
        let args = build_ytdlp_command_args(
            clean_url,
            auth,
            &[
                "--force-overwrites",
                "-f",
                "bv*[height<=1080]+ba/b[height<=1080]",
                "--merge-output-format",
                "mp4",
                "-o",
                &video_tmpl_str,
            ],
        )?;
        run_command_checked("yt-dlp", &args)?;

        let video_path = find_file_with_prefix_and_exts(
            out_dir,
            "source_video.",
            &["mp4", "mkv", "webm", "mov"],
        )
        .or_else(|| find_file_with_prefix_and_exts(out_dir, "source_video.", &[]))
        .ok_or_else(|| MediaError::CommandFailed {
            program: "yt-dlp".into(),
            message: "video download produced no output file".into(),
        })?;
        extract_or_synthesize_audio_ogg(&video_path, &audio_ogg_path, meta.duration_sec)?;
        Some(video_path)
    };

    let (caption_path, caption_format) =
        best_effort_download_caption(clean_url, meta, out_dir, auth);
    let live_chat_path = best_effort_download_youtube_live_chat(clean_url, meta, out_dir, auth);

    Ok(DiscoveryAssets {
        full_video_path,
        audio_ogg_path,
        caption_path,
        caption_format,
        live_chat_path,
    })
}

fn non_empty_file_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn ffmpeg_slice_video(
    input_video: &Path,
    pad_start: f64,
    pad_end: f64,
    out_path: &Path,
) -> Result<()> {
    let start_s = format!("{pad_start:.3}");
    let end_s = format!("{pad_end:.3}");
    let in_s = input_video.to_string_lossy().into_owned();
    let out_s = out_path.to_string_lossy().into_owned();

    let copy_args = vec![
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-ss".to_string(),
        start_s.clone(),
        "-to".to_string(),
        end_s.clone(),
        "-i".to_string(),
        in_s.clone(),
        "-c".to_string(),
        "copy".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        out_s.clone(),
    ];
    if run_command_output("ffmpeg", &copy_args).is_ok_and(|o| o.success)
        && non_empty_file_exists(out_path)
    {
        return Ok(());
    }

    let reencode_args = vec![
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-ss".to_string(),
        start_s,
        "-to".to_string(),
        end_s,
        "-i".to_string(),
        in_s,
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "veryfast".to_string(),
        "-crf".to_string(),
        "20".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        "128k".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        out_s,
    ];
    run_command_checked("ffmpeg", &reencode_args)?;
    if !non_empty_file_exists(out_path) {
        return Err(MediaError::CommandFailed {
            program: "ffmpeg".into(),
            message: "slice produced an empty output file".into(),
        });
    }
    Ok(())
}

const SECTION_FORMAT_H264_PREFERRED: &str =
    "bv*[height<=1080][vcodec^=avc1]+ba[acodec^=mp4a]/bv*[height<=1080][vcodec^=avc1]+ba/b[height<=1080][vcodec^=avc1]/bv*[height<=1080]+ba/b[height<=1080]";
const SECTION_FORMAT_FALLBACK: &str = "bv*[height<=1080]+ba/b[height<=1080]";

fn cleanup_partial_slice_artifacts(work_dir: &Path, stem: &str) {
    let Ok(entries) = std::fs::read_dir(work_dir) else {
        return;
    };
    let stem_lower = stem.to_ascii_lowercase();
    let fallback_prefix = format!("{stem_lower}_full_fallback");
    let dot_prefix = format!("{stem_lower}.");

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_fallback = name.starts_with(&fallback_prefix);
        let is_partial = name.starts_with(&dot_prefix)
            && (name.contains(".part") || name.ends_with(".ytdl") || name.contains(".temp."));
        if is_fallback || is_partial {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Slices a candidate video locally via FFmpeg if `full_video` exists, or downloads `[pad_start, pad_end]`
/// via `yt-dlp --download-sections` prioritizing hardware-friendly H.264 (`avc1`) + `+faststart`.
/// Full-VOD fallback is strictly guarded by `allow_full_fallback` so multi-hour VODs never stall downloading GBs.
pub fn download_or_slice_candidate_video_opts(
    url: &str,
    full_video: Option<&Path>,
    pad_start: f64,
    pad_end: f64,
    out_path: &Path,
    auth: &CookieAuth,
    allow_full_fallback: bool,
) -> Result<PathBuf> {
    if !pad_start.is_finite() || !pad_end.is_finite() {
        return Err(MediaError::InvalidInput(
            "pad_start and pad_end must be finite".into(),
        ));
    }
    let start = pad_start.max(0.0);
    if pad_end <= start {
        return Err(MediaError::InvalidInput(format!(
            "pad_end ({pad_end}) must exceed pad_start ({start})"
        )));
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    if let Some(full) = full_video.filter(|p| p.exists()) {
        ffmpeg_slice_video(full, start, pad_end, out_path)?;
        return Ok(out_path.to_path_buf());
    }

    let work_dir = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("candidate");
    cleanup_partial_slice_artifacts(work_dir, stem);

    let clean_url = validate_source_url(url)?;
    let out_path_str = out_path.to_string_lossy().into_owned();
    let section_spec = format!("*{start:.3}-{pad_end:.3}");

    let mut last_err_msg = String::new();
    for format_selector in [SECTION_FORMAT_H264_PREFERRED, SECTION_FORMAT_FALLBACK] {
        cleanup_partial_slice_artifacts(work_dir, stem);
        let section_args = build_ytdlp_command_args(
            clean_url,
            auth,
            &[
                "--force-overwrites",
                "--concurrent-fragments",
                "4",
                "--download-sections",
                &section_spec,
                "-f",
                format_selector,
                "--merge-output-format",
                "mp4",
                "--postprocessor-args",
                "Merger+ffmpeg_o:-movflags +faststart",
                "-o",
                &out_path_str,
            ],
        )?;

        match run_command_output("yt-dlp", &section_args) {
            Ok(out) if out.success && non_empty_file_exists(out_path) => {
                cleanup_partial_slice_artifacts(work_dir, stem);
                return Ok(out_path.to_path_buf());
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                last_err_msg = if !stderr.is_empty() { stderr } else { stdout };
            }
            Err(err) => {
                last_err_msg = err.to_string();
            }
        }
    }

    cleanup_partial_slice_artifacts(work_dir, stem);

    if !allow_full_fallback {
        let detail = if last_err_msg.is_empty() {
            "section download produced no output file".to_string()
        } else {
            last_err_msg
        };
        return Err(MediaError::CommandFailed {
            program: "yt-dlp".into(),
            message: format!("section download failed (full-VOD fallback disabled for long video): {detail}"),
        });
    }

    // Fallback when `--download-sections` fails on short videos (<= 15m): download full video and slice locally
    let fallback_prefix = format!("{stem}_full_fallback.");
    let fallback_tmpl = work_dir.join(format!("{fallback_prefix}%(ext)s"));
    let fallback_tmpl_str = fallback_tmpl.to_string_lossy().into_owned();

    let full_args = build_ytdlp_command_args(
        clean_url,
        auth,
        &[
            "--force-overwrites",
            "-f",
            SECTION_FORMAT_H264_PREFERRED,
            "--merge-output-format",
            "mp4",
            "-o",
            &fallback_tmpl_str,
        ],
    )?;
    run_command_checked("yt-dlp", &full_args)?;

    let downloaded = find_file_with_prefix_and_exts(
        work_dir,
        &fallback_prefix.to_ascii_lowercase(),
        &["mp4", "mkv", "webm", "mov"],
    )
    .or_else(|| find_file_with_prefix_and_exts(work_dir, &fallback_prefix.to_ascii_lowercase(), &[]))
    .ok_or_else(|| MediaError::CommandFailed {
        program: "yt-dlp".into(),
        message: "fallback full download produced no output file".into(),
    })?;

    let slice_res = ffmpeg_slice_video(&downloaded, start, pad_end, out_path);
    let _ = std::fs::remove_file(&downloaded);
    cleanup_partial_slice_artifacts(work_dir, stem);
    slice_res?;
    Ok(out_path.to_path_buf())
}

/// Convenience wrapper preserving backwards compatibility (`allow_full_fallback = true`).
pub fn download_or_slice_candidate_video(
    url: &str,
    full_video: Option<&Path>,
    pad_start: f64,
    pad_end: f64,
    out_path: &Path,
    auth: &CookieAuth,
) -> Result<PathBuf> {
    download_or_slice_candidate_video_opts(url, full_video, pad_start, pad_end, out_path, auth, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn make_100_auto_langs(include_langs: &[&str]) -> Vec<String> {
        let mut langs = Vec::new();
        for &l in include_langs {
            langs.push(l.to_string());
        }
        let mut idx = 0usize;
        while langs.len() < 100 {
            let code = format!("x{idx:02}");
            if !langs.contains(&code) {
                langs.push(code);
            }
            idx += 1;
        }
        langs.sort();
        langs
    }

    #[test]
    fn select_primary_caption_lang_picks_only_single_original_track_among_100_auto_tracks() {
        let meta = VideoMetadata {
            platform: "youtube".into(),
            video_id: "vid123".into(),
            channel_id: Some("ch1".into()),
            channel_name: "Tester".into(),
            title: "Podcast".into(),
            duration_sec: 3600.0,
            original_lang: Some("id".into()),
            has_live_chat: true,
            available_manual_subs: vec!["live_chat".into()],
            available_auto_subs: make_100_auto_langs(&["af", "ar", "en", "es", "fr", "id", "ja"]),
        };

        let selected = select_primary_caption_lang(&meta);
        assert_eq!(selected, Some(("id".into(), true)));
    }

    #[test]
    fn select_primary_caption_lang_prefers_manual_matching_then_auto_then_manual_fallback() {
        // Case 1: manual prefix match ("en-US" matches original_lang "en") beats auto "en"
        let meta_manual = VideoMetadata {
            platform: "youtube".into(),
            video_id: "v1".into(),
            channel_id: None,
            channel_name: "C".into(),
            title: "T".into(),
            duration_sec: 120.0,
            original_lang: Some("en".into()),
            has_live_chat: true,
            available_manual_subs: vec!["live_chat".into(), "es".into(), "en-US".into()],
            available_auto_subs: vec!["en".into(), "id".into()],
        };
        assert_eq!(
            select_primary_caption_lang(&meta_manual),
            Some(("en-US".into(), false))
        );

        // Case 2: auto matching original_lang beats unrelated manual sub
        let meta_auto_orig = VideoMetadata {
            platform: "youtube".into(),
            video_id: "v2".into(),
            channel_id: None,
            channel_name: "C".into(),
            title: "T".into(),
            duration_sec: 120.0,
            original_lang: Some("id".into()),
            has_live_chat: true,
            available_manual_subs: vec!["live_chat".into(), "en".into()],
            available_auto_subs: make_100_auto_langs(&["en", "id"]),
        };
        assert_eq!(
            select_primary_caption_lang(&meta_auto_orig),
            Some(("id".into(), true))
        );

        // Case 3: original_lang None falls back to first non-live_chat manual sub
        let meta_fallback = VideoMetadata {
            platform: "youtube".into(),
            video_id: "v3".into(),
            channel_id: None,
            channel_name: "C".into(),
            title: "T".into(),
            duration_sec: 120.0,
            original_lang: None,
            has_live_chat: true,
            available_manual_subs: vec!["live_chat".into(), "ja".into()],
            available_auto_subs: make_100_auto_langs(&["en", "id"]),
        };
        assert_eq!(
            select_primary_caption_lang(&meta_fallback),
            Some(("ja".into(), false))
        );

        // Case 4: original_lang None and only live_chat in manual -> None (never selects "all" or live_chat)
        let meta_none = VideoMetadata {
            platform: "youtube".into(),
            video_id: "v4".into(),
            channel_id: None,
            channel_name: "C".into(),
            title: "T".into(),
            duration_sec: 120.0,
            original_lang: None,
            has_live_chat: true,
            available_manual_subs: vec!["live_chat".into(), "all".into()],
            available_auto_subs: make_100_auto_langs(&["en", "id"]),
        };
        assert_eq!(select_primary_caption_lang(&meta_none), None);
    }

    #[test]
    fn build_ytdlp_base_args_emits_impersonate_for_kick_tiktok_and_cookie_flags() {
        let kick_args = build_ytdlp_base_args("https://kick.com/xqc/videos/123", &CookieAuth::None);
        assert!(kick_args.windows(2).any(|w| w == ["--impersonate", "chrome"]));

        let tiktok_args = build_ytdlp_base_args(
            "https://www.tiktok.com/@creator/video/98765",
            &CookieAuth::CookiesFile(PathBuf::from("C:/tmp/cookies.txt")),
        );
        assert!(tiktok_args
            .windows(2)
            .any(|w| w == ["--impersonate", "chrome"]));
        assert!(tiktok_args
            .windows(2)
            .any(|w| w == ["--cookies", "C:/tmp/cookies.txt"]));

        let yt_args = build_ytdlp_base_args(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            &CookieAuth::FirefoxBrowser,
        );
        assert!(!yt_args.iter().any(|a| a == "--impersonate"));
        assert!(yt_args.windows(2).any(|w| w == ["--js-runtimes", "node"]));
        assert!(yt_args
            .windows(2)
            .any(|w| w == ["--extractor-args", "youtube:player_client=default,-visionos"]));
        assert!(!kick_args.iter().any(|a| a == "--js-runtimes"));
        assert!(yt_args
            .windows(2)
            .any(|w| w == ["--cookies-from-browser", "firefox"]));

        // Query parameter containing kick.com must not trigger impersonation
        let query_args = build_ytdlp_base_args(
            "https://www.youtube.com/watch?v=1&ref=kick.com",
            &CookieAuth::None,
        );
        assert!(!query_args.iter().any(|a| a == "--impersonate"));
    }

    #[test]
    fn parse_ytdlp_metadata_json_extracts_platform_subs_and_livechat() {
        let raw = r#"{
            "id": "abc123",
            "extractor": "youtube",
            "extractor_key": "Youtube",
            "channel_id": "UC_999",
            "channel": "IndoStreamer",
            "title": "Stream Highlights",
            "duration": 1850.5,
            "language": "id",
            "subtitles": {
                "live_chat": [{"ext": "json"}],
                "en": [{"ext": "json3"}]
            },
            "automatic_captions": {
                "id": [{"ext": "json3"}],
                "en": [{"ext": "json3"}],
                "af": [{"ext": "json3"}]
            }
        }"#;
        let meta = parse_ytdlp_metadata_json(raw).expect("valid metadata json");
        assert_eq!(meta.platform, "youtube");
        assert_eq!(meta.video_id, "abc123");
        assert_eq!(meta.channel_id.as_deref(), Some("UC_999"));
        assert_eq!(meta.channel_name, "IndoStreamer");
        assert_eq!(meta.title, "Stream Highlights");
        assert!((meta.duration_sec - 1850.5).abs() < 1e-6);
        assert_eq!(meta.original_lang.as_deref(), Some("id"));
        assert!(meta.has_live_chat);
        assert!(meta.available_manual_subs.contains(&"en".to_string()));
        assert!(meta.available_auto_subs.contains(&"id".to_string()));
    }

    #[test]
    fn parse_youtube_json3_distinguishes_block_only_vs_word_offset_captions() {
        let block_only = r#"{
            "wireMagic": "pb3",
            "events": [
                { "tStartMs": 0, "dDurationMs": 5000, "id": 1 },
                {
                    "tStartMs": 1000,
                    "dDurationMs": 2500,
                    "segs": [
                        { "utf8": "Hello " },
                        { "utf8": "world!" }
                    ]
                },
                {
                    "tStartMs": 4000,
                    "dDurationMs": 1500,
                    "segs": [{ "utf8": "\n" }]
                }
            ]
        }"#;
        let res_block = parse_youtube_json3(block_only).expect("block json3");
        assert!(!res_block.has_word_timestamps);
        assert_eq!(res_block.cues.len(), 1);
        assert_eq!(res_block.cues[0].text, "Hello world!");
        assert!((res_block.cues[0].start_sec - 1.0).abs() < 1e-6);
        assert!((res_block.cues[0].end_sec - 3.5).abs() < 1e-6);
        assert!(res_block.cues[0].words.is_empty());

        let asr_word_offsets = r#"{
            "wireMagic": "pb3",
            "events": [
                {
                    "tStartMs": 1200,
                    "dDurationMs": 2000,
                    "segs": [
                        { "utf8": "Ini" },
                        { "utf8": " momen", "tOffsetMs": 320 },
                        { "utf8": " gila", "tOffsetMs": 850 }
                    ]
                }
            ]
        }"#;
        let res_asr = parse_youtube_json3(asr_word_offsets).expect("asr json3");
        assert!(res_asr.has_word_timestamps);
        assert_eq!(res_asr.cues.len(), 1);
        assert_eq!(res_asr.cues[0].text, "Ini momen gila");
        assert_eq!(res_asr.cues[0].words.len(), 3);
        assert_eq!(res_asr.cues[0].words[0].word, "Ini");
        assert!((res_asr.cues[0].words[0].start_sec - 1.2).abs() < 1e-6);
        assert!((res_asr.cues[0].words[0].end_sec - 1.52).abs() < 1e-6);
        assert_eq!(res_asr.cues[0].words[1].word, "momen");
        assert!((res_asr.cues[0].words[1].start_sec - 1.52).abs() < 1e-6);
        assert!((res_asr.cues[0].words[1].end_sec - 2.05).abs() < 1e-6);
        assert_eq!(res_asr.cues[0].words[2].word, "gila");
        assert!((res_asr.cues[0].words[2].start_sec - 2.05).abs() < 1e-6);
        assert!(
            res_asr.cues[0].words[2].end_sec > 2.45 && res_asr.cues[0].words[2].end_sec <= 2.95,
            "expected natural capped hold for trailing word 'gila', got {}",
            res_asr.cues[0].words[2].end_sec
        );
    }

    #[test]
    fn parse_vtt_handles_tags_inline_word_timings_and_rolling_dedupe() {
        let plain_vtt = "\u{feff}WEBVTT\nKind: captions\nLanguage: en\n\nNOTE ignore this\n\n00:01.000 --> 00:03.200 align:start\n<b>Hello</b> <i>world</i>\n\n00:00:03.500 --> 00:00:05.000\nSecond line\n";
        let res_plain = parse_vtt(plain_vtt).expect("plain vtt");
        assert_eq!(res_plain.language, "en");
        assert!(!res_plain.has_word_timestamps);
        assert_eq!(res_plain.cues.len(), 2);
        assert_eq!(res_plain.cues[0].text, "Hello world");
        assert!((res_plain.cues[0].start_sec - 1.0).abs() < 1e-6);
        assert!((res_plain.cues[0].end_sec - 3.2).abs() < 1e-6);
        assert!(res_plain.cues[0].words.is_empty());
        assert_eq!(res_plain.cues[1].text, "Second line");

        let rolling_yt_vtt = "WEBVTT\nKind: captions\nLanguage: en\n\n00:00:01.000 --> 00:00:03.500 align:start position:0%\nHello<00:00:01.400><c> world</c><00:00:02.000><c> this</c><00:00:02.500><c> is</c>\n\n00:00:03.500 --> 00:00:03.510 align:start position:0%\nHello world this is\n\n00:00:03.510 --> 00:00:06.000 align:start position:0%\nHello world this is\na<00:00:04.200><c> test</c><00:00:04.800><c> video</c>\n";
        let res_rolling = parse_vtt(rolling_yt_vtt).expect("rolling vtt");
        assert!(res_rolling.has_word_timestamps);
        assert_eq!(res_rolling.cues.len(), 2);
        assert_eq!(res_rolling.cues[0].text, "Hello world this is");
        assert_eq!(res_rolling.cues[0].words.len(), 4);
        assert_eq!(res_rolling.cues[0].words[0].word, "Hello");
        assert!((res_rolling.cues[0].words[0].start_sec - 1.0).abs() < 1e-6);
        assert!((res_rolling.cues[0].words[1].start_sec - 1.4).abs() < 1e-6);
        assert_eq!(res_rolling.cues[1].text, "a test video");
        assert_eq!(res_rolling.cues[1].words.len(), 3);
        assert_eq!(res_rolling.cues[1].words[0].word, "a");
        assert!((res_rolling.cues[1].words[0].start_sec - 3.51).abs() < 1e-6);
        assert_eq!(res_rolling.cues[1].words[1].word, "test");
        assert!((res_rolling.cues[1].words[1].start_sec - 4.2).abs() < 1e-6);
        assert_eq!(res_rolling.cues[1].words[2].word, "video");
        assert!((res_rolling.cues[1].words[2].start_sec - 4.8).abs() < 1e-6);
    }

    #[test]
    fn ytdlp_command_args_place_double_dash_before_url_and_reject_bad_schemes() {
        for bad in [
            "",
            "   ",
            "--exec calc.exe",
            "-v",
            "file:///etc/passwd",
            "ftp://example.com/video.mp4",
            "javascript:alert(1)",
            "https://example.com/watch\n--exec=calc",
            "https://example.com/watch\0",
            "https://",
        ] {
            assert!(
                validate_source_url(bad).is_err(),
                "expected invalid URL to be rejected: `{bad}`"
            );
            assert!(
                build_ytdlp_command_args(bad, &CookieAuth::None, &["--dump-single-json"]).is_err(),
                "expected arg builder to reject invalid URL: `{bad}`"
            );
        }

        let yt_args = build_ytdlp_command_args(
            "  https://www.youtube.com/watch?v=dQw4w9WgXcQ  ",
            &CookieAuth::None,
            &["--dump-single-json"],
        )
        .expect("valid https url");
        let n = yt_args.len();
        assert!(n >= 4);
        assert_eq!(yt_args[n - 2], "--");
        assert_eq!(yt_args[n - 1], "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

        let kick_args = build_ytdlp_command_args(
            "HTTP://kick.com/streamer/video/1",
            &CookieAuth::FirefoxBrowser,
            &["--force-overwrites"],
        )
        .expect("valid uppercase http url");
        assert!(kick_args.windows(2).any(|w| w == ["--impersonate", "chrome"]));
        let k_len = kick_args.len();
        assert_eq!(kick_args[k_len - 2], "--");
        assert_eq!(kick_args[k_len - 1], "HTTP://kick.com/streamer/video/1");
    }

    #[test]
    fn extract_or_synthesize_audio_ogg_handles_silent_mp4_without_audio_stream() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_silent_video_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let silent_mp4 = tmp_dir.join("silent.mp4");
        let ogg_path = tmp_dir.join("audio_16k.ogg");

        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=160x120:r=15:d=2.0",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
            ])
            .arg(&silent_mp4)
            .status()
            .expect("spawn ffmpeg for silent mp4");
        assert!(status.success(), "ffmpeg failed creating silent mp4");
        assert!(
            !has_audio_stream(&silent_mp4),
            "expected synthetic color MP4 to have zero audio streams"
        );

        extract_or_synthesize_audio_ogg(&silent_mp4, &ogg_path, 2.0)
            .expect("silent video must synthesize valid 16kHz opus ogg");
        assert!(ogg_path.is_file());
        assert!(has_audio_stream(&ogg_path));

        let pcm = crate::sync::extract_pcm_mono_16k(&ogg_path)
            .expect("extract_pcm_mono_16k must decode synthesized silent ogg");
        assert!(
            pcm.len() >= 16_000,
            "expected ~2s (32k samples) of PCM from silent ogg, got {}",
            pcm.len()
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn parse_youtube_json3_clamps_rolling_overlaps_strips_noise_and_normalizes_censor() {
        let rolling_real = r#"{
            "wireMagic": "pb3",
            "events": [
                {
                    "tStartMs": 6251040,
                    "dDurationMs": 5079,
                    "segs": [
                        { "utf8": "apa" },
                        { "utf8": " sih?", "tOffsetMs": 240 },
                        { "utf8": " [tertawa]", "tOffsetMs": 351 }
                    ]
                },
                { "tStartMs": 6252510, "dDurationMs": 3609, "aAppend": 1, "segs": [{ "utf8": "\n" }] },
                {
                    "tStartMs": 6252520,
                    "dDurationMs": 5760,
                    "segs": [
                        { "utf8": "Apa" },
                        { "utf8": " sih", "tOffsetMs": 240 },
                        { "utf8": " sih?", "tOffsetMs": 520 },
                        { "utf8": " Oke,", "tOffsetMs": 719 },
                        { "utf8": " jadi", "tOffsetMs": 1760 }
                    ]
                },
                {
                    "tStartMs": 6256119,
                    "dDurationMs": 3560,
                    "segs": [
                        { "utf8": "kita" },
                        { "utf8": " bakal", "tOffsetMs": 201 },
                        { "utf8": " bikin", "tOffsetMs": 441 }
                    ]
                },
                {
                    "tStartMs": 6267599,
                    "dDurationMs": 5120,
                    "segs": [
                        { "utf8": "[\u00a0__\u00a0]" },
                        { "utf8": " lah", "tOffsetMs": 441 },
                        { "utf8": " [berteriak]", "tOffsetMs": 640 }
                    ]
                }
            ]
        }"#;

        let parsed = parse_youtube_json3(rolling_real).expect("parse rolling json3");
        assert!(parsed.has_word_timestamps);
        assert_eq!(parsed.cues.len(), 4);

        // No overlapping cues anywhere
        for pair in parsed.cues.windows(2) {
            assert!(
                pair[0].end_sec <= pair[1].start_sec + 1e-9,
                "cues overlapped: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }

        // Noise tags stripped cleanly
        let full_text: String = parsed
            .cues
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!full_text.contains("[tertawa]"), "noise tag leaked: {full_text}");
        assert!(!full_text.contains("[berteriak]"), "noise tag leaked: {full_text}");

        // Pause between "jadi" (6254.28s) and "kita" (6256.119s) is preserved (not stretched to 6258.28s)
        let jadi_word = parsed.cues[1]
            .words
            .iter()
            .find(|w| w.word == "jadi")
            .expect("expected word 'jadi'");
        assert!(
            jadi_word.end_sec < 6255.3,
            "trailing word 'jadi' held too long into pause: {}",
            jadi_word.end_sec
        );

        // Profanity placeholder [ __ ] collapsed into single "***" token, not 3 tokens
        let last_cue = parsed.cues.last().unwrap();
        assert_eq!(last_cue.text, "*** lah");
        assert_eq!(last_cue.words.len(), 2);
        assert_eq!(last_cue.words[0].word, "***");
        assert_eq!(last_cue.words[1].word, "lah");
    }

    #[test]
    fn download_or_slice_candidate_video_opts_skips_full_fallback_and_cleans_part_files() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "clipper_no_full_fallback_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let target = tmp_dir.join("cand123.mp4");
        let stale_part = tmp_dir.join("cand123.mp4.part");
        let stale_fallback = tmp_dir.join("cand123_full_fallback.f399.mp4.part");
        std::fs::write(&stale_part, b"partial").unwrap();
        std::fs::write(&stale_fallback, b"huge_partial").unwrap();

        let err = download_or_slice_candidate_video_opts(
            "http://127.0.0.1:1/unreachable.mp4",
            None,
            10.0,
            40.0,
            &target,
            &CookieAuth::None,
            false,
        )
        .expect_err("expected section download failure without full-VOD fallback");
        let msg = err.to_string();
        assert!(
            msg.contains("section") || msg.contains("yt-dlp"),
            "unexpected error message: {msg}"
        );
        assert!(!stale_part.exists(), "stale .part file must be cleaned up");
        assert!(
            !stale_fallback.exists(),
            "stale _full_fallback.part file must be cleaned up"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
