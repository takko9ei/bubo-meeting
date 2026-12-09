use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    export,
    model::{ActionItem, Citation, Summary, SummaryItem},
    store::MeetingData,
};

const SCHEMA: &str = include_str!("summary.schema.json");
const PROMPT: &str = include_str!("summary-prompt.txt");
const CHUNK_BYTES: usize = 16 * 1024;
const CHUNK_MS: u64 = 4 * 60_000;
const RESPONSE_BYTES: u64 = 12 * 1024;
const TOLERANCE_MS: u64 = 2_000;

pub use crate::codex::{Codex, CodexSource, CodexStatus, SummaryError, SummaryFailure};

use crate::codex::{Environment, Invocation};

impl Codex {
    pub fn generate(&self, data: &MeetingData) -> Result<Summary, SummaryFailure> {
        let mut status = CodexStatus::default();
        self.generate_with_status(data, &mut status)
            .map_err(|mut error| {
                if let Some(tail) =
                    self.log_failure(error.kind, status.version.as_deref(), &error.detail)
                {
                    error.detail.push_str("\n\nbubo-codex.log 尾部\n");
                    error.detail.push_str(&tail);
                }
                error
            })
    }

    fn generate_with_status(
        &self,
        data: &MeetingData,
        status: &mut CodexStatus,
    ) -> Result<Summary, SummaryFailure> {
        if data.words.is_empty() {
            return Err(SummaryError::NoTranscript.into());
        }
        let executable = self.preflight(status, false)?;
        let directory = tempfile::tempdir()?;
        let path = directory.path();
        fs::write(path.join("schema.json"), SCHEMA)?;
        let mut parts = Vec::new();
        let mut source_references = HashSet::new();
        for chunk in chunks(data)? {
            let draft = self.request(
                &executable,
                path,
                &format!("整理这一批会议资料（每行一个 JSON 记录）：\n{chunk}"),
            )?;
            source_references.extend(draft.references());
            parts.push(draft);
        }
        while parts.len() > 1 {
            let mut merged = Vec::new();
            let mut drafts = parts.into_iter();
            while let Some(first) = drafts.next() {
                let Some(second) = drafts.next() else {
                    merged.push(first);
                    break;
                };
                let input =
                    serde_json::to_string(&[first, second]).map_err(|_| SummaryError::Execution)?;
                merged.push(self.request(&executable, path, &format!(
                    "合并以下连续资料的分段纪要，归并跨段议题和重复条目，保留不同观点、结论、待办和未决问题。必须原样复制所属条目的时间戳及观点发言人。不要新增引用。\n{input}"
                ))?);
            }
            parts = merged;
        }
        Ok(parts
            .pop()
            .expect("non-empty transcript")
            .checked(data, &source_references))
    }

    fn request(
        &self,
        executable: &Environment,
        path: &Path,
        task: &str,
    ) -> Result<Draft, SummaryFailure> {
        let output = path.join("answer.json");
        let input = path.join("input.txt");
        let mut last_failure = SummaryFailure::from(SummaryError::InvalidOutput);
        for attempt in 0..2 {
            match fs::remove_file(&output) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
            let correction = if attempt == 0 {
                ""
            } else {
                "\n上一次返回格式有误。请仅返回完整 JSON，严格遵守 schema。\n"
            };
            let prompt = format!("{PROMPT}{correction}\n{task}");
            fs::write(&input, &prompt)?;
            let mut command = executable.command(path);
            command
                .args([
                    "exec",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--sandbox",
                    "read-only",
                    "-c",
                    "approval_policy=\"never\"",
                    "-c",
                    "model_provider=\"openai\"",
                    "-c",
                    "features.shell_tool=false",
                    "-c",
                    "web_search=\"disabled\"",
                    "--json",
                    "--output-schema",
                    "schema.json",
                    "--output-last-message",
                    "answer.json",
                    "-",
                ])
                .stdin(File::open(&input)?);
            let response = Invocation::run(&mut command, "生成纪要", self.timeout)?;
            if !response.status.success() {
                return Err(response.failure(response.classify(), ""));
            }
            let mut payload = Vec::new();
            let note = match File::open(&output)
                .and_then(|file| file.take(RESPONSE_BYTES + 1).read_to_end(&mut payload))
            {
                Err(error) => format!("未能读取纪要输出（{:?}）。", error.kind()),
                Ok(_) if payload.len() as u64 > RESPONSE_BYTES => {
                    return Err(
                        response.failure(SummaryError::OutputTooLarge, "纪要输出超过 12 KiB。")
                    );
                }
                Ok(_) => match serde_json::from_slice::<Draft>(&payload) {
                    Ok(draft) => {
                        self.log(None, executable.version.as_deref(), &response.metadata(""));
                        return Ok(draft);
                    }
                    Err(error) => format!(
                        "纪要输出不符合 schema（第 {} 行，第 {} 列）。",
                        error.line(),
                        error.column()
                    ),
                },
            };
            last_failure = response.failure(SummaryError::InvalidOutput, &note);
            if attempt == 0 {
                self.log_failure(
                    last_failure.kind,
                    executable.version.as_deref(),
                    &last_failure.detail,
                );
            }
        }
        Err(last_failure)
    }
}

fn chunks(data: &MeetingData) -> Result<Vec<String>, SummaryError> {
    #[derive(Serialize)]
    struct Row<'a> {
        #[serde(rename = "来源")]
        source: &'static str,
        #[serde(rename = "开始毫秒")]
        start: Option<u64>,
        #[serde(rename = "结束毫秒")]
        end: Option<u64>,
        #[serde(rename = "发言人")]
        speaker: Option<&'a str>,
        #[serde(rename = "内容")]
        text: &'a str,
    }
    let mut rows = Vec::new();
    // Short timestamped turns stay useful even if a participant speaks for several minutes.
    for words in data
        .words
        .chunk_by(|left, right| left.start_ms / 12_000 == right.start_ms / 12_000)
    {
        for segment in export::transcript_words(data, words) {
            rows.push((
                segment.start_ms,
                segment.end_ms,
                segment.speaker_name,
                segment.text,
            ));
        }
    }
    let transcript = rows.iter().map(|(start, end, speaker, text)| Row {
        source: "转录",
        start: Some(*start),
        end: Some(*end),
        speaker: Some(speaker),
        text,
    });
    let notes = data.notes.iter().map(|note| Row {
        source: "手动笔记",
        start: note.at_ms,
        end: None,
        speaker: None,
        text: &note.text,
    });
    let mut chunks = Vec::new();
    let mut chunk = String::new();
    let mut window = None;
    for row in transcript.chain(notes) {
        // ASCII controls can occupy six JSON bytes per scalar. Split only on UTF-8 boundaries.
        let mut offset = 0;
        let ends = row
            .text
            .char_indices()
            .step_by(1_500)
            .skip(1)
            .map(|(index, _)| index);
        for end in ends.chain(std::iter::once(row.text.len())) {
            let encoded = serde_json::to_string(&Row {
                text: &row.text[offset..end],
                ..row
            })
            .expect("row serializes");
            if encoded.len() + 1 > CHUNK_BYTES {
                return Err(SummaryError::InputTooLarge);
            }
            let row_window = row
                .start
                .filter(|_| row.end.is_some())
                .map(|start| start / CHUNK_MS);
            if !chunk.is_empty()
                && (chunk.len() + encoded.len() + 1 > CHUNK_BYTES
                    || (row_window.is_some() && window != row_window))
            {
                chunks.push(std::mem::take(&mut chunk));
            }
            chunk.push_str(&encoded);
            chunk.push('\n');
            window = row_window;
            offset = end;
        }
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    Ok(chunks)
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Span {
    #[serde(rename = "开始毫秒")]
    start: i64,
    #[serde(rename = "结束毫秒")]
    end: i64,
}

type Reference = (Span, Option<String>);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    #[serde(rename = "内容")]
    text: String,
    #[serde(rename = "时间戳")]
    spans: Vec<Span>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Viewpoint {
    #[serde(rename = "发言人")]
    speaker: String,
    #[serde(rename = "内容")]
    text: String,
    #[serde(rename = "时间戳")]
    spans: Vec<Span>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    #[serde(rename = "事项")]
    text: String,
    #[serde(rename = "负责人", deserialize_with = "nullable")]
    owner: Option<String>,
    #[serde(rename = "截止", deserialize_with = "nullable")]
    due: Option<String>,
    #[serde(rename = "时间戳")]
    spans: Vec<Span>,
}

fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    #[serde(rename = "概要")]
    overview: Entry,
    #[serde(rename = "议题")]
    topics: Vec<Entry>,
    #[serde(rename = "观点")]
    viewpoints: Vec<Viewpoint>,
    #[serde(rename = "结论")]
    conclusions: Vec<Entry>,
    #[serde(rename = "待办")]
    actions: Vec<Action>,
    #[serde(rename = "未决问题")]
    open_questions: Vec<Entry>,
}

impl Draft {
    fn references(&self) -> impl Iterator<Item = Reference> {
        std::iter::once(&self.overview)
            .chain(self.topics.iter())
            .chain(&self.conclusions)
            .chain(&self.open_questions)
            .flat_map(|entry| entry.spans.iter().map(|span| (*span, None)))
            .chain(
                self.actions
                    .iter()
                    .flat_map(|entry| entry.spans.iter().map(|span| (*span, None))),
            )
            .chain(self.viewpoints.iter().flat_map(|entry| {
                entry
                    .spans
                    .iter()
                    .map(|span| (*span, Some(entry.speaker.clone())))
            }))
    }

    fn checked(self, data: &MeetingData, sources: &HashSet<Reference>) -> Summary {
        let item = |text, spans: Vec<Span>, speaker: Option<String>| {
            let citations = spans
                .into_iter()
                .map(|span| {
                    let mut citation = Citation {
                        start_ms: span.start,
                        end_ms: span.end,
                        speaker: None,
                        verified: false,
                    };
                    citation.verified = span.start >= 0
                        && span.end >= span.start
                        && sources.contains(&(span, speaker.clone()));
                    if citation.verified {
                        check_citation(data, &mut citation, speaker.as_deref());
                    }
                    citation
                })
                .collect();
            SummaryItem {
                text,
                citations,
                speaker,
            }
        };
        let entries = |entries: Vec<Entry>| {
            entries
                .into_iter()
                .map(|entry| item(entry.text, entry.spans, None))
                .collect()
        };
        Summary {
            overview: vec![item(self.overview.text, self.overview.spans, None)],
            topics: entries(self.topics),
            conclusions: entries(self.conclusions),
            open_questions: entries(self.open_questions),
            viewpoints: self
                .viewpoints
                .into_iter()
                .map(|entry| item(entry.text, entry.spans, Some(entry.speaker)))
                .collect(),
            actions: self
                .actions
                .into_iter()
                .map(|entry| ActionItem {
                    item: item(entry.text, entry.spans, None),
                    owner: entry.owner,
                    due: entry.due,
                })
                .collect(),
        }
    }
}

fn check_citation(data: &MeetingData, citation: &mut Citation, claimed: Option<&str>) {
    citation.speaker = None;
    let Ok(start_ms) = u64::try_from(citation.start_ms) else {
        citation.verified = false;
        return;
    };
    let Ok(end_ms) = u64::try_from(citation.end_ms) else {
        citation.verified = false;
        return;
    };
    let start = nearest_words(data, start_ms, true);
    let end = nearest_words(data, end_ms, start_ms == end_ms);
    citation.verified = start_ms <= end_ms && start.is_some() && end.is_some();
    if citation.verified
        && let (Some(claimed), Some(start), Some(end)) = (claimed, start, end)
    {
        let mut words = start.chain(end);
        let speaker = words
            .next()
            .and_then(|word| word.speaker.as_ref())
            .filter(|speaker| {
                words.all(|word| word.speaker.as_ref() == Some(*speaker))
                    && export::speaker_name(data, Some(speaker)) == claimed
            });
        citation.speaker = speaker.cloned();
        citation.verified = speaker.is_some();
    }
}

fn nearest_words(
    data: &MeetingData,
    point: u64,
    prefer_start: bool,
) -> Option<impl Iterator<Item = &crate::model::Word>> {
    let distance = move |word: &crate::model::Word| {
        word.start_ms
            .saturating_sub(point)
            .max(point.saturating_sub(word.end_ms))
    };
    let nearest = data.words.iter().map(&distance).min()?;
    if nearest > TOLERANCE_MS {
        return None;
    }
    // At a shared boundary, prefer the start of a quoted span to the previous word
    // and the end of a quoted span to the following word.
    let candidates = data
        .words
        .iter()
        .filter(move |word| distance(word) == nearest);
    let preferred = move |word: &crate::model::Word| {
        (if prefer_start {
            word.start_ms
        } else {
            word.end_ms
        }) == point
    };
    let found = candidates.clone().any(preferred);
    Some(candidates.filter(move |word| !found || preferred(word)))
}

pub fn refresh_citations(data: &MeetingData, summary: &mut Summary) {
    let items = summary
        .overview
        .iter_mut()
        .chain(&mut summary.topics)
        .chain(&mut summary.viewpoints)
        .chain(&mut summary.conclusions)
        .chain(summary.actions.iter_mut().map(|action| &mut action.item))
        .chain(&mut summary.open_questions);
    for item in items {
        for citation in item
            .citations
            .iter_mut()
            .filter(|citation| citation.verified)
        {
            let legacy_name = citation
                .speaker
                .as_ref()
                .filter(|_| item.speaker.is_none())
                .map(|speaker| export::speaker_name(data, Some(speaker)));
            check_citation(
                data,
                citation,
                item.speaker.as_deref().or(legacy_name.as_deref()),
            );
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{os::unix::fs::PermissionsExt, time::Duration};

    use super::*;
    use crate::{model::Word, store::Store};

    #[test]
    fn timed_out_fake_codex_preserves_exit_and_safe_warning() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("codex");
        fs::write(
            &executable,
            r#"#!/bin/sh
case "$1" in
  --version) echo 'codex-cli 0.173.0' ;;
  login) echo 'Logged in using ChatGPT' >&2 ;;
  exec) echo 'WARN: connection refused at private.example' >&2; cat >&2; sleep 30 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let mut store = Store::open(":memory:", dir.path()).unwrap();
        let meeting = store.create_meeting("test", 0).unwrap();
        store
            .replace_transcript(
                meeting.id,
                vec![Word::new("不应进入日志的会议内容", 0, 100)],
            )
            .unwrap();
        let mut codex = Codex::new(executable);
        codex.timeout = Duration::from_millis(400);
        let error = codex
            .generate(&store.meeting_data(meeting.id).unwrap())
            .unwrap_err();
        assert_eq!(error.kind, SummaryError::Timeout);
        assert!(error.to_string().contains("响应超时"));
        assert!(error.detail.contains("WARN: 连接被拒绝"));
        assert!(!error.detail.contains("private.example"));
        assert!(error.detail.contains("TIMEOUT"));
        assert!(error.detail.contains("退出码："));
        assert!(!error.detail.contains("不应进入日志的会议内容"));
    }
}
