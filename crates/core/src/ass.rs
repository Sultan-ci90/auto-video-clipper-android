use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::sanitize_nonneg;
use crate::types::{SubtitleCue, WordTiming};

const PLAY_RES_X: i32 = 1080;
const PLAY_RES_Y: i32 = 1920;
const MAX_ASS_SEC: f64 = 359_999.99;
const DEFAULT_FONT_NAME: &str = "Plus Jakarta Sans ExtraBold";
const DEFAULT_SILENT_OVERLAY_CS: u64 = 6_000; // 60.00s fallback when cues are empty
const HOOK_CENTER_X: i32 = 540;
const HOOK_CENTER_Y: i32 = 210;
const HOOK_WRAP_CHARS: usize = 26;
const KARAOKE_WRAP_CHARS: usize = 26;
const KARAOKE_POS_X: i32 = 540;
const KARAOKE_POS_Y: i32 = 1420;
const BEZIER_KAPPA: f64 = 0.552_284_75;

/// Visual overlay configuration for `.ass` vertical short rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssOverlaySpec {
    pub hook_banner: Option<String>,
    pub watermark: Option<String>,
    pub source_credit: Option<String>,
    pub font_name: String,
}

impl Default for AssOverlaySpec {
    fn default() -> Self {
        Self {
            hook_banner: None,
            watermark: None,
            source_credit: None,
            font_name: DEFAULT_FONT_NAME.to_string(),
        }
    }
}

/// Neutralizes ASS override delimiters (`{`, `}`), backslash escapes (`\`), and raw newlines (`\r`, `\n`).
pub fn escape_ass_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' | '\u{2028}' | '\u{2029}' => out.push(' '),
            '{' => out.push('('),
            '}' => out.push(')'),
            '\\' => out.push('/'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn sanitize_font_name(raw: &str) -> String {
    let cleaned = escape_ass_text(raw).replace(',', " ");
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        DEFAULT_FONT_NAME.to_string()
    } else {
        normalized
    }
}

fn ends_with_sentence_punctuation(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', ')', ']', '\u{201D}', '\u{2019}']);
    matches!(trimmed.chars().last(), Some('.' | '!' | '?'))
}

fn flush_cue(buf: &mut Vec<WordTiming>, out: &mut Vec<SubtitleCue>) {
    if buf.is_empty() {
        return;
    }
    let words = std::mem::take(buf);
    let start_sec = words.first().map(|w| w.start_sec).unwrap_or(0.0);
    let end_sec = words
        .iter()
        .map(|w| w.end_sec)
        .fold(start_sec, f64::max);
    let text = words
        .iter()
        .map(|w| w.word.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    out.push(SubtitleCue {
        start_sec,
        end_sec,
        text,
        words,
    });
}

/// Enforces strictly monotonic, non-overlapping cue and word boundaries (`cue[i].end_sec <= cue[i+1].start_sec`),
/// dropping empty or zero-duration cues (`<= 1e-4s`) before clamping and trimming clipped trailing words.
pub fn normalize_non_overlapping_cues(cues: Vec<SubtitleCue>) -> Vec<SubtitleCue> {
    let mut cleaned: Vec<SubtitleCue> = cues
        .into_iter()
        .filter_map(|mut cue| {
            let text = cue.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return None;
            }
            let start_sec = sanitize_nonneg(cue.start_sec);
            let end_sec = sanitize_nonneg(cue.end_sec).max(start_sec);
            if end_sec <= start_sec + 1e-4 {
                return None;
            }
            cue.start_sec = start_sec;
            cue.end_sec = end_sec;
            cue.text = text;
            Some(cue)
        })
        .collect();

    cleaned.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));

    let n = cleaned.len();
    for i in 0..n {
        if i + 1 < n {
            let next_start = cleaned[i + 1].start_sec;
            let start = cleaned[i].start_sec;
            cleaned[i].end_sec = cleaned[i].end_sec.min(next_start).max(start);
        }
        let c_start = cleaned[i].start_sec;
        let c_end = cleaned[i].end_sec;

        if !cleaned[i].words.is_empty() {
            let orig_len = cleaned[i].words.len();
            let mut words: Vec<WordTiming> = cleaned[i]
                .words
                .iter()
                .filter_map(|w| {
                    let wt = w.word.trim();
                    if wt.is_empty() {
                        return None;
                    }
                    let raw_ws = sanitize_nonneg(w.start_sec);
                    if raw_ws >= c_end - 1e-4 {
                        return None;
                    }
                    let ws = raw_ws.clamp(c_start, c_end);
                    let we = sanitize_nonneg(w.end_sec).clamp(ws, c_end);
                    Some(WordTiming {
                        word: wt.to_string(),
                        start_sec: ws,
                        end_sec: we,
                    })
                })
                .collect();

            words.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));
            let wn = words.len();
            for k in 0..wn {
                if k + 1 < wn {
                    let next_ws = words[k + 1].start_sec;
                    let ws = words[k].start_sec;
                    words[k].end_sec = words[k].end_sec.min(next_ws).max(ws);
                }
            }
            if words.len() < orig_len && !words.is_empty() {
                cleaned[i].text = words
                    .iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            cleaned[i].words = words;
        }
    }

    cleaned.retain(|c| c.end_sec > c.start_sec + 1e-4);
    cleaned
}

/// Groups word timings into crisp short cues split on word count, silence gaps, or sentence punctuation.
pub fn regroup_words_into_short_cues(
    words: &[WordTiming],
    max_words_per_cue: usize,
    max_gap_sec: f64,
) -> Vec<SubtitleCue> {
    if words.is_empty() {
        return Vec::new();
    }

    let max_words = max_words_per_cue.max(1);
    let gap_limit = if max_gap_sec.is_finite() {
        max_gap_sec.max(0.0)
    } else {
        0.5
    };

    let mut sanitized: Vec<WordTiming> = words
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.word.trim();
            if trimmed.is_empty() {
                return None;
            }
            let start_sec = sanitize_nonneg(raw.start_sec);
            let end_sec = sanitize_nonneg(raw.end_sec).max(start_sec);
            Some(WordTiming {
                word: trimmed.to_string(),
                start_sec,
                end_sec,
            })
        })
        .collect();

    if sanitized.is_empty() {
        return Vec::new();
    }

    sanitized.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));
    for i in 0..sanitized.len().saturating_sub(1) {
        let next_start = sanitized[i + 1].start_sec;
        let ws = sanitized[i].start_sec;
        sanitized[i].end_sec = sanitized[i].end_sec.min(next_start).max(ws);
    }

    let mut cues = Vec::new();
    let mut current: Vec<WordTiming> = Vec::new();

    for word in sanitized {
        if let Some(prev) = current.last() {
            let gap = word.start_sec - prev.end_sec;
            if current.len() >= max_words
                || gap > gap_limit
                || ends_with_sentence_punctuation(&prev.word)
            {
                flush_cue(&mut current, &mut cues);
            }
        }

        current.push(word);
    }

    flush_cue(&mut current, &mut cues);
    normalize_non_overlapping_cues(cues)
}

/// Allocates `[original_cue.start_sec, original_cue.end_sec]` proportionally across translated words.
pub fn map_translated_text_to_cue_words(
    original_cue: &SubtitleCue,
    translated_text: &str,
) -> SubtitleCue {
    let start_sec = sanitize_nonneg(original_cue.start_sec);
    let end_sec = sanitize_nonneg(original_cue.end_sec).max(start_sec);
    let duration = end_sec - start_sec;

    let tokens: Vec<&str> = translated_text.split_whitespace().collect();
    if tokens.is_empty() {
        return SubtitleCue {
            start_sec,
            end_sec,
            text: String::new(),
            words: Vec::new(),
        };
    }

    let weights: Vec<usize> = tokens.iter().map(|t| t.chars().count().max(1)).collect();
    let total_chars: usize = weights.iter().sum();

    let mut words = Vec::with_capacity(tokens.len());
    let mut acc: usize = 0;
    let mut prev_end = start_sec;

    for (idx, (&tok, &weight)) in tokens.iter().zip(&weights).enumerate() {
        let w_start = prev_end;
        acc += weight;
        let w_end = if idx + 1 == tokens.len() {
            end_sec
        } else {
            let frac = acc as f64 / total_chars as f64;
            (start_sec + duration * frac).clamp(w_start, end_sec)
        };
        words.push(WordTiming {
            word: tok.to_string(),
            start_sec: w_start,
            end_sec: w_end,
        });
        prev_end = w_end;
    }

    SubtitleCue {
        start_sec,
        end_sec,
        text: tokens.join(" "),
        words,
    }
}

fn to_centisec(sec: f64) -> u64 {
    let s = sanitize_nonneg(sec).min(MAX_ASS_SEC);
    (s * 100.0).round() as u64
}

fn format_centisec(total_cs: u64) -> String {
    let cs = total_cs % 100;
    let total_sec = total_cs / 100;
    let secs = total_sec % 60;
    let total_min = total_sec / 60;
    let mins = total_min % 60;
    let hours = total_min / 60;
    format!("{hours}:{mins:02}:{secs:02}.{cs:02}")
}

fn sanitize_overlay_text(opt: &Option<String>) -> Option<String> {
    let raw = opt.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let escaped = escape_ass_text(raw);
    let normalized = escaped.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn wrap_hook_to_two_lines(cleaned: &str, max_chars_per_line: usize) -> Vec<String> {
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }

    let full = words.join(" ");
    let full_chars = full.chars().count();
    if full_chars <= max_chars_per_line {
        return vec![full];
    }

    if words.len() == 1 {
        let chars: Vec<char> = words[0].chars().collect();
        let mid = chars.len() / 2;
        return vec![
            chars[..mid].iter().collect(),
            chars[mid..].iter().collect(),
        ];
    }

    let mut best_split = 1usize;
    let mut best_score = (usize::MAX, usize::MAX, usize::MAX);

    for k in 1..words.len() {
        let len1 = words[..k].join(" ").chars().count();
        let len2 = words[k..].join(" ").chars().count();
        let score = (
            len1.max(len2),
            len1.abs_diff(len2),
            usize::from(len1 < len2),
        );
        if score < best_score {
            best_score = score;
            best_split = k;
        }
    }

    vec![words[..best_split].join(" "), words[best_split..].join(" ")]
}

fn compute_line_breaks(tokens: &[&str], max_chars: usize) -> Vec<bool> {
    let mut breaks = vec![false; tokens.len()];
    let mut line_chars = 0usize;

    for (idx, tok) in tokens.iter().enumerate() {
        let len = tok.chars().count();
        if idx == 0 {
            line_chars = len;
            continue;
        }
        if line_chars + 1 + len > max_chars {
            breaks[idx] = true;
            line_chars = len;
        } else {
            line_chars += 1 + len;
        }
    }

    breaks
}

fn format_rounded_rect_path(
    center_x: i32,
    center_y: i32,
    width: i32,
    height: i32,
    radius: i32,
) -> String {
    let x0 = (center_x - width / 2).clamp(0, PLAY_RES_X);
    let x1 = (x0 + width).clamp(x0 + 2, PLAY_RES_X);
    let y0 = (center_y - height / 2).clamp(0, PLAY_RES_Y);
    let y1 = (y0 + height).clamp(y0 + 2, PLAY_RES_Y);

    let r = radius.clamp(1, ((x1 - x0) / 2).min((y1 - y0) / 2));
    let c = ((r as f64) * BEZIER_KAPPA).round() as i32;

    format!(
        "m {} {} l {} {} b {} {} {} {} {} {} l {} {} b {} {} {} {} {} {} l {} {} b {} {} {} {} {} {} l {} {} b {} {} {} {} {} {}",
        x0 + r, y0,
        x1 - r, y0,
        x1 - r + c, y0, x1, y0 + r - c, x1, y0 + r,
        x1, y1 - r,
        x1, y1 - r + c, x1 - r + c, y1, x1 - r, y1,
        x0 + r, y1,
        x0 + r - c, y1, x0, y1 - r + c, x0, y1 - r,
        x0, y0 + r,
        x0, y0 + r - c, x0 + r - c, y0, x0 + r, y0,
    )
}

fn append_hook_overlay(out: &mut String, hook_text: &str, end_stamp: &str) {
    let lines = wrap_hook_to_two_lines(hook_text, HOOK_WRAP_CHARS);
    if lines.is_empty() {
        return;
    }

    let max_line_chars = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1);
    let width = ((max_line_chars as f64) * 24.0 + 84.0)
        .clamp(280.0, 980.0)
        .round() as i32;
    let height = ((lines.len() as f64) * 56.0 + 36.0).round() as i32;
    let radius = ((height as f64) * 0.35).min(28.0).round() as i32;
    let path = format_rounded_rect_path(HOOK_CENTER_X, HOOK_CENTER_Y, width, height, radius);

    let _ = writeln!(
        out,
        "Dialogue: 0,0:00:00.00,{end_stamp},HookBox,,0,0,0,,{{\\an7\\pos(0,0)\\p1\\c&H141414&\\1a&H20&\\bord3\\3c&H00E6FF&}}{path}{{\\p0}}"
    );
    let wrapped = lines.join(r"\N");
    let _ = writeln!(
        out,
        "Dialogue: 1,0:00:00.00,{end_stamp},HookText,,0,0,0,,{{\\an5\\pos({HOOK_CENTER_X},{HOOK_CENTER_Y})}}{wrapped}"
    );
}

fn append_karaoke_cue(out: &mut String, cue: &SubtitleCue) {
    let cue_start = sanitize_nonneg(cue.start_sec);
    let cue_end = sanitize_nonneg(cue.end_sec);

    let words: Vec<(String, f64)> = cue
        .words
        .iter()
        .filter_map(|w| {
            let clean = escape_ass_text(w.word.trim());
            let normalized = clean.split_whitespace().collect::<Vec<_>>().join(" ");
            if normalized.is_empty() {
                None
            } else {
                Some((normalized, sanitize_nonneg(w.start_sec)))
            }
        })
        .collect();

    if words.is_empty() {
        let clean = escape_ass_text(cue.text.trim());
        let tokens: Vec<&str> = clean.split_whitespace().collect();
        if tokens.is_empty() {
            return;
        }
        let start_cs = to_centisec(cue_start);
        let end_cs = to_centisec(cue_end);
        if end_cs <= start_cs {
            return;
        }
        let breaks = compute_line_breaks(&tokens, KARAOKE_WRAP_CHARS);
        let mut rendered = String::new();
        for (idx, &tok) in tokens.iter().enumerate() {
            if idx > 0 {
                rendered.push_str(if breaks[idx] { r"\N" } else { " " });
            }
            rendered.push_str(tok);
        }
        let _ = writeln!(
            out,
            "Dialogue: 2,{},{},Karaoke,,0,0,0,,{{\\an5\\pos({KARAOKE_POS_X},{KARAOKE_POS_Y})}}{{\\c&HFFFFFF&}}{rendered}",
            format_centisec(start_cs),
            format_centisec(end_cs),
        );
        return;
    }

    let effective_end = if cue_end > cue_start {
        cue_end
    } else {
        cue.words
            .iter()
            .map(|w| sanitize_nonneg(w.end_sec))
            .fold(cue_start, f64::max)
    };
    if effective_end <= cue_start {
        return;
    }

    // Build clamped, monotonic, gap-free word boundaries within [cue_start, effective_end].
    let mut starts = Vec::with_capacity(words.len());
    starts.push(cue_start);
    for (_, raw_start) in words.iter().skip(1) {
        let prev = *starts.last().unwrap();
        starts.push(raw_start.clamp(prev, effective_end));
    }

    let token_refs: Vec<&str> = words.iter().map(|(w, _)| w.as_str()).collect();
    let breaks = compute_line_breaks(&token_refs, KARAOKE_WRAP_CHARS);

    for active_idx in 0..words.len() {
        let w_start_cs = to_centisec(starts[active_idx]);
        let w_end_sec = if active_idx + 1 < words.len() {
            starts[active_idx + 1]
        } else {
            effective_end
        };
        let w_end_cs = to_centisec(w_end_sec);
        if w_end_cs <= w_start_cs {
            continue;
        }

        let mut line_text = String::new();
        for (idx, word) in token_refs.iter().enumerate() {
            if idx > 0 {
                line_text.push_str(if breaks[idx] { r"\N" } else { " " });
            }
            if idx == active_idx {
                line_text.push_str(r"{\c&H00E6FF&}");
            } else {
                line_text.push_str(r"{\c&HFFFFFF&}");
            }
            line_text.push_str(word);
        }

        let _ = writeln!(
            out,
            "Dialogue: 2,{},{},Karaoke,,0,0,0,,{{\\an5\\pos({KARAOKE_POS_X},{KARAOKE_POS_Y})}}{line_text}",
            format_centisec(w_start_cs),
            format_centisec(w_end_cs),
        );
    }
}

/// Renders a complete `1080x1920` `.ass` subtitle document with vector hook pill, karaoke words, and credits.
pub fn render_ass_document(cues: &[SubtitleCue], spec: &AssOverlaySpec) -> String {
    let font = sanitize_font_name(&spec.font_name);
    let max_cue_end_cs = cues
        .iter()
        .flat_map(|c| {
            std::iter::once(c.end_sec).chain(c.words.iter().map(|w| w.end_sec))
        })
        .map(to_centisec)
        .max()
        .unwrap_or(0);
    let total_end_cs = if max_cue_end_cs > 0 {
        max_cue_end_cs
    } else {
        DEFAULT_SILENT_OVERLAY_CS
    };
    let total_end = format_centisec(total_end_cs);

    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "[Script Info]");
    let _ = writeln!(out, "ScriptType: v4.00+");
    let _ = writeln!(out, "PlayResX: {PLAY_RES_X}");
    let _ = writeln!(out, "PlayResY: {PLAY_RES_Y}");
    let _ = writeln!(out, "WrapStyle: 2");
    let _ = writeln!(out, "ScaledBorderAndShadow: yes");
    let _ = writeln!(out, "YCbCr Matrix: TV.709");
    let _ = writeln!(out);
    let _ = writeln!(out, "[V4+ Styles]");
    let _ = writeln!(
        out,
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding"
    );
    let _ = writeln!(
        out,
        "Style: Karaoke,{font},72,&H00FFFFFF,&H0000E6FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,6,2,2,64,64,440,1"
    );
    let _ = writeln!(
        out,
        "Style: HookBox,{font},44,&H00141414,&H00141414,&H0000E6FF,&H00000000,0,0,0,0,100,100,0,0,1,3,0,7,0,0,0,1"
    );
    let _ = writeln!(
        out,
        "Style: HookText,{font},46,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,5,60,60,0,1"
    );
    let _ = writeln!(
        out,
        "Style: Watermark,{font},28,&H55FFFFFF,&H55FFFFFF,&H88000000,&H00000000,0,0,0,0,100,100,0,0,1,2,1,9,48,48,80,1"
    );
    let _ = writeln!(
        out,
        "Style: SourceCredit,{font},26,&H55FFFFFF,&H55FFFFFF,&H88000000,&H00000000,0,0,0,0,100,100,0,0,1,2,1,1,48,48,400,1"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "[Events]");
    let _ = writeln!(
        out,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );

    if let Some(hook) = sanitize_overlay_text(&spec.hook_banner) {
        append_hook_overlay(&mut out, &hook, &total_end);
    }
    if let Some(watermark) = sanitize_overlay_text(&spec.watermark) {
        let _ = writeln!(
            out,
            "Dialogue: 1,0:00:00.00,{total_end},Watermark,,0,0,0,,{{\\an9\\pos(1032,80)}}{watermark}"
        );
    }
    if let Some(credit) = sanitize_overlay_text(&spec.source_credit) {
        let _ = writeln!(
            out,
            "Dialogue: 1,0:00:00.00,{total_end},SourceCredit,,0,0,0,,{{\\an1\\pos(48,1520)}}{credit}"
        );
    }

    for cue in cues {
        append_karaoke_cue(&mut out, cue);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start_sec: f64, end_sec: f64) -> WordTiming {
        WordTiming {
            word: text.to_string(),
            start_sec,
            end_sec,
        }
    }

    fn cue(start_sec: f64, end_sec: f64, text: &str, words: Vec<WordTiming>) -> SubtitleCue {
        SubtitleCue {
            start_sec,
            end_sec,
            text: text.to_string(),
            words,
        }
    }

    #[test]
    fn ass_header_declares_1080x1920_and_font_name() {
        let cues = vec![cue(
            0.0,
            1.0,
            "Halo dunia",
            vec![word("Halo", 0.0, 0.5), word("dunia", 0.5, 1.0)],
        )];
        let spec = AssOverlaySpec::default();
        let doc = render_ass_document(&cues, &spec);

        assert!(doc.contains("[Script Info]"));
        assert!(doc.contains("PlayResX: 1080"));
        assert!(doc.contains("PlayResY: 1920"));
        assert!(doc.contains("WrapStyle: 2"));
        assert!(doc.contains("ScaledBorderAndShadow: yes"));
        assert!(doc.contains("[V4+ Styles]"));
        assert!(doc.contains("Plus Jakarta Sans ExtraBold"));
        assert!(doc.contains("[Events]"));

        // Ensure malicious commas/braces in font_name cannot corrupt CSV Style columns
        let dirty_font_doc = render_ass_document(
            &cues,
            &AssOverlaySpec {
                font_name: "My,Font\n{bad}".into(),
                ..AssOverlaySpec::default()
            },
        );
        let style_line = dirty_font_doc
            .lines()
            .find(|l| l.starts_with("Style: Karaoke,"))
            .unwrap();
        assert_eq!(style_line.split(',').count(), 23);
    }

    #[test]
    fn karaoke_renders_active_yellow_and_inactive_white_per_word_window() {
        let cues = vec![
            cue(
                1.0,
                2.2,
                "Ini momen gila",
                vec![
                    word("Ini", 1.0, 1.3),
                    word("momen", 1.4, 1.8),
                    word("gila", 1.8, 2.2),
                ],
            ),
            cue(2.5, 3.5, "Tanpa kata per-kata", vec![]),
        ];
        let doc = render_ass_document(&cues, &AssOverlaySpec::default());

        let layer2_lines: Vec<&str> = doc
            .lines()
            .filter(|line| line.starts_with("Dialogue: 2,"))
            .collect();
        assert_eq!(layer2_lines.len(), 4);

        assert!(layer2_lines[0].contains("0:00:01.00,0:00:01.40,Karaoke"));
        assert!(layer2_lines[0].contains(r"{\c&H00E6FF&}Ini"));
        assert!(layer2_lines[0].contains(r"{\c&HFFFFFF&}momen"));
        assert!(layer2_lines[0].contains(r"{\c&HFFFFFF&}gila"));

        assert!(layer2_lines[1].contains("0:00:01.40,0:00:01.80,Karaoke"));
        assert!(layer2_lines[1].contains(r"{\c&HFFFFFF&}Ini"));
        assert!(layer2_lines[1].contains(r"{\c&H00E6FF&}momen"));
        assert!(layer2_lines[1].contains(r"{\c&HFFFFFF&}gila"));

        assert!(layer2_lines[2].contains("0:00:01.80,0:00:02.20,Karaoke"));
        assert!(layer2_lines[2].contains(r"{\c&HFFFFFF&}Ini"));
        assert!(layer2_lines[2].contains(r"{\c&HFFFFFF&}momen"));
        assert!(layer2_lines[2].contains(r"{\c&H00E6FF&}gila"));

        assert!(layer2_lines[3].contains("0:00:02.50,0:00:03.50,Karaoke"));
        assert!(layer2_lines[3].contains("Tanpa kata per-kata"));

        assert!(
            doc.contains(r"\an5\pos(540,1420)") || doc.contains(",2,64,64,440,"),
            "expected lower-third safe zone positioning"
        );
        assert!(doc.contains(",1,6,2,"), "expected Outline=6 and Shadow=2");

        // Long karaoke cues wrap cleanly with \N under WrapStyle: 2
        let long_cues = vec![cue(
            0.0,
            2.0,
            "mempertanggungjawabkan kejadian paling mengejutkan",
            vec![
                word("mempertanggungjawabkan", 0.0, 0.7),
                word("kejadian", 0.7, 1.2),
                word("paling", 1.2, 1.6),
                word("mengejutkan", 1.6, 2.0),
            ],
        )];
        let long_doc = render_ass_document(&long_cues, &AssOverlaySpec::default());
        let first_long = long_doc
            .lines()
            .find(|l| l.starts_with("Dialogue: 2,"))
            .unwrap();
        assert!(first_long.contains(r"\N"));

        // Overlapping/out-of-bounds word timings clamp strictly inside [cue.start_sec, cue.end_sec]
        let clamped_cues = vec![cue(
            1.0,
            2.0,
            "Satu Dua Tiga",
            vec![
                word("Satu", 0.5, 1.6),
                word("Dua", 1.4, 1.9),
                word("Tiga", 2.2, 2.6),
            ],
        )];
        let clamped_doc = render_ass_document(&clamped_cues, &AssOverlaySpec::default());
        let clamped_lines: Vec<&str> = clamped_doc
            .lines()
            .filter(|l| l.starts_with("Dialogue: 2,"))
            .collect();
        assert_eq!(clamped_lines.len(), 2);
        assert!(clamped_lines[0].contains("0:00:01.00,0:00:01.40"));
        assert!(clamped_lines[1].contains("0:00:01.40,0:00:02.00"));
    }

    #[test]
    fn hook_banner_emits_layer0_vector_pill_and_layer1_wrapped_text() {
        let cues = vec![cue(0.0, 5.0, "Halo", vec![word("Halo", 0.0, 5.0)])];
        let spec = AssOverlaySpec {
            hook_banner: Some("DETIK-DETIK CLUTCH PALING GILA DI TURNAMEN INI".into()),
            ..AssOverlaySpec::default()
        };
        let doc = render_ass_document(&cues, &spec);

        let box_line = doc
            .lines()
            .find(|l| l.starts_with("Dialogue: 0,") && l.contains(",HookBox,"))
            .expect("expected Layer 0 HookBox line");
        assert!(box_line.contains("0:00:00.00,0:00:05.00"));
        assert!(box_line.contains(r"\an7\pos(0,0)\p1\c&H141414&\1a&H20&\bord3\3c&H00E6FF&"));
        assert!(box_line.contains("m "));
        assert!(box_line.contains(" b "));
        assert!(box_line.contains(r"{\p0}"));

        // Verify all vector coordinates remain within 1080x1920 bounds
        let path_body = box_line
            .split(r"\3c&H00E6FF&}")
            .nth(1)
            .unwrap()
            .strip_suffix(r"{\p0}")
            .unwrap();
        let nums: Vec<i32> = path_body
            .split_whitespace()
            .filter_map(|tok| tok.parse::<i32>().ok())
            .collect();
        assert!(nums.len() >= 10);
        for pair in nums.chunks_exact(2) {
            assert!((0..=1080).contains(&pair[0]), "x out of bounds: {}", pair[0]);
            assert!((0..=1920).contains(&pair[1]), "y out of bounds: {}", pair[1]);
        }

        let text_line = doc
            .lines()
            .find(|l| l.starts_with("Dialogue: 1,") && l.contains(",HookText,"))
            .expect("expected Layer 1 HookText line");
        assert!(text_line.contains("0:00:00.00,0:00:05.00"));
        assert!(text_line.contains(r"{\an5\pos(540,210)}"));
        assert!(text_line.contains(r"\N"), "long hook should wrap cleanly");
        assert_eq!(
            text_line.matches(r"\N").count(),
            1,
            "wrapped hook must have at most 2 lines"
        );

        let no_hook_doc = render_ass_document(
            &cues,
            &AssOverlaySpec {
                hook_banner: Some("   \n  ".into()),
                ..AssOverlaySpec::default()
            },
        );
        assert!(!no_hook_doc.contains("Dialogue: 0,"));
        assert!(!no_hook_doc.contains(",HookText,"));
    }

    #[test]
    fn escape_ass_text_sanitizes_braces_backslashes_and_newlines() {
        let raw = "Hello {\\b1}world\\Nnext\nline2\r\nline3\rend";
        let sanitized = escape_ass_text(raw);

        assert!(!sanitized.contains('{'));
        assert!(!sanitized.contains('}'));
        assert!(!sanitized.contains('\\'));
        assert!(!sanitized.contains('\n'));
        assert!(!sanitized.contains('\r'));
        assert!(sanitized.contains("Hello"));
        assert!(sanitized.contains("world"));
        assert!(sanitized.contains("end"));

        let cues = vec![cue(
            0.0,
            2.0,
            "Cue {\\c&H0000FF&}hack\\N",
            vec![word("{\\fs200}Hack\\N", 0.0, 2.0)],
        )];
        let spec = AssOverlaySpec {
            hook_banner: Some("Hook {\\b1}\\N\ninjected".into()),
            watermark: Some("@wm{\\a1}\r\ntest".into()),
            source_credit: Some("Sumber: {bad}\\Nsrc".into()),
            font_name: "Plus Jakarta Sans ExtraBold".into(),
        };
        let doc = render_ass_document(&cues, &spec);
        assert!(!doc.contains(r"{\fs200}"));
        assert!(!doc.contains(r"{\c&H0000FF&}"));
        assert!(!doc.contains(r"{\b1}"));
        assert!(!doc.contains(r"{\a1}"));
    }

    #[test]
    fn map_translated_text_to_cue_words_preserves_exact_bounds_proportionally() {
        let orig = cue(
            10.0,
            16.0,
            "Let's go right now",
            vec![
                word("Let's", 10.0, 11.5),
                word("go", 11.5, 12.5),
                word("right", 12.5, 14.0),
                word("now", 14.0, 16.0),
            ],
        );

        let mapped = map_translated_text_to_cue_words(&orig, "Ayo   gaskeun sekarang");
        assert!((mapped.start_sec - 10.0).abs() < 1e-12);
        assert!((mapped.end_sec - 16.0).abs() < 1e-12);
        assert_eq!(mapped.text, "Ayo gaskeun sekarang");
        assert_eq!(mapped.words.len(), 3);

        assert!((mapped.words[0].start_sec - 10.0).abs() < 1e-12);
        assert!((mapped.words[0].end_sec - 11.0).abs() < 1e-9);
        assert!((mapped.words[1].start_sec - mapped.words[0].end_sec).abs() < 1e-12);
        assert!((mapped.words[1].end_sec - (10.0 + 10.0 / 3.0)).abs() < 1e-9);
        assert!((mapped.words[2].start_sec - mapped.words[1].end_sec).abs() < 1e-12);
        assert!((mapped.words[2].end_sec - 16.0).abs() < 1e-12);

        let utf8_mapped = map_translated_text_to_cue_words(&orig, "🔥 gas");
        assert_eq!(utf8_mapped.words.len(), 2);
        assert!((utf8_mapped.words[0].end_sec - 11.5).abs() < 1e-9);
        assert!((utf8_mapped.words[1].end_sec - 16.0).abs() < 1e-12);

        let empty = map_translated_text_to_cue_words(&orig, "   ");
        assert!((empty.start_sec - 10.0).abs() < 1e-12);
        assert!((empty.end_sec - 16.0).abs() < 1e-12);
        assert!(empty.text.is_empty());
        assert!(empty.words.is_empty());
    }

    #[test]
    fn regroup_words_into_short_cues_splits_on_count_gap_and_punctuation() {
        let words = vec![
            word("Version", 0.0, 0.3),
            word("3.5", 0.3, 0.6),
            word("is", 0.6, 0.8),
            word("live", 0.8, 1.0),
            word("now!", 1.0, 1.3),
            word("Next", 1.35, 1.6),
            word("gap", 2.4, 2.7),
            word("one", 2.7, 2.9),
            word("two", 2.9, 3.1),
            word("three", 3.1, 3.3),
        ];

        let cues = regroup_words_into_short_cues(&words, 4, 0.5);
        assert_eq!(cues.len(), 4);
        assert_eq!(cues[0].text, "Version 3.5 is live");
        assert_eq!(cues[1].text, "now!");
        assert_eq!(cues[2].text, "Next");
        assert_eq!(cues[3].text, "gap one two three");
        assert!((cues[0].start_sec - 0.0).abs() < 1e-12);
        assert!((cues[0].end_sec - 1.0).abs() < 1e-12);
        assert!((cues[3].start_sec - 2.4).abs() < 1e-12);
        assert!((cues[3].end_sec - 3.3).abs() < 1e-12);

        assert!(regroup_words_into_short_cues(&[], 3, 0.5).is_empty());
    }

    #[test]
    fn normalize_non_overlapping_cues_clamps_overlaps_and_drops_empty_cues() {
        let overlapping = vec![
            cue(
                0.0,
                3.52,
                "Apa sih sih?",
                vec![
                    word("Apa", 0.0, 0.16),
                    word("sih", 0.16, 0.44),
                    word("sih?", 0.44, 3.52),
                ],
            ),
            cue(
                0.64,
                5.68,
                "Oke jadi",
                vec![word("Oke", 0.64, 1.68), word("jadi", 1.68, 5.68)],
            ),
            cue(
                3.52,
                5.32,
                "kita bakal",
                vec![word("kita", 3.52, 3.96), word("bakal", 3.96, 5.32)],
            ),
            cue(6.0, 6.0, "zero dur", vec![]),
        ];

        let normalized = normalize_non_overlapping_cues(overlapping);
        assert_eq!(normalized.len(), 3);
        assert!((normalized[0].end_sec - 0.64).abs() < 1e-9);
        assert!((normalized[0].words.last().unwrap().end_sec - 0.64).abs() < 1e-9);
        assert!((normalized[1].start_sec - 0.64).abs() < 1e-9);
        assert!((normalized[1].end_sec - 3.52).abs() < 1e-9);
        assert!((normalized[1].words.last().unwrap().end_sec - 3.52).abs() < 1e-9);
        assert!((normalized[2].start_sec - 3.52).abs() < 1e-9);
        assert!((normalized[2].end_sec - 5.32).abs() < 1e-9);
    }

    #[test]
    fn regroup_words_into_short_cues_prevents_overlaps_from_bloated_word_ends() {
        // Simulates bloated YouTube rolling-caption end_sec (jadi ends at 5.68 while kita starts at 3.52)
        let words = vec![
            word("Oke,", 0.64, 1.68),
            word("jadi", 1.68, 5.68),
            word("kita", 3.52, 3.72),
            word("bakal", 3.72, 3.96),
            word("bikin", 3.96, 4.44),
        ];

        let cues = regroup_words_into_short_cues(&words, 4, 0.8);
        assert!(cues.len() >= 2);
        for pair in cues.windows(2) {
            assert!(
                pair[0].end_sec <= pair[1].start_sec + 1e-9,
                "overlapping cues: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(cues[0].end_sec <= cues[1].start_sec + 1e-9);
    }

    #[test]
    fn normalize_non_overlapping_cues_preserves_valid_cue_when_zero_duration_shares_start_and_drops_clipped_words() {
        let cues = vec![
            cue(
                1.0,
                3.0,
                "Valid first cue",
                vec![
                    word("Valid", 1.0, 1.4),
                    word("first", 1.4, 1.8),
                    word("cue", 2.2, 3.0),
                ],
            ),
            cue(1.0, 1.0, "Zero duration at same start", vec![]),
            cue(
                2.0,
                3.5,
                "Second cue",
                vec![word("Second", 2.0, 2.6), word("cue", 2.6, 3.5)],
            ),
        ];

        let normalized = normalize_non_overlapping_cues(cues);
        assert_eq!(normalized.len(), 2, "zero-dur cue must not wipe valid cue at same start");
        assert!((normalized[0].start_sec - 1.0).abs() < 1e-9);
        assert!((normalized[0].end_sec - 2.0).abs() < 1e-9);
        // Word "cue" starting at 2.2 >= c_end (2.0) must be dropped instead of squashed to [2.0, 2.0]
        assert_eq!(normalized[0].words.len(), 2);
        assert_eq!(normalized[0].text, "Valid first");
        assert_eq!(normalized[1].text, "Second cue");
    }

    #[test]
    fn watermark_and_source_credit_emit_layer1_events_when_non_empty() {
        let cues = vec![cue(0.0, 4.0, "Tes", vec![word("Tes", 0.0, 4.0)])];
        let spec = AssOverlaySpec {
            hook_banner: None,
            watermark: Some("@clipper.id".into()),
            source_credit: Some("Sumber: Kanal Gaming".into()),
            font_name: "Plus Jakarta Sans ExtraBold".into(),
        };
        let doc = render_ass_document(&cues, &spec);

        let wm_line = doc
            .lines()
            .find(|l| l.starts_with("Dialogue: 1,") && l.contains(",Watermark,"))
            .expect("expected Watermark Dialogue");
        assert!(wm_line.contains("0:00:00.00,0:00:04.00"));
        assert!(wm_line.contains("@clipper.id"));

        let credit_line = doc
            .lines()
            .find(|l| l.starts_with("Dialogue: 1,") && l.contains(",SourceCredit,"))
            .expect("expected SourceCredit Dialogue");
        assert!(credit_line.contains("0:00:00.00,0:00:04.00"));
        assert!(credit_line.contains("Sumber: Kanal Gaming"));

        let silent_doc = render_ass_document(
            &[],
            &AssOverlaySpec {
                hook_banner: Some("Silent Hook".into()),
                ..AssOverlaySpec::default()
            },
        );
        let silent_box = silent_doc
            .lines()
            .find(|l| l.starts_with("Dialogue: 0,") && l.contains(",HookBox,"))
            .expect("expected HookBox on silent clip");
        assert!(!silent_box.contains("0:00:00.00,0:00:00.00"));
    }
}
