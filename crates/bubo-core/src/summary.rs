mod connection_check;

use std::{collections::HashSet, time::Instant};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    export,
    model::{ActionItem, Citation, Meeting, Summary, SummaryItem, Word, valid_summary_title},
    pipeline::Cancellation,
    store::MeetingData,
};

const PROMPT: &str = include_str!("summary-prompt.txt");
const CHUNK_BYTES: usize = 16 * 1024;
const CHUNK_MS: u64 = 4 * 60_000;
const RESPONSE_BYTES: u64 = 12 * 1024;
const TOLERANCE_MS: u64 = 2_000;

pub use crate::codex::{
    Codex, CodexSource, CodexStatus, SummaryError, SummaryFailure, SummaryProfile,
};

use crate::codex::{Connection, Prompt, Reply, RunControl};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryStage {
    Preflight,
    WaitingForModel,
    CheckingCitations,
    CheckingConnection(usize),
}

impl Codex {
    pub fn generate(&self, data: &MeetingData) -> Result<Summary, SummaryFailure> {
        self.generate_controlled(data, &Cancellation::default(), |_| {})
    }

    pub fn generate_controlled(
        &self,
        data: &MeetingData,
        cancel: &Cancellation,
        report: impl FnMut(SummaryStage),
    ) -> Result<Summary, SummaryFailure> {
        let mut status = CodexStatus::default();
        self.generate_with_status(data, &mut status, cancel, report)
            .map_err(|mut error| {
                if let Some(tail) =
                    self.log_failure(error.kind, status.version.as_deref(), &error.log_detail)
                {
                    error.detail.push_str("\n\nbubo-codex.log 尾部\n");
                    error.detail.push_str(&tail);
                }
                error
            })
    }

    pub fn reprobe_connection(&self, report: impl FnMut(SummaryStage)) -> CodexStatus {
        let sample = MeetingData {
            meeting: Meeting {
                id: 0,
                title: "Codex 连接测试".into(),
                created_at_ms: 0,
                title_source: Default::default(),
            },
            words: vec![Word::new(
                "We agreed to publish the documentation on Friday. Alex will check the examples before publication.",
                0,
                8000,
            )],
            participants: vec![],
            glossary: vec![],
            speaker_marks: vec![],
            diarization_intervals: vec![],
            notes: vec![],
            speaker_mappings: Default::default(),
            summary: None,
            summary_error: None,
            exports: vec![],
        };
        self.check_connection(&sample, report)
    }

    fn generate_with_status(
        &self,
        data: &MeetingData,
        status: &mut CodexStatus,
        cancel: &Cancellation,
        mut report: impl FnMut(SummaryStage),
    ) -> Result<Summary, SummaryFailure> {
        if data.words.is_empty() {
            return Err(SummaryError::NoTranscript.into());
        }
        let control = RunControl::new(self.timeout, cancel);
        report(SummaryStage::Preflight);
        let started = Instant::now();
        let executable = self.preflight(status, false, &control);
        self.log_elapsed("预检", started, status.version.as_deref(), &executable);
        let executable = executable?;
        let connection = self.primary_connection(&executable);
        report(SummaryStage::WaitingForModel);
        self.generate_for_connection(data, &connection, &control, &mut report, None)
    }

    fn generate_for_connection(
        &self,
        data: &MeetingData,
        connection: &Connection<'_>,
        control: &RunControl<'_>,
        report: &mut impl FnMut(SummaryStage),
        mut trace: Option<&mut AttemptTrace>,
    ) -> Result<Summary, SummaryFailure> {
        let start = Instant::now();
        let drafts = self.generate_drafts(data, connection, control, &mut trace);
        self.log_elapsed(
            "生成",
            start,
            connection.environment.version.as_deref(),
            &drafts,
        );
        let (draft, sources) = drafts?;

        report(SummaryStage::CheckingCitations);
        let start = Instant::now();
        let checked = draft.checked(data, &sources, control).and_then(|summary| {
            if summary
                .overview
                .iter()
                .any(|item| item.citations.iter().any(|citation| citation.verified))
            {
                Ok(summary)
            } else {
                Err(SummaryFailure::new(
                    SummaryError::InvalidOutput,
                    "纪要概要没有可核实的引用。",
                ))
            }
        });
        self.log_elapsed(
            "校验引用",
            start,
            connection.environment.version.as_deref(),
            &checked,
        );
        checked
    }

    fn generate_drafts(
        &self,
        data: &MeetingData,
        connection: &Connection<'_>,
        control: &RunControl<'_>,
        trace: &mut Option<&mut AttemptTrace>,
    ) -> Result<(Draft, HashSet<Reference>), SummaryFailure> {
        control.check()?;
        let mut parts = Vec::new();
        let mut source_references = HashSet::new();
        for chunk in chunks(data, control)? {
            let request = Request::for_chunk(chunk);
            let draft = self.request(connection, request, control, trace)?;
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
                let request = Request {
                    task: format!(
                        "合并以下连续资料的分段纪要，给整场会议拟一个内容标题，归并跨段议题和重复条目，保留不同观点、结论、待办和未决问题。必须原样复制所属条目的时间戳及观点发言人。不要新增引用。\n{input}"
                    ),
                    transcript_chars: 0,
                    correction: false,
                };
                merged.push(self.request(connection, request, control, trace)?);
            }
            parts = merged;
        }
        control.check()?;
        Ok((
            parts.pop().expect("non-empty transcript"),
            source_references,
        ))
    }

    fn request(
        &self,
        connection: &Connection<'_>,
        mut request: Request,
        control: &RunControl<'_>,
        trace: &mut Option<&mut AttemptTrace>,
    ) -> Result<Draft, SummaryFailure> {
        loop {
            control.check()?;
            let result = self.draft_reply(connection, &request, control, trace.as_deref_mut());
            match result {
                Ok(draft) => return Ok(draft),
                Err(error) if error.retry_format && !request.correction => {
                    request.correction = true
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn draft_reply(
        &self,
        connection: &Connection<'_>,
        request: &Request,
        control: &RunControl<'_>,
        trace: Option<&mut AttemptTrace>,
    ) -> Result<Draft, SummaryFailure> {
        let text = request.prompt();
        let result = self.invoke_summary(
            connection,
            Prompt {
                text: &text,
                transcript_chars: request.transcript_chars,
            },
            self.timeout,
            control,
        );
        match result {
            Ok(reply) => {
                let parsed = read_draft(&reply);
                self.record_attempt(connection, &parsed, Some(&reply), trace);
                parsed
            }
            Err(error) => {
                let parsed = Err(error);
                self.record_attempt(connection, &parsed, None, trace);
                parsed
            }
        }
    }
}

#[derive(Default)]
struct AttemptTrace {
    details: String,
}

impl Codex {
    fn record_attempt<T>(
        &self,
        connection: &Connection<'_>,
        result: &Result<T, SummaryFailure>,
        reply: Option<&Reply>,
        trace: Option<&mut AttemptTrace>,
    ) {
        let version = connection.environment.version.as_deref();
        match result {
            Ok(_) => {
                if let Some(reply) = reply {
                    self.log(None, version, &reply.response.metadata(""));
                }
            }
            Err(error) => {
                self.log_failure(error.kind, version, &error.log_detail);
            }
        }
        if let Some(trace) = trace {
            let detail = match result {
                Ok(_) => reply.map(|reply| reply.response.probe_detail()),
                Err(error) => Some(error.detail.clone()),
            };
            if let Some(detail) = detail {
                trace.details.push_str("\n");
                trace.details.push_str(&detail);
            }
        }
    }
}

fn read_draft(reply: &Reply) -> Result<Draft, SummaryFailure> {
    let response = &reply.response;
    if !response.status.success() {
        return Err(response.failure(response.classify(), ""));
    }
    let note = match reply.read(RESPONSE_BYTES) {
        Err(error) => format!("未能读取纪要输出（{:?}）。", error.kind()),
        Ok(payload) if payload.len() as u64 > RESPONSE_BYTES => {
            return Err(response.failure(SummaryError::OutputTooLarge, "纪要输出超过 12 KiB."));
        }
        Ok(payload) => match serde_json::from_slice::<Draft>(&payload) {
            Ok(draft) if !valid_summary_title(&draft.title) => {
                "纪要标题须为 1–20 个字，且不能换行。".into()
            }
            Ok(draft) if draft.overview.text.trim().is_empty() => "纪要概要不能为空。".into(),
            Ok(draft) => return Ok(draft),
            Err(error) => format!(
                "纪要输出不符合 JSON 结构（第 {} 行，第 {} 列）。",
                error.line(),
                error.column()
            ),
        },
    };
    Err(response.failure(SummaryError::InvalidOutput, &note))
}

struct Request {
    task: String,
    transcript_chars: usize,
    correction: bool,
}

impl Request {
    fn for_chunk(chunk: Chunk) -> Self {
        Self {
            task: format!("整理这一批会议资料（每行一个 JSON 记录）：\n{}", chunk.text),
            transcript_chars: chunk.transcript_chars,
            correction: false,
        }
    }

    fn prompt(&self) -> String {
        let correction = if self.correction {
            "\n上一次返回格式有误。请根据上面的字段说明，仅返回一个完整的 JSON 对象。\n"
        } else {
            ""
        };
        format!("{PROMPT}{correction}\n{}", self.task)
    }
}

#[derive(Default)]
struct Chunk {
    text: String,
    transcript_chars: usize,
}

fn chunks(data: &MeetingData, control: &RunControl<'_>) -> Result<Vec<Chunk>, SummaryError> {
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
        #[serde(rename = "归属不确定", skip_serializing_if = "Option::is_none")]
        uncertain: Option<bool>,
        #[serde(rename = "内容")]
        text: &'a str,
    }
    let mut rows = Vec::new();
    // Short timestamped turns stay useful even if a participant speaks for several minutes.
    for words in data
        .words
        .chunk_by(|left, right| left.start_ms / 12_000 == right.start_ms / 12_000)
    {
        control.check()?;
        for segment in export::transcript_words(data, words) {
            rows.push((
                segment.start_ms,
                segment.end_ms,
                segment.speaker.map(|_| segment.speaker_name),
                segment.uncertain,
                segment.text,
            ));
        }
    }
    let transcript = rows
        .iter()
        .map(|(start, end, speaker, uncertain, text)| Row {
            source: "转录",
            start: Some(*start),
            end: Some(*end),
            speaker: speaker.as_deref(),
            uncertain: uncertain.then_some(true),
            text,
        });
    let notes = data.notes.iter().map(|note| Row {
        source: "手动笔记",
        start: note.at_ms,
        end: None,
        speaker: None,
        uncertain: None,
        text: &note.text,
    });
    let mut chunks = Vec::new();
    let mut chunk = Chunk::default();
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
            control.check()?;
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
            if !chunk.text.is_empty()
                && (chunk.text.len() + encoded.len() + 1 > CHUNK_BYTES
                    || (row_window.is_some() && window != row_window))
            {
                chunks.push(std::mem::take(&mut chunk));
            }
            chunk.text.push_str(&encoded);
            chunk.text.push('\n');
            if row.end.is_some() {
                chunk.transcript_chars += row.text[offset..end].chars().count();
            }
            window = row_window;
            offset = end;
        }
    }
    if !chunk.text.is_empty() {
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
    title: String,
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

    fn checked(
        self,
        data: &MeetingData,
        sources: &HashSet<Reference>,
        control: &RunControl<'_>,
    ) -> Result<Summary, SummaryFailure> {
        control.check()?;
        let item = |text, spans: Vec<Span>, speaker: Option<String>| {
            let citations = spans
                .into_iter()
                .map(|span| {
                    control.check()?;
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
                    Ok(citation)
                })
                .collect::<Result<_, SummaryError>>()?;
            Ok::<_, SummaryError>(SummaryItem {
                text,
                citations,
                speaker,
            })
        };
        let entries = |entries: Vec<Entry>| {
            entries
                .into_iter()
                .map(|entry| item(entry.text, entry.spans, None))
                .collect::<Result<Vec<_>, _>>()
        };
        let summary = Summary {
            title: Some(self.title.trim().into()),
            codex_fallback_model: None,
            overview: vec![item(self.overview.text, self.overview.spans, None)?],
            topics: entries(self.topics)?,
            conclusions: entries(self.conclusions)?,
            open_questions: entries(self.open_questions)?,
            viewpoints: self
                .viewpoints
                .into_iter()
                .map(|entry| item(entry.text, entry.spans, Some(entry.speaker)))
                .collect::<Result<_, _>>()?,
            actions: self
                .actions
                .into_iter()
                .map(|entry| {
                    Ok::<_, SummaryError>(ActionItem {
                        item: item(entry.text, entry.spans, None)?,
                        owner: entry.owner,
                        due: entry.due,
                    })
                })
                .collect::<Result<_, _>>()?,
        };
        control.check()?;
        Ok(summary)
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
    use std::{
        fs, os::unix::fs::PermissionsExt, path::Path, process::Command, thread, time::Duration,
    };

    use super::*;
    use crate::{model::Word, store::Store};

    fn hanging_codex(dir: &Path, stage: &str) -> Codex {
        let executable = dir.join("codex");
        fs::write(
            &executable,
            format!(
                r#"#!/bin/sh
set -eu
if [ "$1" = exec ]; then
  echo 'WARN: connection refused at private.example' >&2
  echo '{{"type":"error","message":"stream disconnected from private.example"}}'
  echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"不应展示的纪要内容"}}}}'
  cat >&2
elif read -r unexpected; then
  exit 70
fi
if [ "$1" = "{stage}" ]; then
  sleep 600 &
  echo "$$ $!" > "$0.pids"
  wait
fi
case "$1" in
  --version) echo 'codex-cli 0.173.0' ;;
  login) echo 'Logged in using ChatGPT' >&2 ;;
  exec) exit 71 ;;
esac
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        Codex::new(executable)
    }

    fn data(dir: &Path) -> MeetingData {
        let mut store = Store::open(":memory:", dir).unwrap();
        let meeting = store.create_meeting("test", 0).unwrap();
        store
            .replace_transcript(
                meeting.id,
                vec![Word::new("不应进入日志的会议内容", 0, 100)],
            )
            .unwrap();
        store.meeting_data(meeting.id).unwrap()
    }

    #[test]
    fn summary_rows_keep_manual_auto_and_unknown_attribution_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(":memory:", dir.path()).unwrap();
        let manual = store.create_meeting("人工", 0).unwrap().id;
        let auto = store.create_meeting("自动", 0).unwrap().id;
        let person = store
            .add_participant(manual, "林", "#536a48", Some(1))
            .unwrap();
        store
            .record_speaker_switch(manual, 0, Some(person.id))
            .unwrap();
        let words = vec![
            Word::new("周五只是候选", 0, 1_000),
            Word::new("下周才决定", 3_000, 4_000),
            Word::new("日期未定", 6_000, 7_000),
        ];
        let intervals = [
            crate::model::DiarizationInterval {
                speaker_label: "speaker_00".into(),
                start_ms: 0,
                end_ms: 1_000,
                confidence: Some(0.9),
            },
            crate::model::DiarizationInterval {
                speaker_label: "speaker_01".into(),
                start_ms: 3_000,
                end_ms: 4_000,
                confidence: Some(0.3),
            },
        ];
        store
            .apply_pipeline(manual, 7_000, "manual", words.clone(), &[])
            .unwrap();
        store
            .apply_pipeline(auto, 7_000, "auto", words, &intervals)
            .unwrap();
        let cancel = Cancellation::default();
        let control = RunControl::new(Duration::from_secs(5), &cancel);
        let rows = |data: &MeetingData| -> Vec<serde_json::Value> {
            chunks(data, &control)
                .unwrap()
                .into_iter()
                .flat_map(|chunk| {
                    chunk
                        .text
                        .lines()
                        .map(|row| serde_json::from_str(row).unwrap())
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let manual = rows(&store.meeting_data(manual).unwrap());
        assert_eq!(manual[0]["发言人"], "林");
        let data = store.meeting_data(auto).unwrap();
        assert!(data.speaker_marks.is_empty());
        let automatic = rows(&data);
        assert_eq!(automatic[0]["发言人"], "说话人 A");
        assert_eq!(automatic[1]["发言人"], "说话人 B");
        assert_eq!(automatic[1]["归属不确定"], true);
        assert!(automatic[2]["发言人"].is_null());
        assert_eq!(automatic[2]["归属不确定"], true);
    }

    fn assert_group_stopped(dir: &Path) {
        let pids = fs::read_to_string(dir.join("codex.pids")).unwrap();
        assert_eq!(pids.split_whitespace().count(), 2);
        let running = |pid: &str| {
            let output = Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .unwrap();
            let state = String::from_utf8(output.stdout).unwrap();
            let state = state.trim();
            // A killed grandchild may briefly be a zombie until the OS reaps it.
            !state.is_empty() && !state.starts_with('Z')
        };
        let deadline = Instant::now() + Duration::from_secs(1);
        while pids.split_whitespace().any(running) {
            assert!(
                Instant::now() < deadline,
                "process group still running: {pids}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn timed_out_fake_codex_preserves_exit_and_safe_warning() {
        let dir = tempfile::tempdir().unwrap();
        let mut codex = hanging_codex(dir.path(), "exec");
        codex.timeout = Duration::from_secs(1);
        let start = Instant::now();
        let error = codex.generate(&data(dir.path())).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_group_stopped(dir.path());
        assert_eq!(error.kind, SummaryError::Timeout);
        assert!(error.to_string().contains("响应超时"));
        assert!(error.detail.contains("WARN: 连接被拒绝"));
        assert!(
            error
                .detail
                .contains("error · ERROR: stream disconnected from private.example")
        );
        assert!(error.detail.contains("stdout 尾部脱敏摘要（最后 5 行）"));
        assert!(error.detail.contains("item.completed"));
        assert!(!error.detail.contains("不应展示的纪要内容"));
        assert!(error.detail.contains("TIMEOUT"));
        assert!(error.detail.contains("退出码："));
        assert!(!error.detail.contains("不应进入日志的会议内容"));
    }

    fn assert_preflight_timeout(target: &str, stage: &str) {
        let dir = tempfile::tempdir().unwrap();
        let codex = hanging_codex(dir.path(), target).with_storage(dir.path().to_owned());
        let start = Instant::now();
        let status = codex.inspect();
        assert!((Duration::from_secs(10)..Duration::from_secs(13)).contains(&start.elapsed()));
        assert_eq!(status.error_code, Some("TIMEOUT"));
        let log = fs::read_to_string(dir.path().join("bubo-codex.log")).unwrap();
        assert!(log.contains(stage));
        assert!(log.contains("耗时："));
        assert_group_stopped(dir.path());
    }

    #[test]
    fn version_probe_times_out_and_kills_the_group() {
        assert_preflight_timeout("--version", "检查版本");
    }

    #[test]
    fn login_probe_times_out_and_kills_the_group() {
        assert_preflight_timeout("login", "检查登录状态");
    }

    #[test]
    fn cancelling_a_running_summary_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let codex = hanging_codex(dir.path(), "exec");
        let cancel = Cancellation::default();
        let data = data(dir.path());
        let pid_file = dir.path().join("codex.pids");
        thread::scope(|scope| {
            let generated = scope.spawn(|| codex.generate_controlled(&data, &cancel, |_| {}));
            let deadline = Instant::now() + Duration::from_secs(3);
            while !fs::read_to_string(&pid_file)
                .is_ok_and(|text| text.split_whitespace().count() == 2)
            {
                if Instant::now() >= deadline {
                    cancel.cancel();
                    panic!("fake Codex did not enter exec");
                }
                thread::sleep(Duration::from_millis(10));
            }
            let start = Instant::now();
            cancel.cancel();
            assert_eq!(
                generated.join().unwrap().unwrap_err().kind,
                SummaryError::Cancelled
            );
            assert!(start.elapsed() < Duration::from_secs(1));
        });
        assert_group_stopped(dir.path());
    }
}
