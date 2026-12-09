use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    io::{self, BufRead, BufReader, Read},
    process::Command,
    sync::LazyLock,
    time::{Duration, Instant},
};

use super::discovery::PROXY_NAMES;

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
pub(super) struct Events {
    types: Vec<&'static str>,
    first_agent_message: Option<Duration>,
    pending: Vec<u8>,
    scanned: u64,
}

impl Events {
    pub(super) fn read(
        &mut self,
        reader: &mut BufReader<std::fs::File>,
        start: Instant,
        finished: bool,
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
            if let Ok(event) = serde_json::from_slice::<serde_json::Value>(&self.pending)
                && let Some(kind) = event["type"].as_str()
            {
                if self.types.len() < EVENT_LIMIT {
                    self.types.push(event_type(kind));
                }
                if self.first_agent_message.is_none()
                    && (kind == "agent_message"
                        || (matches!(kind, "item.started" | "item.updated" | "item.completed")
                            && event["item"]["type"] == "agent_message"))
                {
                    self.first_agent_message = Some(start.elapsed());
                }
            }
            self.pending.clear();
        }
    }

    pub(super) fn description(&self, json: bool) -> String {
        let events = if !json {
            "未启用 --json".into()
        } else if self.types.is_empty() {
            "（无）".into()
        } else {
            self.types.join(" → ")
        };
        let first = match (json, self.first_agent_message) {
            (false, _) => "不可观测（普通输出）".into(),
            (true, None) => "从未出现".into(),
            (true, Some(at)) => format!("{:.3} 秒", at.as_secs_f64()),
        };
        format!("JSON 事件（前 50 条）：{events}\n首个 agent_message：{first}")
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
            "SERVICE_TOKEN",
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
        for hidden in [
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
