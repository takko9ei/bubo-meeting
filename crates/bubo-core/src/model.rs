use serde::{Deserialize, Serialize};

pub type MeetingId = i64;
pub type ParticipantId = i64;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SpeakerId {
    Participant(ParticipantId),
    Label(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribution {
    Manual,
    Auto,
    Uncertain,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameSource {
    Auto,
    #[default]
    Manual,
}

impl NameSource {
    pub(crate) fn from_column(value: &str) -> Self {
        match value {
            "auto" => Self::Auto,
            _ => Self::Manual,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimestampPrecision {
    #[default]
    Unknown,
    TokenAligned,
    TokenEstimated,
    SegmentEstimated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsrFlag {
    RepeatedSegment,
    LowConfidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meeting {
    pub id: MeetingId,
    pub title: String,
    pub created_at_ms: u64,
    #[serde(default)]
    pub title_source: NameSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub id: ParticipantId,
    pub meeting_id: MeetingId,
    pub name: String,
    pub color: String,
    pub shortcut: Option<u8>,
    #[serde(default)]
    pub source: NameSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: Option<SpeakerId>,
    pub attribution: Attribution,
    #[serde(default)]
    pub timestamp_precision: TimestampPrecision,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asr_flags: Vec<AsrFlag>,
}

impl Word {
    pub fn new(text: impl Into<String>, start_ms: u64, end_ms: u64) -> Self {
        Self {
            text: text.into(),
            start_ms,
            end_ms,
            speaker: None,
            attribution: Attribution::Uncertain,
            timestamp_precision: TimestampPrecision::Unknown,
            asr_flags: Vec::new(),
        }
    }
}

/// 同一归属下的一段连续词序列，可随编辑重新投影。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: Option<SpeakerId>,
    pub attribution: Attribution,
    pub words: Vec<Word>,
}

impl Segment {
    pub fn project(words: &[Word]) -> Vec<Self> {
        words
            .chunk_by(|left, right| {
                left.speaker == right.speaker && left.attribution == right.attribution
            })
            .map(|chunk| Self {
                start_ms: chunk.iter().map(|word| word.start_ms).min().unwrap(),
                end_ms: chunk.iter().map(|word| word.end_ms).max().unwrap(),
                speaker: chunk[0].speaker.clone(),
                attribution: chunk[0].attribution,
                words: chunk.to_vec(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerMark {
    pub participant: ParticipantId,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingSwitch {
    pub at_ms: u64,
    pub participant: Option<ParticipantId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiarizationInterval {
    pub speaker_label: String,
    pub start_ms: u64,
    pub end_ms: u64,
    /// 引擎未提供区间置信度时留空。
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub at_ms: Option<u64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker: Option<SpeakerId>,
    pub verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryItem {
    pub text: String,
    pub citations: Vec<Citation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionItem {
    pub item: SummaryItem,
    pub owner: Option<String>,
    pub due: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_fallback_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub overview: Vec<SummaryItem>,
    pub topics: Vec<SummaryItem>,
    pub viewpoints: Vec<SummaryItem>,
    pub conclusions: Vec<SummaryItem>,
    pub actions: Vec<ActionItem>,
    pub open_questions: Vec<SummaryItem>,
}

pub(crate) fn valid_summary_title(title: &str) -> bool {
    !title.trim().is_empty() && title.chars().count() <= 20 && !title.chars().any(char::is_control)
}
