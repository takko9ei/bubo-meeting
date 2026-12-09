mod discovery;

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::pipeline::Cancellation;

pub use discovery::CodexSource;
pub(super) use discovery::Environment;
use discovery::resolve;
pub(crate) use discovery::{BRIDGE_FILE, CACHE_FILE};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const DEFAULT_SUMMARY_TIMEOUT_SECS: u32 = 300;
const LOG_BYTES: u64 = 8_192;
const STREAM_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SummaryError {
    #[error(
        "找不到 Codex CLI 或无法启动。请在终端安装 Codex，在设置中填写绝对路径，或运行 bubo-codex-setup.command"
    )]
    Missing,
    #[error("Codex CLI 尚未使用 ChatGPT 登录。请在终端运行 codex login 后重新检查")]
    LoggedOut,
    #[error("Codex 额度已用完，请稍后重试")]
    Quota,
    #[error("Codex 响应超时（TIMEOUT）。请检查网络后重试")]
    Timeout,
    #[error("已取消生成，可以重试")]
    Cancelled,
    #[error("Codex 调用失败。请在设置中重新检查，或查看错误详情")]
    Execution,
    #[error("Codex 纪要未通过格式校验，请重试")]
    InvalidOutput,
    #[error("Codex 输出超过大小限制。请缩短会议分段或减少笔记后重试")]
    OutputTooLarge,
    #[error("单条转录记录超过纪要输入限制，请缩短发言人名称")]
    InputTooLarge,
    #[error("请先生成转录稿")]
    NoTranscript,
}

impl SummaryError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Missing => "CODEX_UNAVAILABLE",
            Self::LoggedOut => "NOT_LOGGED_IN",
            Self::Timeout => "TIMEOUT",
            Self::Cancelled => "CANCELLED",
            Self::InvalidOutput => "SCHEMA_INVALID",
            Self::OutputTooLarge => "OUTPUT_TOO_LARGE",
            Self::Execution => "NONZERO_EXIT",
            Self::Quota => "QUOTA_EXCEEDED",
            Self::InputTooLarge => "INPUT_TOO_LARGE",
            Self::NoTranscript => "NO_TRANSCRIPT",
        }
    }
}

#[derive(Default)]
pub(super) struct RunControl<'a> {
    deadline: Option<Instant>,
    cancel: Option<&'a Cancellation>,
}

impl<'a> RunControl<'a> {
    pub(super) fn new(timeout: Duration, cancel: &'a Cancellation) -> Self {
        Self {
            deadline: Some(Instant::now() + timeout),
            cancel: Some(cancel),
        }
    }

    pub(super) fn check(&self) -> Result<(), SummaryError> {
        if self.cancel.is_some_and(|cancel| cancel.check().is_err()) {
            Err(SummaryError::Cancelled)
        } else if self.deadline.is_some_and(|end| Instant::now() >= end) {
            Err(SummaryError::Timeout)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{kind}")]
pub struct SummaryFailure {
    pub kind: SummaryError,
    pub detail: String,
}

impl SummaryFailure {
    fn new(kind: SummaryError, metadata: &str) -> Self {
        Self {
            kind,
            detail: format!("分类：{}\n{metadata}", kind.code()),
        }
    }
}

impl From<SummaryError> for SummaryFailure {
    fn from(kind: SummaryError) -> Self {
        Self::new(kind, "退出码：未启动")
    }
}

impl From<io::Error> for SummaryFailure {
    fn from(error: io::Error) -> Self {
        Self::new(
            SummaryError::Execution,
            &format!("本地读写失败（{:?}）。", error.kind()),
        )
    }
}

#[derive(Default, Serialize)]
pub struct CodexStatus {
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub source: Option<CodexSource>,
    pub error_code: Option<&'static str>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct Codex {
    program: Option<PathBuf>,
    storage: Option<PathBuf>,
    pub(super) timeout: Duration,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            program: None,
            storage: None,
            timeout: Duration::from_secs(u64::from(DEFAULT_SUMMARY_TIMEOUT_SECS)),
        }
    }
}

impl Codex {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: Some(program.into()),
            ..Self::default()
        }
    }

    pub(crate) fn with_storage(mut self, root: PathBuf) -> Self {
        self.storage = Some(root);
        self
    }

    pub fn inspect(&self) -> CodexStatus {
        let mut status = CodexStatus::default();
        let start = Instant::now();
        let result = self.preflight(&mut status, true, &RunControl::default());
        self.log_elapsed("预检", start, status.version.as_deref(), &result);
        if let Err(error) = result {
            self.log_failure(error.kind, status.version.as_deref(), &error.detail);
            status.error_code = Some(error.kind.code());
            status.error = Some(error.to_string());
        }
        status
    }

    pub(super) fn preflight(
        &self,
        status: &mut CodexStatus,
        refresh: bool,
        control: &RunControl<'_>,
    ) -> Result<Environment, SummaryFailure> {
        let root = self.storage.as_deref();
        if let Some(program) = &self.program {
            status.source = Some(CodexSource::Manual);
            status.path = Some(program.clone());
        }
        let directory = tempfile::tempdir()?;
        let mut resolved = resolve(
            self.program.as_deref(),
            root,
            refresh,
            directory.path(),
            control,
        )?;
        status.path = Some(resolved.environment.path.clone());
        status.source = Some(resolved.source);
        let version = |environment: &Environment| {
            let mut command = environment.command(directory.path());
            command.arg("--version");
            let response = Invocation::run(&mut command, None, "检查版本", PROBE_TIMEOUT, control)?;
            if !response.status.success() {
                return Err(response.failure(response.classify(), ""));
            }
            let version = version_line(&response.stdout)
                .or_else(|| version_line(&response.stderr))
                .ok_or_else(|| {
                    response.failure(SummaryError::Execution, "未返回 Codex CLI 版本。")
                })?;
            self.log(None, Some(version), &response.metadata(""));
            Ok(version.to_owned())
        };
        let detected_version = match version(&resolved.environment) {
            Err(first)
                if resolved.source == CodexSource::Auto
                    && !matches!(first.kind, SummaryError::Cancelled | SummaryError::Timeout) =>
            {
                match root.and_then(discovery::load_bridge) {
                    Some(bridge)
                        if bridge.environment.path != resolved.environment.path
                            || bridge.environment.path_env != resolved.environment.path_env =>
                    {
                        self.log_failure(first.kind, None, &first.detail);
                        resolved = bridge;
                        status.path = Some(resolved.environment.path.clone());
                        status.source = Some(resolved.source);
                        version(&resolved.environment)?
                    }
                    _ => return Err(first),
                }
            }
            result => result?,
        };
        status.version = Some(detected_version.clone());
        resolved.environment.version = Some(detected_version);
        if let Some(root) = root {
            resolved.save(root)?;
        }

        let mut command = resolved.environment.command(directory.path());
        command.args(["login", "status"]);
        let response = Invocation::run(&mut command, None, "检查登录状态", PROBE_TIMEOUT, control)?;
        let message = response.message();
        if !response.status.success()
            || !message
                .lines()
                .any(|line| line.trim() == "logged in using chatgpt")
        {
            let kind = if response.status.success() || login_error(&message) {
                SummaryError::LoggedOut
            } else {
                response.classify()
            };
            return Err(response.failure(kind, ""));
        }
        self.log(None, status.version.as_deref(), &response.metadata(""));
        Ok(resolved.environment)
    }

    pub(super) fn log_elapsed<T>(
        &self,
        stage: &str,
        start: Instant,
        version: Option<&str>,
        result: &Result<T, SummaryFailure>,
    ) {
        self.log(
            result.as_ref().err().map(|error| error.kind),
            version,
            &format!("阶段：{stage}\n耗时：{} 毫秒", start.elapsed().as_millis()),
        );
    }

    pub(super) fn log_failure(
        &self,
        kind: SummaryError,
        version: Option<&str>,
        metadata: &str,
    ) -> Option<String> {
        self.log(Some(kind), version, metadata)
    }

    pub(super) fn log(
        &self,
        kind: Option<SummaryError>,
        version: Option<&str>,
        metadata: &str,
    ) -> Option<String> {
        let root = self.storage.as_ref()?;
        let mut options = OpenOptions::new();
        options.create(true).append(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut log = options.open(root.join("bubo-codex.log")).ok()?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let class = kind.map_or("OK", SummaryError::code);
        let version = version.and_then(version_line).unwrap_or("未知");
        // Metadata is assembled from fixed stage labels, numbers and allowlisted CLI messages.
        let entry = format!("{timestamp} ms · {class} · {version}\n{metadata}\n\n");
        log.lock().ok()?;
        log.write_all(entry.as_bytes()).ok()?;
        kind.and_then(|_| tail(&mut log).ok())
    }
}

pub(super) struct Invocation {
    pub(super) status: ExitStatus,
    stdout: String,
    stderr: String,
    stage: &'static str,
    elapsed: Duration,
}

impl Invocation {
    pub(super) fn run(
        command: &mut Command,
        input: Option<File>,
        stage: &'static str,
        timeout: Duration,
        control: &RunControl<'_>,
    ) -> Result<Self, SummaryFailure> {
        let start = Instant::now();
        let invocation_end = start + timeout;
        let end = control
            .deadline
            .map_or(invocation_end, |deadline| deadline.min(invocation_end));
        let interrupted = || match control.check() {
            Err(SummaryError::Timeout) => {
                Some((SummaryError::Timeout, "达到纪要生成总时限。".into()))
            }
            Err(kind) => Some((kind, "已请求取消。".into())),
            Ok(()) if Instant::now() >= end => Some((
                SummaryError::Timeout,
                format!("单次调用达到 {} 毫秒时限。", timeout.as_millis()),
            )),
            Ok(()) => None,
        };
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        command
            // An input file reaches EOF independently of the parent process.
            .stdin(input.map_or_else(Stdio::null, Stdio::from))
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        if let Some((kind, note)) = interrupted() {
            return Err(SummaryFailure::new(
                kind,
                &format!(
                    "阶段：{stage}\n退出码：未启动\n耗时：{} 毫秒\n{note}",
                    start.elapsed().as_millis()
                ),
            ));
        }
        let mut child = command.spawn().map_err(|error| {
            let note = format!(
                "阶段：{stage}\n退出码：未启动\n耗时：{} 毫秒\n无法启动子进程（{:?}）。",
                start.elapsed().as_millis(),
                error.kind()
            );
            SummaryFailure::new(SummaryError::Missing, &note)
        })?;
        let oversized = |file: &File| file.metadata().is_ok_and(|m| m.len() > STREAM_LIMIT);
        let failure = loop {
            if let Some(failure) = interrupted() {
                break failure;
            }
            if oversized(&stdout) || oversized(&stderr) {
                break (SummaryError::OutputTooLarge, "CLI 输出超过 4 MiB。".into());
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    // The child may have written after the last size check.
                    let response = Self {
                        status,
                        stdout: tail(&mut stdout)?,
                        stderr: tail(&mut stderr)?,
                        stage,
                        elapsed: start.elapsed(),
                    };
                    if oversized(&stdout) || oversized(&stderr) {
                        return Err(
                            response.failure(SummaryError::OutputTooLarge, "CLI 输出超过 4 MiB。")
                        );
                    }
                    return Ok(response);
                }
                Ok(None) => {
                    thread::sleep(
                        end.saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(25)),
                    );
                }
                Err(error) => {
                    break (
                        SummaryError::Execution,
                        format!("无法等待子进程（{:?}）。", error.kind()),
                    );
                }
            }
        };
        #[cfg(unix)]
        // A CLI shim can leave descendants running with the output files open.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        let status = child.wait().ok();
        Err(SummaryFailure::new(
            failure.0,
            &metadata(
                stage,
                status,
                start.elapsed(),
                &failure.1,
                &tail(&mut stdout).unwrap_or_default(),
                &tail(&mut stderr).unwrap_or_default(),
            ),
        ))
    }

    fn error_events(&self) -> impl Iterator<Item = String> + '_ {
        self.stdout.lines().filter_map(error_event)
    }

    fn message(&self) -> String {
        let stdout = if self.stage == "生成纪要" {
            self.error_events().collect::<Vec<_>>().join("\n")
        } else {
            self.stdout.clone()
        };
        format!("{}\n{stdout}", self.stderr).to_ascii_lowercase()
    }

    pub(super) fn classify(&self) -> SummaryError {
        let message = self.message();
        if login_error(&message) {
            SummaryError::LoggedOut
        } else if ["usage limit", "quota", "rate limit"]
            .iter()
            .any(|hint| message.contains(hint))
        {
            SummaryError::Quota
        } else if [
            "invalid schema",
            "invalid json schema",
            "invalid_json_schema",
            "schema validation",
            "failed to load output schema",
        ]
        .iter()
        .any(|hint| message.contains(hint))
        {
            SummaryError::InvalidOutput
        } else {
            SummaryError::Execution
        }
    }

    pub(super) fn failure(&self, kind: SummaryError, note: &str) -> SummaryFailure {
        SummaryFailure::new(kind, &self.metadata(note))
    }

    pub(super) fn metadata(&self, note: &str) -> String {
        metadata(
            self.stage,
            Some(self.status),
            self.elapsed,
            note,
            &self.stdout,
            &self.stderr,
        )
    }
}

fn error_event(line: &str) -> Option<String> {
    let event = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let message = match event["type"].as_str()? {
        "error" => &event["message"],
        "turn.failed" => &event["error"]["message"],
        "item.completed" if event["item"]["type"] == "error" => &event["item"]["message"],
        _ => return None,
    };
    message.as_str().map(str::to_owned)
}

fn metadata(
    stage: &str,
    status: Option<ExitStatus>,
    elapsed: Duration,
    note: &str,
    stdout: &str,
    stderr: &str,
) -> String {
    let status = status.map_or_else(|| "未知".into(), |status| status.to_string());
    let mut metadata = format!(
        "阶段：{stage}\n退出码：{}\n耗时：{} 毫秒",
        status.strip_prefix("exit status: ").unwrap_or(&status),
        elapsed.as_millis(),
    );
    if !note.is_empty() {
        metadata.push('\n');
        metadata.push_str(note);
    }
    let lines = stderr
        .lines()
        .chain(stdout.lines())
        .filter_map(diagnostic_line)
        .chain(
            stdout
                .lines()
                .filter_map(error_event)
                .map(|message| format!("ERROR: {}", diagnostic_message(&message))),
        );
    for line in lines.take(12) {
        metadata.push('\n');
        metadata.push_str(&line);
    }
    metadata
}

fn tail(file: &mut File) -> io::Result<String> {
    let length = file.metadata()?.len();
    let bytes = length.min(LOG_BYTES);
    file.seek(SeekFrom::End(-(bytes as i64)))?;
    let mut tail = Vec::new();
    file.take(bytes).read_to_end(&mut tail)?;
    let text = String::from_utf8_lossy(&tail);
    Ok(if length > bytes {
        text.split_once('\n')
            .map_or("", |(_, rest)| rest)
            .to_owned()
    } else {
        text.into_owned()
    })
}

fn version_line(text: &str) -> Option<&str> {
    static VERSION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:codex-cli|OpenAI Codex) v?[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}(?:-(?:alpha|beta|rc)\.[0-9]{1,5})?$").unwrap()
    });
    text.lines()
        .map(str::trim)
        .find(|line| VERSION.is_match(line))
}

fn login_error(message: &str) -> bool {
    static LOGIN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?ix)
            \b(?:not\s+(?:logged\s+in|authenticated)|missing\s+(?:api\s+key|authentication)|login\s+required|
                sign\s+in\s+to\s+codex|please\s+log\s*in|authentication\s+required|
                (?:http\s+|status(?:\s+code)?\s*[:=]?\s*)401|unauthorized)\b
            | \b(?:please\s+(?:run\s+)?|run\s+|try\s+|use\s+)[`'"]?codex\s+login\b
            | (?m:^\s*[`'"]?codex\s+login[`'"]?\s*[.!]?\s*$)
        "#).unwrap()
    });
    LOGIN.is_match(message)
}

fn diagnostic_line(line: &str) -> Option<String> {
    if let Some(version) = version_line(line) {
        return Some(version.to_owned());
    }
    static ANSI: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    static LEVEL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:\d{4}-\d\d-\d\dT[\d:.]+Z\s+)?(ERROR|WARN(?:ING)?)(?::\s*|\s+)(?:codex_[\w:]+:\s*)?(.*)$").unwrap()
    });
    let clean = ANSI.replace_all(line, "");
    let parts = LEVEL.captures(clean.trim())?;
    let level = if parts[1].eq_ignore_ascii_case("ERROR") {
        "ERROR"
    } else {
        "WARN"
    };
    Some(format!("{level}: {}", diagnostic_message(&parts[2])))
}

fn diagnostic_message(message: &str) -> &'static str {
    if login_error(message) {
        return "需要 Codex 登录";
    }
    let message = message.to_ascii_lowercase();
    for (prefix, label) in [
        ("invalid json schema", "JSON schema 无效"),
        ("invalid schema", "schema 无效"),
        ("failed to load output schema", "无法读取输出 schema"),
        ("rate limit", "请求触发频率限制"),
        ("usage limit", "用量已达上限"),
        ("stream disconnected", "响应流断开"),
        ("connection refused", "连接被拒绝"),
        ("unexpected argument", "CLI 参数异常"),
    ] {
        if message.starts_with(prefix) {
            return label;
        }
    }
    "详细信息已隐藏"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_jp_es_login_errors_without_matching_bare_numbers() {
        for line in [
            "Not logged in",
            "ERROR: Missing API key for openai",
            "missing authentication",
            "Please run `codex login` to continue.",
            "Please 'codex login'",
            "`codex login`",
            "Unexpected status 401 Unauthorized",
        ] {
            assert!(login_error(line), "{line}");
        }
        for line in [
            "Logged in using ChatGPT",
            "processed 1401 events",
            "codex login helper initialized",
        ] {
            assert!(!login_error(line), "{line}");
        }
    }
}
