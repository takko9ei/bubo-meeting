mod connection;
mod diagnostics;
mod discovery;
mod model;
mod profile;

use std::{
    fs::{File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::pipeline::Cancellation;

pub(crate) use connection::{Connection, Prompt, Reply};
use diagnostics::{Events, LaunchDiagnostics, OutputLines, event_type};
pub use discovery::CodexSource;
pub(super) use discovery::Environment;
use discovery::resolve;
pub(crate) use discovery::{BRIDGE_FILE, has_current_runtime};
pub(crate) use model::{FALLBACK_MODELS, ModelConfig, model_id};
use profile::DetectedProfile;
pub use profile::{ConnectionOptions, SummaryProfile};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const DEFAULT_SUMMARY_TIMEOUT_SECS: u32 = 300;
const LOG_BYTES: u64 = 8_192;
const STREAM_LIMIT: u64 = 4 * 1024 * 1024;
const STDOUT_DETAIL_LINES: usize = 5;
const SILENCE_TIMEOUT: Duration = Duration::from_secs(45);
const SUMMARY_STAGE: &str = "生成纪要";
const DETECTED_PROFILE_FILE: &str = "codex-summary-profile.json";
const CONNECTION_REPORT_FILE: &str = "codex-connection-report.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SummaryError {
    #[error("找不到 Codex CLI 或无法启动。请确认 Codex 已安装，或在设置中填写绝对路径")]
    Missing,
    #[error("Codex CLI 尚未使用 ChatGPT 登录。请在终端运行 codex login 后重新检查")]
    LoggedOut,
    #[error("Codex 额度已用完，请稍后重试")]
    Quota,
    #[error("Codex 响应超时（TIMEOUT）。请检查网络后重试")]
    Timeout,
    #[error("已取消生成，可以重试")]
    Cancelled,
    #[error("Codex 模型当前容量不足。请稍后重试或更换模型")]
    Capacity,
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
            Self::Capacity => "MODEL_AT_CAPACITY",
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

    pub(super) fn capped(&self, timeout: Duration) -> Self {
        let cap = Instant::now() + timeout;
        Self {
            deadline: Some(self.deadline.map_or(cap, |deadline| deadline.min(cap))),
            cancel: self.cancel,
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
    pub(super) log_detail: String,
    pub(super) disconnects: usize,
    pub(super) retry_format: bool,
}

impl SummaryFailure {
    pub(super) fn new(kind: SummaryError, metadata: &str) -> Self {
        let detail = format!("分类：{}\n{metadata}", kind.code());
        Self {
            kind,
            log_detail: detail.clone(),
            detail,
            disconnects: 0,
            retry_format: false,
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
    pub summary_profile: Option<SummaryProfile>,
    pub summary_profile_source: Option<CodexSource>,
    pub connection_options: ConnectionOptions,
    pub connection_report: Option<String>,
    pub effective_model: Option<String>,
    pub model_provider: Option<String>,
    pub fallback_model: Option<String>,
    pub error_code: Option<&'static str>,
    pub error: Option<String>,
    pub error_detail: Option<String>,
}

#[derive(Clone)]
pub struct Codex {
    program: Option<PathBuf>,
    storage: Option<PathBuf>,
    pub(super) selected_model: Option<String>,
    pub(super) timeout: Duration,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            program: None,
            storage: None,
            selected_model: None,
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
            self.log_failure(error.kind, status.version.as_deref(), &error.log_detail);
            status.error_code = Some(error.kind.code());
            status.error = Some(error.to_string());
        }
        if let (Some(root), Some(path), Some(version)) =
            (&self.storage, &status.path, &status.version)
        {
            status.connection_report = discovery::read_json::<profile::ConnectionReport>(
                &root.join(CONNECTION_REPORT_FILE),
            )
            .filter(|saved| {
                &saved.path == path
                    && &saved.version == version
                    && saved.requested_model == self.selected_model
            })
            .map(|saved| {
                status.fallback_model = saved.fallback_model;
                saved.text
            });
        }
        status
    }

    pub(super) fn preflight(
        &self,
        status: &mut CodexStatus,
        refresh: bool,
        control: &RunControl<'_>,
    ) -> Result<(Environment, ModelConfig), SummaryFailure> {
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
        let bridge = root.and_then(discovery::load_bridge);
        let bridge_environment = bridge.as_ref().map(|bridge| &bridge.environment);
        let mut environment = resolved.environment.with_bridge(bridge_environment);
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
        let detected_version = match version(&environment) {
            Err(first)
                if resolved.source == CodexSource::Auto
                    && !matches!(first.kind, SummaryError::Cancelled | SummaryError::Timeout) =>
            {
                match bridge {
                    Some(bridge)
                        if bridge.environment.path != resolved.environment.path
                            || bridge.environment.path_env != resolved.environment.path_env =>
                    {
                        self.log_failure(first.kind, None, &first.log_detail);
                        resolved = bridge;
                        environment = resolved.environment.clone();
                        status.path = Some(resolved.environment.path.clone());
                        status.source = Some(resolved.source);
                        version(&environment)?
                    }
                    _ => return Err(first),
                }
            }
            result => result?,
        };
        status.version = Some(detected_version.clone());
        resolved.environment.version = Some(detected_version.clone());
        environment.version = Some(detected_version);
        self.log(
            None,
            environment.version.as_deref(),
            &format!(
                "Codex CLI：{:?}\n版本来源：当前二进制 --version",
                environment.path
            ),
        );
        let config = ModelConfig::read();
        self.read_summary_profile(&environment, &config, status);
        let (model, provider) = self
            .primary_connection(&environment, status, &config, None)
            .effective_model();
        status.effective_model = model.map(str::to_owned);
        status.model_provider = Some(provider.to_owned());
        if let Some(root) = root {
            resolved.save(root)?;
        }

        let mut command = environment.command(directory.path());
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
        Ok((environment, config))
    }

    pub(super) fn read_summary_profile(
        &self,
        environment: &Environment,
        config: &ModelConfig,
        status: &mut CodexStatus,
    ) {
        status.connection_options = ConnectionOptions::default();
        if let Some(saved) = self
            .storage
            .as_ref()
            .and_then(|root| {
                discovery::read_json::<DetectedProfile>(&root.join(DETECTED_PROFILE_FILE))
            })
            .filter(|saved| {
                saved.path == environment.path
                    && saved.bridge_profile == environment.summary_profile
                    && (saved.version.is_none() || saved.version == status.version)
                    && saved.requested_model == self.selected_model
                    && saved.provider.as_deref().is_none_or(|expected| {
                        let (model, provider) = config.effective(
                            saved.profile,
                            saved.options,
                            self.selected_model.as_deref(),
                        );
                        model == saved.model.as_deref()
                            && provider == expected
                            && (!saved.options.force_https || config.can_force_https(provider))
                    })
            })
        {
            status.summary_profile = Some(saved.profile);
            status.connection_options = saved.options;
            status.summary_profile_source = Some(CodexSource::Auto);
        } else {
            status.summary_profile = environment.summary_profile;
            status.summary_profile_source =
                environment.summary_profile.map(|_| CodexSource::Bridge);
        }
    }

    pub(super) fn save_summary_profile(
        &self,
        connection: &Connection<'_>,
    ) -> Result<(), SummaryFailure> {
        let environment = connection.environment;
        let (model, provider) = connection.effective_model();
        if let Some(root) = &self.storage {
            discovery::write_json(
                &root.join(DETECTED_PROFILE_FILE),
                &DetectedProfile {
                    path: environment.path.clone(),
                    bridge_profile: environment.summary_profile,
                    profile: connection.profile,
                    options: connection.options,
                    version: environment.version.clone(),
                    model: model.map(str::to_owned),
                    provider: Some(provider.to_owned()),
                    requested_model: self.selected_model.clone(),
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn save_connection_report(
        &self,
        environment: &Environment,
        text: &str,
        fallback_model: Option<&str>,
    ) -> Result<(), SummaryFailure> {
        if let (Some(root), Some(version)) = (&self.storage, &environment.version) {
            discovery::write_json(
                &root.join(CONNECTION_REPORT_FILE),
                &profile::ConnectionReport {
                    path: environment.path.clone(),
                    version: version.clone(),
                    text: text.to_owned(),
                    requested_model: self.selected_model.clone(),
                    fallback_model: fallback_model.map(str::to_owned),
                },
            )?;
        }
        Ok(())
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
        kind.and_then(|_| read_tail(&mut log, LOG_BYTES).ok())
    }
}

pub(super) struct Invocation {
    pub(super) status: ExitStatus,
    stdout: String,
    stderr: String,
    stage: &'static str,
    elapsed: Duration,
    proxy_injected: bool,
    diagnostics: String,
    errors: String,
    classified_error: Option<SummaryError>,
    disconnects: usize,
    pub(super) observed_model: Option<String>,
}

impl Invocation {
    pub(crate) const SUMMARY_STAGE: &str = SUMMARY_STAGE;

    pub(super) fn run(
        command: &mut Command,
        input: Option<File>,
        stage: &'static str,
        timeout: Duration,
        control: &RunControl<'_>,
    ) -> Result<Self, SummaryFailure> {
        Self::run_inner(command, input, stage, timeout, control, None)
    }

    fn run_inner(
        command: &mut Command,
        input: Option<File>,
        stage: &'static str,
        timeout: Duration,
        control: &RunControl<'_>,
        launch: Option<(&LaunchDiagnostics, bool, Duration)>,
    ) -> Result<Self, SummaryFailure> {
        let start = Instant::now();
        let proxy_injected = discovery::proxies_injected(command);
        let injection = proxy_label(proxy_injected);
        let invocation_end = start + timeout;
        let end = control
            .deadline
            .map_or(invocation_end, |deadline| deadline.min(invocation_end));
        let interrupted = || match control.check() {
            Err(SummaryError::Timeout) => {
                Some((SummaryError::Timeout, "达到当前调用预算。".into()))
            }
            Err(kind) => Some((kind, "已请求取消。".into())),
            Ok(()) if Instant::now() >= end => Some((
                SummaryError::Timeout,
                format!("单次调用达到 {} 毫秒时限。", timeout.as_millis()),
            )),
            Ok(()) => None,
        };
        let stdout_file = tempfile::NamedTempFile::new()?;
        let mut stdout = stdout_file.reopen()?;
        let mut events = Events::default();
        let mut event_reader = if launch.is_some_and(|(_, json, _)| json) {
            Some(BufReader::new(stdout_file.reopen()?))
        } else {
            None
        };
        let diagnostics = |events: &Events| {
            launch.map_or_else(String::new, |(launch, json, _)| {
                format!(
                    "\n{}\n{}",
                    launch.description,
                    events.description(json, launch)
                )
            })
        };
        let stderr_file = tempfile::NamedTempFile::new()?;
        let mut stderr = stderr_file.reopen()?;
        let mut stderr_reader = BufReader::new(stderr_file.reopen()?);
        let mut stderr_lines = OutputLines::default();
        let mut stdout_lines = OutputLines::default();
        let mut observe = |events: &mut Events, finished| {
            if let Some((launch, json, _)) = launch {
                if let Some(reader) = &mut event_reader {
                    let _ = stdout_lines
                        .read(reader, finished, |line| events.observe_json(line, start));
                }
                let _ = stderr_lines.read(&mut stderr_reader, finished, |line| {
                    events.observe_stderr(line, json, launch);
                });
            }
        };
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
                &(format!(
                    "阶段：{stage}\n退出码：未启动\n耗时：{} 毫秒\n代理变量已注入：{injection}\n{note}",
                    start.elapsed().as_millis()
                ) + &diagnostics(&events)),
            ));
        }
        let mut child = command.spawn().map_err(|error| {
            let note = format!(
                "阶段：{stage}\n退出码：未启动\n耗时：{} 毫秒\n代理变量已注入：{injection}\n无法启动子进程（{:?}）。",
                start.elapsed().as_millis(),
                error.kind()
            );
            SummaryFailure::new(SummaryError::Missing, &(note + &diagnostics(&events)))
        })?;
        let oversized = |file: &File| file.metadata().is_ok_and(|m| m.len() > STREAM_LIMIT);
        let mut plain_activity = start;
        let mut plain_bytes = (0, 0);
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
                    if !oversized(&stdout) && !oversized(&stderr) {
                        observe(&mut events, true);
                    }
                    let output = read_tail(&mut stdout, STREAM_LIMIT)?;
                    let errors = read_tail(&mut stderr, LOG_BYTES)?;
                    let response = Self {
                        status,
                        errors: launch.map_or_else(String::new, |(launch, json, _)| {
                            diagnostic_errors(&output, &errors, launch, json)
                        }),
                        stdout: output,
                        stderr: errors,
                        stage,
                        elapsed: start.elapsed(),
                        proxy_injected,
                        diagnostics: diagnostics(&events),
                        classified_error: events.classified_error,
                        disconnects: events.disconnects,
                        observed_model: events.model,
                    };
                    if oversized(&stdout) || oversized(&stderr) {
                        return Err(
                            response.failure(SummaryError::OutputTooLarge, "CLI 输出超过 4 MiB。")
                        );
                    }
                    return Ok(response);
                }
                Ok(None) => {
                    observe(&mut events, false);
                    if let Some(kind) = events.immediate_error() {
                        break (kind, "CLI 已报告终止性错误。".into());
                    }
                    if let Some((_, json, silence_timeout)) = launch {
                        let silent = if json {
                            events.silent(silence_timeout)
                        } else {
                            let lengths = (
                                stdout.metadata().map_or(0, |file| file.len()),
                                stderr.metadata().map_or(0, |file| file.len()),
                            );
                            if lengths != plain_bytes {
                                plain_bytes = lengths;
                                plain_activity = Instant::now();
                            }
                            plain_activity.elapsed() >= silence_timeout
                        };
                        if silent {
                            let observed = if json {
                                "turn.started 后无新事件"
                            } else {
                                "普通输出无新活动"
                            };
                            break (
                                SummaryError::Timeout,
                                format!("{observed}已达 {} 毫秒。", silence_timeout.as_millis()),
                            );
                        }
                    }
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
        if !oversized(&stdout) && !oversized(&stderr) {
            observe(&mut events, true);
        }
        let stdout = read_tail(&mut stdout, STREAM_LIMIT).unwrap_or_default();
        let stderr = read_tail(&mut stderr, LOG_BYTES).unwrap_or_default();
        let kind = if failure.0 == SummaryError::Timeout {
            events.immediate_error().unwrap_or(failure.0)
        } else {
            failure.0
        };
        let mut error = SummaryFailure::new(
            kind,
            &(metadata(
                stage,
                status,
                start.elapsed(),
                &failure.1,
                &stdout,
                &stderr,
                proxy_injected,
            ) + &diagnostics(&events)),
        );
        if let Some((launch, json, _)) = launch {
            error
                .detail
                .push_str(&diagnostic_errors(&stdout, &stderr, launch, json));
        }
        error.disconnects = events.disconnects;
        Err(error)
    }

    fn message(&self) -> String {
        format!("{}\n{}", self.stderr, self.stdout).to_ascii_lowercase()
    }

    pub(super) fn classify(&self) -> SummaryError {
        if self.stage == SUMMARY_STAGE {
            self.classified_error.unwrap_or(SummaryError::Execution)
        } else {
            classify_message(&self.message())
        }
    }

    pub(super) fn failure(&self, kind: SummaryError, note: &str) -> SummaryFailure {
        let mut error = SummaryFailure::new(kind, &self.metadata(note));
        error.detail.push_str(&self.errors);
        error.retry_format = kind == SummaryError::InvalidOutput && self.status.success();
        error.disconnects = self.disconnects;
        error
    }

    pub(super) fn metadata(&self, note: &str) -> String {
        metadata(
            self.stage,
            Some(self.status),
            self.elapsed,
            note,
            &self.stdout,
            &self.stderr,
            self.proxy_injected,
        ) + &self.diagnostics
    }

    pub(super) fn probe_detail(&self) -> String {
        self.metadata("") + &self.errors
    }
}

fn classify_message(message: &str) -> SummaryError {
    let message = message.to_ascii_lowercase();
    if login_error(&message) {
        SummaryError::LoggedOut
    } else if ["usage limit", "quota", "rate limit"]
        .iter()
        .any(|hint| message.contains(hint))
    {
        SummaryError::Quota
    } else if message.contains("at capacity") {
        SummaryError::Capacity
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

fn error_event(event: &serde_json::Value) -> Option<(&str, &str)> {
    let kind = event["type"].as_str()?;
    let message = match kind {
        "error" => &event["message"],
        "turn.failed" => &event["error"]["message"],
        "item.completed" if event["item"]["type"] == "error" => &event["item"]["message"],
        _ => return None,
    };
    Some((kind, message.as_str()?))
}

fn stream_disconnected(message: &str) -> bool {
    static DISCONNECT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\bstream[-_\s]+(?:was\s+)?disconnect(?:ed|ion)?\b|\bstream (?:closed|ended) before completion\b|\bdisconnect(?:ed|ion)? (?:from|in) (?:the )?(?:response )?stream\b|响应流断开").unwrap()
    });
    DISCONNECT.is_match(message)
}

fn redact_error_event(message: &str) -> String {
    static BEARER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\b(bearer[ \t]+)[a-z0-9._~+/=-]+").unwrap());
    static QUERY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://[^\s<>"'?`]+\?)[^\s<>"'#`]+"#).unwrap()
    });
    static HEX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)(?:0x)?[0-9a-f]{24,}").unwrap());
    let message = QUERY.replace_all(message, "${1}[已遮蔽]");
    let message = BEARER.replace_all(&message, "${1}[已遮蔽]");
    diagnostics::redact_credentials(&HEX.replace_all(&message, "[已遮蔽]"))
}

fn plain_error(line: &str) -> Option<&str> {
    // Normal mode writes a copy of the user input to stderr. Keep recognizable CLI errors only.
    let line = line.trim();
    let message = line
        .strip_prefix("ERROR: ")
        .or_else(|| line.strip_prefix("error: "))?;
    diagnostic_message(message).is_some().then_some(line)
}

fn diagnostic_errors(stdout: &str, stderr: &str, launch: &LaunchDiagnostics, json: bool) -> String {
    let mut detail = if json {
        stdout_detail(stdout, launch)
    } else {
        String::new()
    };
    let errors: Vec<_> = stderr
        .lines()
        .rev()
        .filter_map(plain_error)
        .take(STDOUT_DETAIL_LINES)
        .collect();
    if !errors.is_empty() {
        detail.push_str("\n\nstderr 错误（最多 5 条）");
        for line in errors.into_iter().rev() {
            detail.push('\n');
            detail.push_str(&launch.redact(line));
        }
    }
    detail
}

fn stdout_detail(stdout: &str, launch: &LaunchDiagnostics) -> String {
    let mut detail = String::from("\n\nstdout 错误事件尾部（最多 5 条）");
    let errors: Vec<_> = stdout
        .lines()
        .rev()
        .filter_map(|line| {
            let event = serde_json::from_str(line).ok()?;
            let (kind, message) = error_event(&event)?;
            Some(format!("{kind} · ERROR: {}", launch.redact(message)))
        })
        .take(STDOUT_DETAIL_LINES)
        .collect();
    if errors.is_empty() {
        detail.push_str("\n（无）");
    }
    for error in errors.into_iter().rev() {
        detail.push('\n');
        detail.push_str(&error);
    }
    detail.push_str("\n\nstdout 尾部脱敏摘要（最后 5 行）");
    let last_lines: Vec<_> = stdout.lines().rev().take(STDOUT_DETAIL_LINES).collect();
    if last_lines.is_empty() {
        detail.push_str("\n（无）");
    }
    for line in last_lines.into_iter().rev() {
        detail.push('\n');
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            detail.push_str("（非 JSON 事件）");
            continue;
        };
        if let Some((kind, message)) = error_event(&event) {
            detail.push_str(kind);
            detail.push_str(" · ");
            detail.push_str(&launch.redact(message));
        } else {
            detail.push_str(event_type(event["type"].as_str().unwrap_or_default()));
        }
    }
    detail
}

fn metadata(
    stage: &str,
    status: Option<ExitStatus>,
    elapsed: Duration,
    note: &str,
    stdout: &str,
    stderr: &str,
    proxy_injected: bool,
) -> String {
    let status = status.map_or_else(|| "未知".into(), |status| status.to_string());
    let mut metadata = format!(
        "阶段：{stage}\n退出码：{}\n耗时：{} 毫秒\n代理变量已注入：{}",
        status.strip_prefix("exit status: ").unwrap_or(&status),
        elapsed.as_millis(),
        proxy_label(proxy_injected),
    );
    if !note.is_empty() {
        metadata.push('\n');
        metadata.push_str(note);
    }
    let probe_stdout = if stage == SUMMARY_STAGE { "" } else { stdout };
    let lines = stderr
        .lines()
        .chain(probe_stdout.lines())
        .filter_map(diagnostic_line);
    for line in lines.take(12) {
        metadata.push('\n');
        metadata.push_str(&line);
    }
    metadata
}

fn proxy_label(injected: bool) -> &'static str {
    if injected { "是" } else { "否" }
}

fn read_tail(file: &mut File, limit: u64) -> io::Result<String> {
    let length = file.metadata()?.len();
    let bytes = length.min(limit);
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
    diagnostic_message(&parts[2]).map(|message| format!("{level}: {message}"))
}

fn diagnostic_message(message: &str) -> Option<&'static str> {
    if login_error(message) {
        return Some("需要 Codex 登录");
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
            return Some(label);
        }
    }
    for (hint, label) in [
        ("at capacity", "模型当前容量不足"),
        ("proxy authentication required", "代理需要认证"),
        ("proxy connect", "代理连接失败"),
        ("tunnel connection failed", "代理隧道连接失败"),
        ("connection refused", "连接被拒绝"),
        ("timed out", "网络请求超时"),
        ("dns error", "DNS 查询失败"),
        ("failed to lookup address", "DNS 查询失败"),
        ("tls handshake", "TLS 握手失败"),
        ("error sending request", "发送网络请求失败"),
        ("model_not_found", "模型不可用"),
        ("model is not supported", "模型不可用"),
        ("model does not exist", "模型不可用"),
        ("unsupported_model", "模型不可用"),
    ] {
        if message.contains(hint) {
            return Some(label);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_model_capacity_from_account_quota_and_transport_errors() {
        assert_eq!(
            classify_message("Selected model is at capacity. Please try a different model."),
            SummaryError::Capacity
        );
        assert_eq!(
            classify_message("You've hit your usage limit. Selected model is at capacity."),
            SummaryError::Quota
        );
        assert_eq!(
            classify_message("stream disconnected"),
            SummaryError::Execution
        );
    }

    #[cfg(unix)]
    #[test]
    fn kills_silent_json_and_plain_invocations_before_the_group_deadline() {
        for (json, script, expected) in [
            (
                true,
                r#"printf '%s\n' '{"type":"thread.started"}' '{"type":"turn.started"}'; exec sleep 60"#,
                "turn.started 后无新事件",
            ),
            (
                false,
                "echo 'OpenAI Codex v0.173.0' >&2; exec sleep 60",
                "普通输出无新活动",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let mut command = Command::new("/bin/sh");
            command.current_dir(directory.path()).args(["-c", script]);
            let launch = LaunchDiagnostics::capture(&mut command, "short fixture", 0, false);
            let start = Instant::now();
            let result = Invocation::run_inner(
                &mut command,
                None,
                SUMMARY_STAGE,
                Duration::from_secs(5),
                &RunControl::default(),
                Some((&launch, json, Duration::from_millis(150))),
            );
            let error = result.err().expect("the silent subprocess is killed");
            assert_eq!(error.kind, SummaryError::Timeout);
            assert!(error.detail.contains(expected), "{}", error.detail);
            assert!(start.elapsed() < Duration::from_secs(3));
        }
    }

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
