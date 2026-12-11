use std::{collections::HashMap, fmt::Write, io::Write as _, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    asr::east_asian,
    model::{Attribution, Segment, SpeakerId, Word},
    store::MeetingData,
};

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Markdown,
    Txt,
    Json,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Txt => "txt",
            Self::Json => "json",
        }
    }

    pub fn save(self, data: &MeetingData, path: &Path) -> Result<(), crate::store::StoreError> {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(self.render(data)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(std::io::Error::from)?;
        Ok(())
    }

    pub fn render(self, data: &MeetingData) -> Result<String, serde_json::Error> {
        #[derive(Serialize)]
        struct Document<'a> {
            schema_version: u32,
            #[serde(flatten)]
            data: &'a MeetingData,
            segments: Vec<TranscriptSegment>,
        }
        let segments = transcript(data);
        if matches!(self, Self::Json) {
            return Ok(serde_json::to_string_pretty(&Document {
                schema_version: 1,
                data,
                segments,
            })? + "\n");
        }
        let markdown = matches!(self, Self::Markdown);
        let mut result = String::new();
        let title = data.meeting.title.replace(['\r', '\n'], " ");
        let title = if markdown {
            escape_markdown(&title)
        } else {
            title
        };
        let heading = if markdown { "## " } else { "" };
        let title_prefix = if markdown { "# " } else { "" };
        let _ = write!(result, "{title_prefix}{title}\n\n{heading}转录稿\n\n");
        for segment in segments {
            let time = timestamp(segment.start_ms);
            let speaker = segment.speaker_name.replace(['\r', '\n'], " ");
            let uncertainty = if segment.uncertain {
                "（不确定）"
            } else {
                ""
            };
            if markdown {
                let _ = write!(
                    result,
                    "**{time} · {}{uncertainty}**\n\n{}\n\n",
                    escape_markdown(&speaker),
                    escape_markdown(&segment.text),
                );
            } else {
                let _ = write!(
                    result,
                    "[{time}] {speaker}{uncertainty}\n{}\n\n",
                    segment.text
                );
            }
        }
        if !data.notes.is_empty() {
            let _ = write!(result, "{heading}手动笔记\n\n");
            for note in &data.notes {
                if let Some(at) = note.at_ms {
                    let _ = write!(result, "[{}] ", timestamp(at));
                }
                // A Markdown note can contain intentional formatting written by the user.
                let _ = write!(result, "{}\n\n", note.text);
            }
        }
        Ok(result)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: Option<SpeakerId>,
    pub speaker_name: String,
    pub text: String,
    pub uncertain: bool,
}

pub fn transcript(data: &MeetingData) -> Vec<TranscriptSegment> {
    transcript_words(data, &data.words)
}

pub(crate) fn transcript_words(data: &MeetingData, words: &[Word]) -> Vec<TranscriptSegment> {
    let mut low_confidence = HashMap::<_, Vec<_>>::new();
    for interval in &data.diarization_intervals {
        if interval
            .confidence
            .is_some_and(|confidence| confidence < 0.5)
        {
            low_confidence
                .entry(&interval.speaker_label)
                .or_default()
                .push(interval);
        }
    }
    // Keep long turns readable and expose useful ranges for reassignment.
    words
        .chunk_by(|left, right| right.start_ms.saturating_sub(left.end_ms) < 1_500)
        .flat_map(Segment::project)
        .map(|segment| {
            let low_confidence = match &segment.speaker {
                Some(SpeakerId::Label(label)) => {
                    low_confidence.get(label).is_some_and(|intervals| {
                        intervals.iter().any(|interval| {
                            segment.words.iter().any(|word| {
                                word.start_ms < interval.end_ms && interval.start_ms < word.end_ms
                            })
                        })
                    })
                }
                _ => false,
            };
            TranscriptSegment {
                start_ms: segment.start_ms,
                end_ms: segment.end_ms.max(segment.start_ms + 1),
                speaker_name: speaker_name(data, segment.speaker.as_ref()),
                uncertain: segment.speaker.is_none()
                    || segment.attribution == Attribution::Uncertain
                    || low_confidence
                    || segment.words.iter().any(|word| !word.asr_flags.is_empty()),
                speaker: segment.speaker,
                text: join_words(&segment.words),
            }
        })
        .collect()
}

pub fn speaker_name(data: &MeetingData, speaker: Option<&SpeakerId>) -> String {
    let id = match speaker {
        Some(SpeakerId::Participant(id)) => Some(*id),
        Some(SpeakerId::Label(label)) => data.speaker_mappings.get(label).copied(),
        None => None,
    };
    if let Some(person) = data
        .participants
        .iter()
        .find(|person| Some(person.id) == id)
    {
        return person.name.clone();
    }
    match speaker {
        Some(SpeakerId::Label(label)) => automatic_speaker_name(label),
        _ => "未标记".into(),
    }
}

pub fn automatic_speaker_name(label: &str) -> String {
    let Some(number) = label
        .strip_prefix("speaker_")
        .and_then(|suffix| suffix.parse::<u32>().ok())
    else {
        return format!("说话人 {label}");
    };
    let mut number = u64::from(number) + 1;
    let mut letters = Vec::new();
    while number > 0 {
        number -= 1;
        letters.push(char::from(b'A' + (number % 26) as u8));
        number /= 26;
    }
    format!("说话人 {}", letters.into_iter().rev().collect::<String>())
}

fn join_words(words: &[Word]) -> String {
    let mut text = String::new();
    for word in words {
        if let (Some(left), Some(right)) = (text.chars().last(), word.text.chars().next())
            && right.is_alphanumeric()
            && !east_asian(right)
            && !east_asian(left)
            && !matches!(left, '(' | '[' | '{' | '\u{201c}' | '\u{2018}')
            && !matches!(left, '，' | '。' | '、' | '！' | '？' | '：' | '；')
        {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
    text
}

fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1_000 % 60,
        ms % 1_000
    )
}

fn escape_markdown(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            const SPECIAL: &str = "\\`*_{}[]<>#+-.!|";
            SPECIAL.contains(c).then_some('\\').into_iter().chain([c])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{DiarizationInterval, Note},
        store::Store,
    };

    #[test]
    fn json_exports_the_glossary_snapshot_of_the_saved_transcript() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("meetings.sqlite3");
        let audio = directory.path().join("audio");
        let mut store = Store::open(&database, &audio).unwrap();
        let meeting = store.create_meeting("术语快照", 42).unwrap();
        let glossary = vec!["SSQ".to_owned(), "聚散调节冲突".to_owned()];
        assert!(store.meeting_data(meeting.id).unwrap().glossary.is_empty());
        store
            .apply_pipeline_with_glossary(
                meeting.id,
                100,
                "generation",
                vec![Word::new("SSQ", 0, 100)],
                &[],
                &glossary,
            )
            .unwrap();
        drop(store);

        let mut store = Store::open(&database, &audio).unwrap();
        let saved = store.meeting_data(meeting.id).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&ExportFormat::Json.render(&saved).unwrap()).unwrap();
        assert_eq!(json["glossary"], serde_json::json!(glossary));
        store
            .apply_pipeline(
                meeting.id,
                100,
                "generation",
                vec![Word::new("SSQ", 0, 100)],
                &[],
            )
            .unwrap();
        assert!(store.meeting_data(meeting.id).unwrap().glossary.is_empty());
    }

    #[test]
    fn exports_names_text_notes_and_unassigned_words() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(":memory:", directory.path()).unwrap();
        let meeting = store.create_meeting("周会 #2", 42).unwrap();
        let person = store
            .add_participant(meeting.id, "小林", "#888", Some(1))
            .unwrap();
        store
            .replace_diarization(
                meeting.id,
                &[DiarizationInterval {
                    speaker_label: "speaker_00".into(),
                    start_ms: 0,
                    end_ms: 800,
                    confidence: None,
                }],
            )
            .unwrap();
        store
            .map_speaker(meeting.id, "speaker_00", Some(person.id))
            .unwrap();
        store
            .replace_transcript(
                meeting.id,
                vec![
                    Word::new("Hello", 0, 100),
                    Word::new("world!", 100, 300),
                    Word::new("测", 900, 999),
                    Word::new("试", 999, 1500),
                ],
            )
            .unwrap();
        store
            .replace_notes(
                meeting.id,
                &[Note {
                    at_ms: None,
                    text: "跟进".into(),
                }],
            )
            .unwrap();
        let data = store.meeting_data(meeting.id).unwrap();
        let md = ExportFormat::Markdown.render(&data).unwrap();
        assert!(md.starts_with("# 周会 \\#2"));
        assert!(md.contains("00:00:00.000 · 小林"));
        assert!(md.contains("Hello world\\!"));
        assert!(md.contains("未标记（不确定）"));
        assert!(md.contains("测试"));
        assert!(md.contains("## 手动笔记\n\n跟进"));
        let txt = ExportFormat::Txt.render(&data).unwrap();
        assert!(txt.contains("[00:00:00.000] 小林\nHello world!"));
        let json: serde_json::Value =
            serde_json::from_str(&ExportFormat::Json.render(&data).unwrap()).unwrap();
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["words"].as_array().unwrap().len(), 4);
        assert_eq!(json["segments"][0]["speaker_name"], "小林");
        assert_eq!(json["segments"][1]["uncertain"], true);
    }
}
