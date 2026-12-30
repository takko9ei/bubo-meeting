use std::{collections::HashMap, fmt::Write, io::Write as _, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    asr::east_asian,
    model::{ActionItem, Attribution, Segment, SpeakerId, SummaryItem, Word},
    store::{MeetingData, StoreError},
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

    pub fn save(self, data: &MeetingData, path: &Path) -> Result<(), StoreError> {
        save_atomically(path, |file| {
            file.write_all(self.render(data)?.as_bytes())?;
            Ok(())
        })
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
        let _ = write!(result, "{title_prefix}{title}\n\n");
        write_summary(&mut result, data, markdown);
        let _ = write!(result, "{heading}转录稿\n\n");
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

fn save_atomically(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    write(file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(std::io::Error::from)?;
    Ok(())
}

// Use the stored breakdown, including repeated claims in different sections.
// The reading view's deduplication must not remove evidence from the export.
fn write_summary(out: &mut String, data: &MeetingData, markdown: bool) {
    let Some(summary) = &data.summary else { return };
    let mut previous = "";
    let mut add = |section: &'static str, item: &SummaryItem, action: Option<&ActionItem>| {
        if item.text.trim().is_empty() {
            return;
        }
        if previous.is_empty() {
            let heading = if markdown { "## " } else { "" };
            let _ = write!(out, "{heading}纪要");
            if let Some(title) = summary
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty() && *title != data.meeting.title.trim())
            {
                let _ = write!(out, " · {}", summary_field(title, markdown));
            }
            out.push_str("\n\n");
            if data.summary_error.is_some() {
                out.push_str("上次生成的纪要\n\n");
            }
        }
        if previous != section {
            let heading = if markdown { "### " } else { "" };
            let _ = write!(out, "{heading}{section}\n\n");
            previous = section;
        }
        write_summary_item(out, item, action, markdown);
    };
    for (label, items) in [
        ("概要", &summary.overview),
        ("议题", &summary.topics),
        ("观点", &summary.viewpoints),
        ("结论", &summary.conclusions),
    ] {
        for item in items {
            add(label, item, None);
        }
    }
    for action in &summary.actions {
        add("后续行动", &action.item, Some(action));
    }
    for item in &summary.open_questions {
        add("未决问题", item, None);
    }
}

fn summary_field(text: &str, markdown: bool) -> String {
    let text = text.trim().replace(['\r', '\n'], " ");
    if markdown {
        escape_markdown(&text)
            .replace('~', "\\~")
            .replace('&', "\\&")
    } else {
        text
    }
}

fn write_summary_item(
    out: &mut String,
    item: &SummaryItem,
    action: Option<&ActionItem>,
    markdown: bool,
) {
    let field = |text: &str| summary_field(text, markdown);
    out.push_str("- ");
    if let Some(name) = item
        .speaker
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        if !item.citations.iter().any(|citation| citation.verified) {
            out.push_str("纪要记录：");
        }
        let _ = write!(out, "{} · ", field(name));
    }
    out.push_str(&field(&item.text));
    if let Some(action) = action {
        let value = |text: Option<&str>| {
            text.map(&field)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "未指定".into())
        };
        let _ = write!(
            out,
            "（负责人 {} · 截止 {}）",
            value(action.owner.as_deref()),
            value(action.due.as_deref())
        );
    }
    out.push_str(if markdown { "  \n  " } else { "\n  " });
    if item.citations.is_empty() {
        out.push_str("引用未核实");
    }
    for (index, citation) in item.citations.iter().enumerate() {
        if index > 0 {
            out.push_str("、");
        }
        let label = if citation.verified {
            "原文"
        } else {
            "引用未核实"
        };
        let _ = write!(
            out,
            "{label} {}–{}",
            citation_time(citation.start_ms),
            citation_time(citation.end_ms)
        );
    }
    out.push_str("\n\n");
}

fn citation_time(ms: i64) -> String {
    let sign = if ms < 0 { "−" } else { "" };
    format!("{sign}{}", timestamp(ms.unsigned_abs()))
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
    fn partial_write_does_not_replace_an_existing_export() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("旧纪要.md");
        std::fs::write(&path, "先前已保存的会议").unwrap();
        let result = save_atomically(&path, |file| {
            std::io::Write::write_all(file, "本次只写到一半".as_bytes())?;
            Err(std::io::Error::other("injected write failure").into())
        });
        assert!(matches!(result, Err(StoreError::Io(_))));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "先前已保存的会议");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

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
