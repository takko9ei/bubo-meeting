use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    io::{self, BufRead, BufReader, Read},
    process::Command,
    sync::LazyLock,
    time::{Duration, Instant},
};

use super::{SummaryError, classify_message, discovery::PROXY_NAMES, error_event, model_id};

const EVENT_LIMIT: usize = 50;

pub(super) struct LaunchDiagnostics {
    pub(super) description: String,
    redaction: Option<regex::RegexSet>,
    sensitive: Vec<String>,
}

impl LaunchDiagnostics {
    pub(super) fn capture(
        command: &mut Command,
        prompt: &str,
        transcript_chars: usize,
        prompt_in_argv: bool,
    ) -> Self {
        let mut environment: BTreeMap<_, _> = env::vars_os().collect();
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                environment.insert(key.to_owned(), value.to_owned());
            } else {
                environment.remove(key);
            }
        }
        let mut sensitive: Vec<_> = env::vars_os()
            .chain(environment.clone())
            .filter(|(key, _)| {
                let key = key.to_string_lossy().to_ascii_uppercase();
                [
                    "TOKEN",
                    "SECRET",
                    "PASSWORD",
                    "PASSWD",
                    "KEY",
                    "CREDENTIAL",
                    "AUTH",
                    "COOKIE",
                ]
                .iter()
                .any(|part| key.contains(part))
            })
            .filter_map(|(_, value)| value.into_string().ok())
            .filter(|value| !value.is_empty())
            .collect();
        sensitive.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        sensitive.dedup();
        // Keep only launch context and network settings used by the tested invocation.
        const CONTEXT: &[&str] = &[
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "TMPDIR",
            "SHELL",
            "XPC_SERVICE_NAME",
            "__CF_USER_TEXT_ENCODING",
            "CODEX_HOME",
            "LANG",
            "LC_ALL",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "NODE_EXTRA_CA_CERTS",
            "CURL_CA_BUNDLE",
            "REQUESTS_CA_BUNDLE",
        ];
        environment.retain(|key, _| {
            key.to_str()
                .is_some_and(|key| CONTEXT.contains(&key) || PROXY_NAMES.contains(&key))
        });
        environment.insert("NO_COLOR".into(), "1".into());
        // CLI errors can echo input lines. Match the original lines without copying them to reports.
        let mut fragments = Vec::new();
        for line in prompt.lines() {
            if line.trim().chars().count() >= 8 {
                fragments.push(regex::escape(line));
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                input_fragments(&value, &mut fragments);
            }
        }
        let redaction = regex::RegexSet::new(fragments).ok();
        let mut diagnostic = Self {
            description: String::new(),
            redaction,
            sensitive,
        };
        let stdin = if prompt_in_argv {
            "参数（stdin 关闭）"
        } else {
            "文件"
        };
        let mut args: Vec<OsString> = command.get_args().map(OsStr::to_owned).collect();
        if prompt_in_argv {
            *args.last_mut().expect("prompt is last argument") =
                format!("<prompt: {} bytes>", prompt.len()).into();
        }
        let options = |flags: &[&str]| {
            let entries = args
                .windows(2)
                .filter(|pair| flags.iter().any(|flag| pair[0] == *flag))
                .map(|pair| diagnostic.redact_secrets(&pair[1].to_string_lossy()))
                .collect::<Vec<_>>();
            if entries.is_empty() {
                "无".into()
            } else {
                format!("{entries:?}")
            }
        };
        let present = |flag: &str| {
            if args.iter().any(|arg| arg == flag) {
                "有"
            } else {
                "无"
            }
        };
        let location = |key: &str| {
            diagnostic.redact_secrets(
                &environment
                    .get(OsStr::new(key))
                    .map_or_else(|| "未设置".into(), |value| format!("{value:?}")),
            )
        };
        let env_keys =
            diagnostic.redact_secrets(&format!("{:?}", environment.keys().collect::<Vec<_>>()));
        let proxy_keys = PROXY_NAMES.map(|key| {
            let state = if environment.contains_key(OsStr::new(key)) {
                "有"
            } else {
                "无"
            };
            format!("{key}={state}")
        });
        let argv = std::iter::once(command.get_program())
            .chain(args.iter().map(OsString::as_os_str))
            .map(|arg| diagnostic.redact_secrets(&format!("{arg:?}")))
            .collect::<Vec<_>>()
            .join(" ");
        diagnostic.description = format!(
            "argv：{argv}\nenv 键名：{env_keys}\n代理键：{}\ncwd：{}\nHOME：{}\nCODEX_HOME：{}\nstdin：{stdin}\n--json：{}\n--output-schema：{}\n-m：{}\n-c：{}\nprompt：{} 字节\n转写文本：{transcript_chars} 字符",
            proxy_keys.join(", "),
            diagnostic.redact_secrets(&format!(
                "{:?}",
                command.get_current_dir().expect("explicit cwd")
            )),
            location("HOME"),
            location("CODEX_HOME"),
            present("--json"),
            options(&["--output-schema"]),
            options(&["-m", "--model"]),
            options(&["-c", "--config"]),
            prompt.len(),
        );
        command.env_clear().envs(environment);
        diagnostic
    }

    pub(super) fn record_model(&mut self, model: Option<&str>, provider: &str, https: bool) {
        let model = self.redact_secrets(model.unwrap_or("由 CLI 选择"));
        let provider = self.redact_secrets(provider);
        let transport = if https {
            "强制 HTTPS"
        } else {
            "provider 默认"
        };
        self.description.push_str(&format!(
            "\n生效模型：{model}\n模型提供方：{provider}\n传输设置：{transport}"
        ));
    }

    fn matches_prompt(&self, line: &str) -> bool {
        self.redaction
            .as_ref()
            .is_none_or(|pattern| pattern.is_match(line))
    }

    pub(super) fn redact(&self, message: &str) -> String {
        if self
            .redaction
            .as_ref()
            .is_none_or(|pattern| pattern.is_match(message))
        {
            return "[已遮蔽含输入内容的错误]".into();
        }
        self.redact_secrets(message)
    }

    fn redact_secrets(&self, message: &str) -> String {
        let mut safe = super::redact_error_event(message);
        for secret in &self.sensitive {
            safe = safe.replace(secret, "[已遮蔽]");
        }
        safe
    }
}

fn input_fragments(value: &serde_json::Value, patterns: &mut Vec<String>) {
    match value {
        serde_json::Value::Array(values) => {
            for value in values {
                input_fragments(value, patterns);
            }
        }
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                if matches!(key.as_str(), "内容" | "发言人" | "事项" | "负责人" | "截止")
                    && let Some(text) = value.as_str()
                    && text.trim().chars().count() >= 4
                {
                    patterns.push(regex::escape(text));
                }
                input_fragments(value, patterns);
            }
        }
        _ => {}
    }
}

#[derive(Default)]
pub(super) struct OutputLines {
    pending: Vec<u8>,
    scanned: u64,
}

impl OutputLines {
    pub(super) fn read(
        &mut self,
        reader: &mut BufReader<std::fs::File>,
        finished: bool,
        mut visit: impl FnMut(&[u8]),
    ) -> io::Result<()> {
        loop {
            let read = reader
                .by_ref()
                .take(super::STREAM_LIMIT.saturating_sub(self.scanned))
                .read_until(b'\n', &mut self.pending)?;
            self.scanned += read as u64;
            if read == 0 && (!finished || self.pending.is_empty()) {
                return Ok(());
            }
            if !self.pending.ends_with(b"\n") && !finished {
                return Ok(());
            }
            visit(&self.pending);
            self.pending.clear();
        }
    }
}

#[derive(Default)]
pub(super) struct Events {
    types: Vec<&'static str>,
    first_agent_message: Option<Duration>,
    last_event: Option<Instant>,
    turn_started: bool,
    fallback: bool,
    pub(super) classified_error: Option<SummaryError>,
    human_header: bool,
    pub(super) model: Option<String>,
    provider: Option<String>,
}

impl Events {
    fn record(&mut self, kind: &'static str) {
        if self.types.len() < EVENT_LIMIT {
            self.types.push(kind);
        }
    }

    pub(super) fn observe_json(&mut self, line: &[u8], start: Instant) {
        let Ok(event) = serde_json::from_slice::<serde_json::Value>(line) else {
            return;
        };
        let Some(kind) = event["type"].as_str() else {
            return;
        };
        self.last_event = Some(Instant::now());
        self.turn_started |= kind == "turn.started";
        self.record(event_type(kind));
        if self.first_agent_message.is_none()
            && (kind == "agent_message"
                || (matches!(kind, "item.started" | "item.updated" | "item.completed")
                    && event["item"]["type"] == "agent_message"))
        {
            self.first_agent_message = Some(start.elapsed());
        }
        if let Some((_, message)) = error_event(&event) {
            self.observe_diagnostic(message);
            self.observe_reroute(message);
        }
    }

    fn observe_reroute(&mut self, message: &str) {
        if let Some((_, target)) = message
            .strip_prefix("model rerouted: ")
            .and_then(|message| message.split_once(" -> "))
            && let Some(model) = target.split_whitespace().next().and_then(model_id)
        {
            self.model = Some(model.to_owned());
        }
    }

    pub(super) fn observe_stderr(&mut self, line: &[u8], json: bool, launch: &LaunchDiagnostics) {
        let Ok(line) = std::str::from_utf8(line) else {
            return;
        };
        let line = line.trim();
        if !json {
            if line.starts_with("OpenAI Codex v") && super::version_line(line).is_some() {
                self.human_header = true;
                self.record("CLI 启动");
            } else if line == "user" && self.human_header {
                self.human_header = false;
                self.record("已写出启动摘要");
            } else if self.human_header {
                for (prefix, observed) in [
                    ("model: ", &mut self.model),
                    ("provider: ", &mut self.provider),
                ] {
                    if let Some(value) = line.strip_prefix(prefix).and_then(model_id) {
                        *observed = Some(value.to_owned());
                    }
                }
            }
            if !launch.matches_prompt(line) {
                self.observe_reroute(line);
            }
        }
        let lower = line.to_ascii_lowercase();
        if let Some(message) = lower
            .strip_prefix("error: ")
            .or_else(|| lower.strip_prefix("warning: "))
            && !launch.matches_prompt(line)
        {
            if !json {
                self.record(if lower.starts_with("error: ") {
                    "error"
                } else {
                    "warning"
                });
            }
            self.observe_diagnostic(message);
            self.observe_reroute(message);
        }
    }

    fn observe_diagnostic(&mut self, message: &str) {
        self.fallback |= message
            .to_ascii_lowercase()
            .contains("falling back from websockets to https transport");
        let kind = classify_message(message);
        if kind != SummaryError::Execution
            && !matches!(
                self.classified_error,
                Some(SummaryError::Quota | SummaryError::LoggedOut)
            )
            && (self.classified_error != Some(SummaryError::Capacity)
                || kind != SummaryError::InvalidOutput)
        {
            self.classified_error = Some(kind);
        }
    }

    pub(super) fn immediate_error(&self) -> Option<SummaryError> {
        self.classified_error.filter(|kind| {
            matches!(
                kind,
                SummaryError::Quota | SummaryError::LoggedOut | SummaryError::Capacity
            )
        })
    }

    pub(super) fn silent(&self, timeout: Duration) -> bool {
        self.turn_started
            && self
                .last_event
                .is_some_and(|event| event.elapsed() >= timeout)
    }

    pub(super) fn description(&self, json: bool, launch: &LaunchDiagnostics) -> String {
        let events = if self.types.is_empty() {
            "（无）".into()
        } else {
            self.types.join(" → ")
        };
        let first = match (json, self.first_agent_message) {
            (false, _) => "普通输出无此事件".into(),
            (true, None) => "从未出现".into(),
            (true, Some(at)) => format!("{:.3} 秒", at.as_secs_f64()),
        };
        let format = if json { "JSON" } else { "普通输出" };
        let fallback = if self.fallback { "有" } else { "未观察到" };
        let mut description = format!(
            "{format} 事件（前 50 条）：{events}\n首个 agent_message：{first}\nWebSocket → HTTPS fallback：{fallback}"
        );
        if let Some(model) = &self.model {
            description.push_str(&format!(
                "\nCLI 报告的模型：{}",
                launch.redact_secrets(model)
            ));
        }
        if let Some(provider) = &self.provider {
            description.push_str(&format!(
                "\nCLI 报告的提供方：{}",
                launch.redact_secrets(provider)
            ));
        }
        description
    }
}

pub(super) fn event_type(kind: &str) -> &'static str {
    match kind {
        "thread.started" => "thread.started",
        "turn.started" => "turn.started",
        "turn.completed" => "turn.completed",
        "turn.failed" => "turn.failed",
        "item.started" => "item.started",
        "item.updated" => "item.updated",
        "item.completed" => "item.completed",
        "error" => "error",
        "agent_message" => "agent_message",
        _ => "（未知事件类型）",
    }
}

pub(super) fn redact_credentials(message: &str) -> String {
    static CREDENTIALS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?ix)
            (?:\b(?:sk|sess|ghp|gho|ghu|ghs|github_pat)[-_][a-z0-9_-]{8,}\b)
            | (?:\beyJ[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+\b)
        "#,
        )
        .unwrap()
    });
    static ASSIGNMENT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?ix)
            (\b(?:[a-z0-9_-]*(?:api[_-]?key|token|secret|password|passwd)|authorization|cookie)["']?\s*[:=]\s*(?:(?:bearer|basic)\s+)?)
            (?:"[^"]*"|'[^']*'|[^\s,;]+)
        "#).unwrap()
    });
    static URL_USERINFO: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^\s/@]+@").unwrap());
    let message = CREDENTIALS.replace_all(message, "[已遮蔽]");
    let message = ASSIGNMENT.replace_all(&message, "${1}[已遮蔽]");
    URL_USERINFO
        .replace_all(&message, "${1}[已遮蔽]@")
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_argv_without_meeting_text_or_environment_values() {
        let mut command = Command::new("/path with spaces/codex");
        command
            .current_dir("/working directory")
            .env("HOME", "/user home")
            .env("CODEX_HOME", "/codex home")
            .env("NODE_EXTRA_CA_CERTS", "/private/certificate.pem")
            .env("HTTPS_PROXY", "https://user:private@proxy.invalid")
            .env("SERVICE_TOKEN", "opaque_value_for_fixture")
            .env_remove("http_proxy")
            .args([
                "exec",
                "--json",
                "--output-schema",
                "schema.json",
                "-m",
                "fixture-model",
                "-c",
                "model_provider=\"openai\"",
                "--",
                "秘密会议",
            ]);
        let diagnostic = LaunchDiagnostics::capture(&mut command, "秘密会议", 4, true);
        for visible in [
            "\"/path with spaces/codex\"",
            "<prompt: 12 bytes>",
            "NODE_EXTRA_CA_CERTS",
            "HTTPS_PROXY=有",
            "http_proxy=无",
            "cwd：\"/working directory\"",
            "HOME：\"/user home\"",
            "CODEX_HOME：\"/codex home\"",
            "fixture-model",
            "model_provider",
            "stdin：参数",
            "--output-schema：[\"schema.json\"]",
            "转写文本：4 字符",
        ] {
            assert!(diagnostic.description.contains(visible), "{visible}");
        }
        assert!(command.get_envs().all(|(key, _)| key != "SERVICE_TOKEN"));
        for hidden in [
            "SERVICE_TOKEN",
            "秘密会议",
            "certificate.pem",
            "opaque_value_for_fixture",
            "proxy.invalid",
        ] {
            assert!(!diagnostic.description.contains(hidden), "{hidden}");
        }
        let error = diagnostic.redact("opaque_value_for_fixture sk-proj-abcdefghij token=plain-text https://user:secret@proxy.invalid/foo?key=secret-query request ID 46dcb555-409b-4058-90f1-5717ac239fd1");
        for hidden in [
            "opaque_value_for_fixture",
            "abcdefghij",
            "plain-text",
            "user:secret",
            "secret-query",
        ] {
            assert!(!error.contains(hidden), "{hidden}");
        }
        assert!(error.contains("46dcb555-409b-4058-90f1-5717ac239fd1"));
    }
}
