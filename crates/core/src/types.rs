use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordTiming {
    pub word: String,
    pub start_sec: f64,
    pub end_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleCue {
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
    pub words: Vec<WordTiming>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptResult {
    pub language: String,
    pub has_word_timestamps: bool,
    pub cues: Vec<SubtitleCue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    #[default]
    #[serde(alias = "Auto")]
    Auto,
    #[serde(alias = "Face")]
    Face,
    #[serde(alias = "Split")]
    Split,
    #[serde(alias = "Blur")]
    Blur,
    #[serde(alias = "PassthroughVertical")]
    PassthroughVertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FaceShot {
    pub start_sec: f64,
    pub end_sec: f64,
    pub crop_center_x_norm: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DualSpeakerRects {
    pub upper: NormalizedRect,
    pub lower: NormalizedRect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliceFramingAnalysis {
    pub source_width: u32,
    pub source_height: u32,
    pub slice_duration_sec: f64,
    pub auto_recommended_layout: LayoutMode,
    pub detected_pip_facecam: Option<NormalizedRect>,
    pub pip_content_center_x_norm: f64,
    pub detected_dual_speaker: Option<DualSpeakerRects>,
    pub face_tracking_shots: Vec<FaceShot>,
    pub auto_hybrid_shots: Vec<FaceShot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SignalScores {
    pub llm: f64,
    pub audio: f64,
    pub chat: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ChannelWeights {
    pub w_llm: f64,
    pub w_audio: f64,
    pub w_chat: f64,
    pub mean_start_delta: f64,
    pub mean_end_delta: f64,
    pub sample_count: u32,
}

impl ChannelWeights {
    pub fn default_without_chat() -> Self {
        Self {
            w_llm: 0.60,
            w_audio: 0.40,
            w_chat: 0.00,
            mean_start_delta: 0.0,
            mean_end_delta: 0.0,
            sample_count: 0,
        }
    }

    pub fn default_with_chat() -> Self {
        Self {
            w_llm: 0.45,
            w_audio: 0.25,
            w_chat: 0.30,
            mean_start_delta: 0.0,
            mean_end_delta: 0.0,
            sample_count: 0,
        }
    }
}

impl Default for ChannelWeights {
    fn default() -> Self {
        Self::default_without_chat()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateDraft {
    pub start_sec: f64,
    pub end_sec: f64,
    pub scores: SignalScores,
    pub final_score: f64,
    pub reason: String,
    pub hook_banner: String,
    pub social_title: String,
    pub social_caption: String,
    pub hashtags: Vec<String>,
    pub suggested_layout: LayoutMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedbackExample {
    pub action: String,
    pub transcript_excerpt: String,
    pub reason: String,
    pub duration_sec: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_weights_defaults_match_spec() {
        let without = ChannelWeights::default_without_chat();
        assert!((without.w_llm - 0.60).abs() < 1e-9);
        assert!((without.w_audio - 0.40).abs() < 1e-9);
        assert!((without.w_chat - 0.00).abs() < 1e-9);
        assert_eq!(without.sample_count, 0);

        let with = ChannelWeights::default_with_chat();
        assert!((with.w_llm - 0.45).abs() < 1e-9);
        assert!((with.w_audio - 0.25).abs() < 1e-9);
        assert!((with.w_chat - 0.30).abs() < 1e-9);
        assert_eq!(with.sample_count, 0);
    }

    #[test]
    fn layout_mode_and_feedback_example_serde_roundtrip() {
        let mode: LayoutMode = serde_json::from_str("\"Split\"").unwrap();
        assert_eq!(mode, LayoutMode::Split);
        let json = serde_json::to_string(&LayoutMode::PassthroughVertical).unwrap();
        assert_eq!(json, "\"passthrough_vertical\"");
        let parsed: LayoutMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, LayoutMode::PassthroughVertical);

        let ex = FeedbackExample {
            action: "approve".into(),
            transcript_excerpt: "Ini momen clutch paling gila".into(),
            reason: "High energy reaction".into(),
            duration_sec: 32.5,
        };
        let s = serde_json::to_string(&ex).unwrap();
        let ex2: FeedbackExample = serde_json::from_str(&s).unwrap();
        assert_eq!(ex, ex2);

        let analysis = SliceFramingAnalysis {
            source_width: 1920,
            source_height: 1080,
            slice_duration_sec: 42.0,
            auto_recommended_layout: LayoutMode::Face,
            detected_pip_facecam: None,
            pip_content_center_x_norm: 0.5,
            detected_dual_speaker: Some(DualSpeakerRects {
                upper: NormalizedRect {
                    x: 0.05,
                    y: 0.1,
                    w: 0.4,
                    h: 0.65,
                },
                lower: NormalizedRect {
                    x: 0.52,
                    y: 0.1,
                    w: 0.4,
                    h: 0.65,
                },
            }),
            face_tracking_shots: vec![FaceShot {
                start_sec: 0.0,
                end_sec: 12.0,
                crop_center_x_norm: Some(0.28),
            }],
            auto_hybrid_shots: vec![FaceShot {
                start_sec: 0.0,
                end_sec: 12.0,
                crop_center_x_norm: Some(0.28),
            }],
        };
        let encoded = serde_json::to_string(&analysis).unwrap();
        let decoded: SliceFramingAnalysis = serde_json::from_str(&encoded).unwrap();
        assert_eq!(analysis, decoded);
    }
}
