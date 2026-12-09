use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const LOG_BYTES: u64 = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SummaryError {
    #[error(
        "找不到 Codex CLI。请在终端运行 npm install -g @openai/codex，或在设置中填写 Codex CLI 的绝对路径"
    )]
    Missing,
    #[error("Codex CLI 尚未使用 ChatGPT 登录。请在终端运行 codex login 后重试")]
    LoggedOut,
    #[error("Codex 额度已用完，请稍后重试")]
    Quota,
    #[error("Codex 响应超时，请重试")]
    Timeout,
    #[error("Codex 调用失败，请查看错误详情")]
    Execution,
    #[error("Codex 纪要未通过格式校验，请重试")]
    InvalidOutput,
    #[error("单条转录记录超过纪要输入限制，请缩短发言人名称")]
    InputTooLarge,
    #[error("请先生成转录稿")]
    NoTranscript,
}

#[derive(Debug, thiserror::Error)]
#[error("{kind}")]
pub struct SummaryFailure {
    pub kind: SummaryError,
    pub detail: String,
}

impl From<SummaryError> for SummaryFailure {
    fn from(kind: SummaryError) -> Self {
        Self {
            kind,
            detail: kind.to_string(),
        }
    }
}

impl From<io::Error> for SummaryFailure {
    fn from(error: io::Error) -> Self {
        Self {
            kind: SummaryError::Execution,
            detail: redact(&error.to_string()),
        }
    }
}

#[derive(Default, Serialize)]
pub struct CodexStatus {
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct Codex {
    program: Option<PathBuf>,
    pub(super) timeout: Duration,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            program: None,
            timeout: Duration::from_secs(300),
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

    pub fn inspect(&self) -> CodexStatus {
        let mut status = CodexStatus::default();
        status.error = self
            .preflight(&mut status)
            .err()
            .map(|error| error.to_string());
        status
    }

    pub(super) fn preflight(&self, status: &mut CodexStatus) -> Result<Executable, SummaryFailure> {
        let directory = tempfile::tempdir()?;
        let mut executable = self.resolve(directory.path())?;
        status.path = Some(executable.program.clone());
        let version = |executable: &Executable| {
            let mut command = executable.command(directory.path());
            command.arg("--version");
            Invocation::run(&mut command, "检查版本", PROBE_TIMEOUT, "")
        };
        let mut response = version(&executable)?;
        // An npm shim may need node from a version manager initialized by the login shell.
        if !response.status.success() && response.stderr.contains("node") {
            executable.load_login_path(directory.path());
            response = version(&executable)?;
        }
        if !response.status.success() {
            return Err(response.failure(SummaryError::Execution, "", ""));
        }
        status.version = response
            .stdout
            .lines()
            .chain(response.stderr.lines())
            .find(|line| line.starts_with("codex-cli "))
            .map(str::to_owned);
        if status.version.is_none() {
            return Err(response.failure(SummaryError::Execution, "未返回 Codex CLI 版本。", ""));
        }
        let mut command = executable.command(directory.path());
        command.args(["login", "status"]);
        let response = Invocation::run(&mut command, "检查登录状态", PROBE_TIMEOUT, "")?;
        let message = response.message();
        if !response.status.success() || !message.contains("logged in using chatgpt") {
            let kind = if response.status.success() || login_error(&message) {
                SummaryError::LoggedOut
            } else {
                SummaryError::Execution
            };
            return Err(response.failure(kind, "", ""));
        }
        Ok(executable)
    }

    fn resolve(&self, directory: &Path) -> Result<Executable, SummaryFailure> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut bins = Vec::new();
        if let Some(home) = &home {
            bins.push(home.join(".local/bin"));
        }
        bins.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        for key in ["NPM_CONFIG_PREFIX", "npm_config_prefix"] {
            if let Some(prefix) = std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                bins.push(prefix.join("bin"));
            }
        }
        if let Some(home) = &home {
            bins.extend([".npm-global/bin", ".volta/bin"].map(|bin| home.join(bin)));
        }
        bins.extend(split_path(std::env::var_os("PATH").unwrap_or_default()));
        #[cfg(unix)]
        bins.extend(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
        let mut executable = Executable {
            program: PathBuf::new(),
            bins,
        };
        if let Some(configured) = &self.program {
            let program = match (configured.strip_prefix("~"), &home) {
                (Ok(relative), Some(home)) => home.join(relative),
                _ => configured.clone(),
            };
            if !is_executable(&program) {
                return Err(SummaryFailure {
                    kind: SummaryError::Missing,
                    detail: format!(
                        "设置中的 Codex 路径不可执行：{}\n退出码：未启动",
                        redact(&program.display().to_string())
                    ),
                });
            }
            executable.program = program;
        } else if let Some(program) = find("codex", &executable.bins) {
            executable.program = program;
        } else if let Some(program) = executable
            .npm_codex(directory)
            .or_else(|| executable.load_login_path(directory))
            .or_else(|| executable.npm_codex(directory))
        {
            executable.program = program;
        } else {
            return Err(SummaryFailure {
                kind: SummaryError::Missing,
                detail:
                    "已检查常见安装目录、npm 全局目录、应用 PATH 和登录 shell 的 command -v codex。"
                        .into(),
            });
        }
        // Resolve the displayed path without canonicalizing npm symlinks or shims.
        if let Some(bin) = executable.program.parent() {
            executable.bins.insert(0, bin.to_owned());
        }
        Ok(executable)
    }
}

pub(super) struct Executable {
    program: PathBuf,
    bins: Vec<PathBuf>,
}

impl Executable {
    pub(super) fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .current_dir(directory)
            .stdin(Stdio::null())
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_BASE_URL");
        if let Ok(path) = std::env::join_paths(&self.bins) {
            command.env("PATH", path);
        }
        command
    }

    fn npm_codex(&self, directory: &Path) -> Option<PathBuf> {
        let npm = Self {
            program: find("npm", &self.bins)?,
            bins: self.bins.clone(),
        };
        let mut command = npm.command(directory);
        command.args(["prefix", "--global"]);
        let output = Invocation::run(&mut command, "检查 npm 全局目录", PROBE_TIMEOUT, "").ok()?;
        let candidate = Path::new(output.stdout.trim()).join("bin/codex");
        (output.status.success() && is_executable(&candidate)).then_some(candidate)
    }

    fn load_login_path(&mut self, directory: &Path) -> Option<PathBuf> {
        const PATH_MARKER: &str = "__BUBO_PATH__=";
        let shell = std::env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|path| is_executable(path))
            .unwrap_or_else(|| {
                PathBuf::from(if cfg!(target_os = "macos") {
                    "/bin/zsh"
                } else {
                    "/bin/sh"
                })
            });
        let mut command = Command::new(shell);
        command.current_dir(directory).stdin(Stdio::null()).args([
            "-lc",
            r#"command -v codex; printf '\n__BUBO_PATH__=%s\n' "$PATH""#,
        ]);
        let output = Invocation::run(&mut command, "检查登录 shell", PROBE_TIMEOUT, "").ok()?;
        if let Some(path) = output
            .stdout
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(PATH_MARKER))
        {
            self.bins.extend(split_path(path.into()));
        }
        output
            .stdout
            .lines()
            .rev()
            .map(Path::new)
            .find(|path| {
                path.file_name().is_some_and(|name| name == "codex") && is_executable(path)
            })
            .map(Path::to_owned)
            .or_else(|| find("codex", &self.bins))
    }
}

fn split_path(path: OsString) -> Vec<PathBuf> {
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .collect()
}

fn find(program: &str, bins: &[PathBuf]) -> Option<PathBuf> {
    bins.iter()
        .map(|bin| bin.join(program))
        .find(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    path.metadata().is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        metadata.is_file()
    })
}

pub(super) struct Invocation {
    pub(super) status: ExitStatus,
    stdout: String,
    stderr: String,
    stage: &'static str,
    command: String,
}

impl Invocation {
    pub(super) fn run(
        command: &mut Command,
        stage: &'static str,
        timeout: Duration,
        input: &str,
    ) -> Result<Self, SummaryFailure> {
        // Callers pass only fixed arguments. Meeting contents go through stdin.
        let command_text = redact(&format!(
            "{:?} {}",
            command.get_program(),
            command
                .get_args()
                .map(|arg| format!("{arg:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        command
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|error| {
            diagnostic(
                if error.kind() == io::ErrorKind::NotFound {
                    SummaryError::Missing
                } else {
                    SummaryError::Execution
                },
                stage,
                &command_text,
                None,
                &redact(&error.to_string()),
                "",
            )
        })?;
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(25)),
                pending => {
                    #[cfg(unix)]
                    // The CLI may be launched by a node shim. Stop the whole process group.
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let status = child.wait().ok();
                    let (kind, note) = match pending {
                        Err(error) => (SummaryError::Execution, redact(&error.to_string())),
                        _ => (
                            SummaryError::Timeout,
                            format!("等待超过 {} 毫秒。", timeout.as_millis()),
                        ),
                    };
                    let stderr = tail(&mut stderr).unwrap_or_default();
                    return Err(match status {
                        Some(status) => Self {
                            status,
                            stdout: tail(&mut stdout).unwrap_or_default(),
                            stderr,
                            stage,
                            command: command_text,
                        }
                        .failure(kind, &note, input),
                        None => diagnostic(
                            kind,
                            stage,
                            &command_text,
                            None,
                            &note,
                            &redact_stderr(&stderr, input),
                        ),
                    });
                }
            }
        };
        Ok(Self {
            status,
            stdout: tail(&mut stdout)?,
            stderr: tail(&mut stderr)?,
            stage,
            command: command_text,
        })
    }

    fn error_events(&self) -> String {
        self.stdout
            .lines()
            .filter_map(|line| {
                let event = serde_json::from_str::<serde_json::Value>(line).ok()?;
                let message = match event["type"].as_str()? {
                    "error" => &event["message"],
                    "turn.failed" => &event["error"]["message"],
                    "item.completed" if event["item"]["type"] == "error" => {
                        &event["item"]["message"]
                    }
                    _ => return None,
                };
                message.as_str().map(str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn message(&self) -> String {
        if self.stage == "生成纪要" {
            return format!("{}\n{}", self.stderr, self.error_events()).to_ascii_lowercase();
        }
        format!("{}\n{}", self.stderr, self.stdout).to_ascii_lowercase()
    }

    pub(super) fn failure(&self, kind: SummaryError, note: &str, input: &str) -> SummaryFailure {
        let events = redact_stderr(&self.error_events(), input);
        let note = if events.is_empty() {
            note.to_owned()
        } else {
            format!("{note}\nCodex 错误事件：\n{events}")
        };
        diagnostic(
            kind,
            self.stage,
            &self.command,
            Some(self.status),
            &note,
            &redact_stderr(&self.stderr, input),
        )
    }
}

fn diagnostic(
    kind: SummaryError,
    stage: &str,
    command: &str,
    status: Option<ExitStatus>,
    note: &str,
    stderr: &str,
) -> SummaryFailure {
    let status = status.map_or_else(
        || "未启动".into(),
        |status| {
            status
                .code()
                .map_or_else(|| status.to_string(), |code| code.to_string())
        },
    );
    let stderr = if stderr.trim().is_empty() {
        "（空）"
    } else {
        stderr.trim()
    };
    SummaryFailure {
        kind,
        detail: format!(
            "阶段：{stage}\n命令：{command}\n退出码：{status}\n{note}\nstderr 尾部：\n{stderr}"
        ),
    }
}

fn tail(file: &mut File) -> io::Result<String> {
    let bytes = file.metadata()?.len().min(LOG_BYTES);
    file.seek(SeekFrom::End(-(bytes as i64)))?;
    let mut tail = Vec::new();
    file.take(bytes).read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail).into_owned())
}

pub(super) fn login_error(message: &str) -> bool {
    [
        "not logged in",
        "not authenticated",
        "login required",
        "sign in to codex",
        "codex login",
        "please log in",
        "please login",
        "authentication required",
        "unauthorized",
        "401",
    ]
    .iter()
    .any(|hint| message.contains(hint))
}

fn redact_stderr(stderr: &str, input: &str) -> String {
    let mut output = stderr.to_owned();
    for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
        output = output.replace(line, "[已隐藏输入]");
        // Remove source text even if the CLI reports an escaped JSON string.
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(line) {
            redact_json_strings(&mut output, &json);
        }
    }
    redact(&output)
}

fn redact_json_strings(output: &mut String, json: &serde_json::Value) {
    match json {
        serde_json::Value::String(value) if !value.is_ascii() || value.len() >= 4 => {
            *output = output.replace(value, "[已隐藏输入]");
            if let Ok(escaped) = serde_json::to_string(value) {
                *output = output.replace(&escaped[1..escaped.len() - 1], "[已隐藏输入]");
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                redact_json_strings(output, value);
            }
        }
        serde_json::Value::Object(values) => {
            for (key, value) in values {
                if key != "来源" {
                    redact_json_strings(output, value);
                }
            }
        }
        _ => {}
    }
}

fn redact(text: &str) -> String {
    let mut text: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    if let Some(home) = std::env::var_os("HOME").filter(|path| !path.is_empty() && path != "/") {
        text = text.replace(home.to_string_lossy().as_ref(), "~");
    }
    for key in ["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN"] {
        if let Ok(secret) = std::env::var(key)
            && !secret.is_empty()
        {
            text = text.replace(&secret, "[已隐藏]");
        }
    }
    static SECRETS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?ix)
        \b(?:authorization|set-cookie|cookie)\s*:\s*[^\r\n]+
        | \b(?:bearer|basic)\s+[a-z0-9+/_=-]{12,}
        | \bsk-[a-z0-9_-]+
        | \beyJ[a-z0-9_-]+\.[a-z0-9_.-]+
        | \b(?:access_token|refresh_token|api_key|password)["']?\s*[:=]\s*["']?[^\s"'&,;]+
        | (?:https?|wss?)://[^\s"'<>]+(?:@|\?)[^\s"'<>]+
    "#,
        )
        .expect("valid redaction patterns")
    });
    SECRETS.replace_all(&text, "[已隐藏凭据]").into_owned()
}
