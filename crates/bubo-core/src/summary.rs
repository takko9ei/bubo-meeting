use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SummaryError {
    #[error("找不到 Codex CLI，请安装后重试")]
    Missing,
    #[error("请先在 Codex CLI 中使用 ChatGPT 登录")]
    LoggedOut,
    #[error("Codex 额度已用完，请稍后重试")]
    Quota,
    #[error("Codex 响应超时，请重试")]
    Timeout,
    #[error("Codex 调用失败，请检查连接与登录状态后重试")]
    Execution,
    #[error("Codex 两次返回的纪要均不符合格式，请重试")]
    InvalidOutput,
    #[error("单条转录记录超过纪要输入限制，请缩短发言人名称")]
    InputTooLarge,
    #[error("请先生成转录稿")]
    NoTranscript,
}

#[derive(Clone)]
pub struct Codex {
    program: PathBuf,
    path: OsString,
}

impl Default for Codex {
    fn default() -> Self {
        // Finder launches the app with a shorter PATH than a login shell.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs: Vec<_> = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .collect();
        if cfg!(target_os = "macos") {
            dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                dirs.extend(
                    [".local/bin", ".npm-global/bin", ".volta/bin"].map(|dir| home.join(dir)),
                );
            }
        }
        Self {
            program: "codex".into(),
            path: std::env::join_paths(dirs).unwrap_or(path),
        }
    }
}

impl Codex {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            ..Self::default()
        }
    }

    pub fn status(&self) -> Result<(), SummaryError> {
        let directory = tempfile::tempdir().map_err(|_| SummaryError::Execution)?;
        let mut command = self.command(directory.path());
        command.args(["login", "status"]).stdin(Stdio::null());
        let (success, message) = run(&mut command, directory.path(), Duration::from_secs(15))?;
        if success
            && message
                .to_ascii_lowercase()
                .contains("logged in using chatgpt")
        {
            Ok(())
        } else {
            Err(SummaryError::LoggedOut)
        }
    }

    pub fn generate(&self, data: &MeetingData) -> Result<Summary, SummaryError> {
        self.status()?;
        if data.words.is_empty() {
            return Err(SummaryError::NoTranscript);
        }
        let directory = tempfile::tempdir().map_err(|_| SummaryError::Execution)?;
        let path = directory.path();
        fs::write(path.join("schema.json"), SCHEMA).map_err(|_| SummaryError::Execution)?;
        let mut parts = Vec::new();
        let mut source_references = HashSet::new();
        for chunk in chunks(data)? {
            let draft = self.request(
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
                merged.push(self.request(path, &format!(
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

    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .current_dir(directory)
            .env("PATH", &self.path)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_BASE_URL");
        command
    }

    fn request(&self, path: &Path, task: &str) -> Result<Draft, SummaryError> {
        let output = path.join("answer.json");
        for attempt in 0..2 {
            if let Err(error) = fs::remove_file(&output)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(SummaryError::Execution);
            }
            let correction = if attempt == 0 {
                ""
            } else {
                "\n上一次返回格式有误。请仅返回完整 JSON，严格遵守 schema。\n"
            };
            let input = path.join("input.txt");
            fs::write(&input, format!("{PROMPT}{correction}\n{task}"))
                .map_err(|_| SummaryError::Execution)?;
            let mut command = self.command(path);
            command
                .args([
                    "-a",
                    "never",
                    "exec",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--sandbox",
                    "read-only",
                    "-c",
                    "model_provider=\"openai\"",
                    "-c",
                    "features.shell_tool=false",
                    "-c",
                    "web_search=\"disabled\"",
                    "--output-schema",
                    "schema.json",
                    "--output-last-message",
                    "answer.json",
                    "-",
                ])
                .stdin(File::open(input).map_err(|_| SummaryError::Execution)?);
            let (success, diagnostics) = run(&mut command, path, Duration::from_secs(300))?;
            if !success {
                let diagnostics = diagnostics.to_ascii_lowercase();
                return Err(
                    if diagnostics.contains("usage limit")
                        || diagnostics.contains("quota")
                        || diagnostics.contains("rate limit")
                    {
                        SummaryError::Quota
                    } else if diagnostics.contains("unauthorized") || diagnostics.contains("401") {
                        SummaryError::LoggedOut
                    } else {
                        SummaryError::Execution
                    },
                );
            }
            let mut payload = Vec::new();
            if let Ok(file) = File::open(&output)
                && file
                    .take(RESPONSE_BYTES + 1)
                    .read_to_end(&mut payload)
                    .is_ok()
                && payload.len() as u64 <= RESPONSE_BYTES
                && let Ok(draft) = serde_json::from_slice::<Draft>(&payload)
            {
                return Ok(draft);
            }
        }
        Err(SummaryError::InvalidOutput)
    }
}

fn run(
    command: &mut Command,
    path: &Path,
    timeout: Duration,
) -> Result<(bool, String), SummaryError> {
    let log = path.join("codex.log");
    let file = File::create(&log).map_err(|_| SummaryError::Execution)?;
    command
        .stdout(file.try_clone().map_err(|_| SummaryError::Execution)?)
        .stderr(file);
    let mut child = command.spawn().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => SummaryError::Missing,
        _ => SummaryError::Execution,
    })?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(30)),
            pending => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if pending.is_err() {
                    SummaryError::Execution
                } else {
                    SummaryError::Timeout
                });
            }
        }
    };
    // CLI diagnostics can include the prompt. Only inspect a bounded tail for known errors.
    use io::{Seek, SeekFrom};
    let mut file = File::open(log).map_err(|_| SummaryError::Execution)?;
    let tail = file
        .metadata()
        .map_err(|_| SummaryError::Execution)?
        .len()
        .min(8_192);
    file.seek(SeekFrom::End(-(tail as i64)))
        .map_err(|_| SummaryError::Execution)?;
    let mut diagnostics = Vec::new();
    file.take(tail)
        .read_to_end(&mut diagnostics)
        .map_err(|_| SummaryError::Execution)?;
    Ok((
        status.success(),
        String::from_utf8_lossy(&diagnostics).into_owned(),
    ))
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
