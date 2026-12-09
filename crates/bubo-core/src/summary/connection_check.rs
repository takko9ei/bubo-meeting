use std::time::{Duration, Instant};

use super::{
    AttemptTrace, Cancellation, Codex, CodexStatus, Connection, MeetingData, Prompt, Reply,
    RunControl, SCHEMA, Summary, SummaryError, SummaryFailure, SummaryStage, read_draft,
};
use crate::codex::{ConnectionOptions, FALLBACK_MODELS};

const SHORT_DRAFT: &str = r#"连接自检。仅返回这个 JSON 对象：
{"title":"连接测试","概要":{"内容":"连接测试","时间戳":[]},"议题":[],"观点":[],"结论":[],"待办":[],"未决问题":[]}"#;
const MODEL_PROBE: &str = "Reply with OK only.";
const CHECK_TIMEOUT: Duration = Duration::from_secs(12 * 60);
const GROUP_TIMEOUT: Duration = Duration::from_secs(65);
const MODEL_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct ModelHealth {
    capacity: bool,
    disconnects: usize,
    repeated_disconnect: bool,
}

impl ModelHealth {
    fn observe(&mut self, error: Option<&SummaryFailure>) {
        self.capacity |= error.is_some_and(|error| error.kind == SummaryError::Capacity);
        self.disconnects = error
            .filter(|error| error.disconnects > 0)
            .map_or(0, |error| {
                self.disconnects.saturating_add(error.disconnects)
            });
        self.repeated_disconnect |= self.disconnects >= 2;
    }

    fn should_fallback(&self) -> bool {
        self.capacity || self.repeated_disconnect
    }
}

struct Checks<'a, F> {
    codex: &'a Codex,
    control: &'a RunControl<'a>,
    data: &'a MeetingData,
    progress: &'a mut F,
    text: String,
    count: usize,
    terminal: Option<SummaryFailure>,
}

impl<F: FnMut(SummaryStage)> Checks<'_, F> {
    fn ready(&self) -> bool {
        self.terminal.is_none() && self.control.check().is_ok()
    }

    fn run<T>(
        &mut self,
        connection: &Connection<'_>,
        prompt: Prompt<'_>,
        timeout: Duration,
        control: &RunControl<'_>,
        trace: &mut AttemptTrace,
        validate: impl FnOnce(&Reply) -> Result<T, SummaryFailure>,
    ) -> Result<T, SummaryFailure> {
        let reply = self
            .codex
            .invoke_summary(connection, prompt, timeout, control);
        match reply {
            Ok(reply) => {
                let result = if reply.response.status.success() {
                    validate(&reply)
                } else {
                    Err(reply.response.failure(reply.response.classify(), ""))
                };
                self.codex
                    .record_attempt(connection, &result, Some(&reply), Some(trace));
                result
            }
            Err(error) => {
                let result = Err(error);
                self.codex
                    .record_attempt(connection, &result, None, Some(trace));
                result
            }
        }
    }

    fn group(
        &mut self,
        label: &str,
        connection: Connection<'_>,
        fallback: bool,
        health: &mut ModelHealth,
    ) -> Option<Summary> {
        if !self.ready() {
            return None;
        }
        self.count += 1;
        (self.progress)(SummaryStage::CheckingConnection(self.count));
        let started = Instant::now();
        let control = self.control.capped(GROUP_TIMEOUT);
        let mut trace = AttemptTrace::default();
        let mut short = if fallback {
            MODEL_PROBE.into()
        } else {
            SHORT_DRAFT.to_owned()
        };
        if !fallback && connection.options.inline_schema {
            short.push_str("\nJSON Schema:\n");
            short.push_str(SCHEMA);
        }
        let timeout = if fallback {
            MODEL_PROBE_TIMEOUT
        } else {
            GROUP_TIMEOUT
        };
        let probe = self.run(
            &connection,
            Prompt {
                text: &short,
                schema: (!fallback && !connection.options.inline_schema).then_some(SCHEMA),
                transcript_chars: 0,
            },
            timeout,
            &control,
            &mut trace,
            |reply| {
                if fallback {
                    if let Some(observed) = &reply.response.observed_model
                        && Some(observed.as_str()) != connection.model
                    {
                        return Err(reply.response.failure(
                            SummaryError::Execution,
                            "CLI 将备选模型探针转发到其他模型。",
                        ));
                    }
                    if reply
                        .read(1024)
                        .is_ok_and(|bytes| bytes.trim_ascii() == b"OK")
                    {
                        return Ok(());
                    }
                    return Err(reply
                        .response
                        .failure(SummaryError::InvalidOutput, "备选模型探针未返回 OK。"));
                }
                read_draft(reply).map(|_| ())
            },
        );

        let result = match probe {
            Ok(()) => {
                trace.details.push_str("\n短探针成功，验证完整纪要及引用。");
                self.codex
                    .generate_for_connection(
                        self.data,
                        &connection,
                        &control,
                        self.progress,
                        Some(&mut trace),
                    )
                    .and_then(|summary| {
                        if summary.overview.iter().any(|item| {
                            !item.text.trim().is_empty()
                                && item.citations.iter().any(|citation| citation.verified)
                        }) {
                            Ok(summary)
                        } else {
                            Err(SummaryFailure::new(
                                SummaryError::InvalidOutput,
                                "完整纪要验证失败：概要没有可核实的引用。",
                            ))
                        }
                    })
            }
            Err(error) => {
                if fallback {
                    trace.details.push_str("\n备选模型探针失败，跳过完整输入。");
                }
                Err(error)
            }
        };

        if !fallback {
            health.observe(result.as_ref().err());
        }
        let outcome = match &result {
            Ok(_) => "成功",
            Err(_) => "失败",
        };
        self.text.push_str(&format!(
            "\n\n{}. {label} · {outcome} · {} 毫秒{}",
            self.count,
            started.elapsed().as_millis(),
            trace.details,
        ));
        match result {
            Ok(mut summary) => {
                if fallback {
                    summary.codex_fallback_model = trace
                        .observed_model
                        .or_else(|| connection.model.map(str::to_owned));
                }
                Some(summary)
            }
            Err(error) => {
                if !trace.details.contains(&error.detail) {
                    self.text.push_str(&format!("\n{}", error.detail));
                }
                if matches!(
                    error.kind,
                    SummaryError::Quota
                        | SummaryError::LoggedOut
                        | SummaryError::Cancelled
                        | SummaryError::Missing
                ) {
                    self.terminal = Some(error);
                }
                None
            }
        }
    }
}

impl Codex {
    pub(super) fn check_connection(
        &self,
        sample: &MeetingData,
        mut progress: impl FnMut(SummaryStage),
    ) -> CodexStatus {
        let cancel = Cancellation::default();
        let control = RunControl::new(CHECK_TIMEOUT, &cancel);
        let mut status = CodexStatus::default();
        progress(SummaryStage::Preflight);
        let result =
            self.preflight(&mut status, true, &control)
                .and_then(|(environment, config)| {
                    let shell = if status.connection_options.login_shell {
                        self.capture_shell(&environment, &control)
                    } else {
                        None
                    };
                    let connection =
                        self.primary_connection(&environment, &status, &config, shell.as_ref());
                    let (result, report) =
                        self.diagnose(sample, connection, &control, &mut progress, None);
                    if let Ok(summary) = &result {
                        status
                            .fallback_model
                            .clone_from(&summary.codex_fallback_model);
                        self.read_summary_profile(&environment, &config, &mut status);
                    }
                    status.connection_report = Some(report);
                    result
                });
        if let Err(error) = result {
            self.log_failure(error.kind, status.version.as_deref(), &error.log_detail);
            status.error_code = Some(error.kind.code());
            status.error = Some(error.to_string());
            if status.connection_report.is_none() {
                status.error_detail = Some(format!(
                    "{}\n请在终端执行 which codex 对照路径。",
                    error.detail
                ));
            }
        }
        status
    }

    pub(super) fn diagnose(
        &self,
        data: &MeetingData,
        baseline: Connection<'_>,
        control: &RunControl<'_>,
        progress: &mut impl FnMut(SummaryStage),
        formal: Option<(&SummaryFailure, &AttemptTrace)>,
    ) -> (Result<Summary, SummaryFailure>, String) {
        let (primary, provider) = baseline.effective_model();
        let https_available = baseline.config.can_force_https(provider);
        let mut checks = Checks {
            codex: self,
            control,
            data,
            progress,
            text: format!(
                "Codex 连接自检\n实际路径：{:?}\n版本（--version）：{}\n请在终端执行 which codex 对照路径。\n首选模型：{} · 提供方：{provider}",
                baseline.environment.path,
                baseline.environment.version.as_deref().unwrap_or("未知"),
                primary.unwrap_or("由 CLI 选择"),
            ),
            count: 0,
            terminal: None,
        };
        if !https_available {
            checks.text.push_str("\nCodex 0.173.0 的内置 OpenAI 提供方没有强制 HTTPS 开关。当前提供方无适用的 HTTPS 对照，使用 45 秒静默检测。");
        }
        let mut health = ModelHealth::default();
        if let Some((error, trace)) = formal {
            health.observe(Some(error));
            checks
                .text
                .push_str(&format!("\n\n正式生成首组失败{}", trace.details));
        }

        let selected = (|| {
            let variants = [
                ("同 argv 短 prompt", baseline),
                (
                    "去掉 --output-schema，内嵌 schema",
                    Connection {
                        options: ConnectionOptions {
                            inline_schema: true,
                            ..baseline.options
                        },
                        ..baseline
                    },
                ),
                (
                    "去掉 --json，读取最终消息文件",
                    Connection {
                        options: ConnectionOptions {
                            plain_output: true,
                            ..baseline.options
                        },
                        ..baseline
                    },
                ),
            ];
            for (index, (label, connection)) in variants.into_iter().enumerate() {
                if (index == 0 || connection.options != baseline.options)
                    && let Some(summary) = checks.group(label, connection, false, &mut health)
                {
                    return Some((connection, summary));
                }
            }
            if checks.ready() {
                if baseline.model.is_some() {
                    checks
                        .text
                        .push_str("\n\n备选模型：已指定模型，保留该选择。");
                } else if health.should_fallback() {
                    for &model in FALLBACK_MODELS
                        .iter()
                        .filter(|model| Some(**model) != primary)
                    {
                        let connection = Connection {
                            model: Some(model),
                            ..baseline
                        };
                        if let Some(summary) = checks.group(
                            &format!("备选模型 {model}"),
                            connection,
                            true,
                            &mut health,
                        ) {
                            return Some((connection, summary));
                        }
                        if !checks.ready() {
                            break;
                        }
                    }
                } else {
                    checks
                        .text
                        .push_str("\n\n备选模型：本次未观察到容量不足或连续断流。");
                }
            }
            let options = baseline.options;
            let later = [
                (
                    if options.force_https {
                        "恢复 provider 默认传输"
                    } else {
                        "强制 HTTPS"
                    },
                    https_available,
                    ConnectionOptions {
                        force_https: !options.force_https,
                        ..options
                    },
                ),
                (
                    "prompt 改为位置参数",
                    true,
                    ConnectionOptions {
                        prompt_argument: true,
                        ..options
                    },
                ),
                (
                    "cwd 改为应用数据目录下的空目录",
                    self.has_app_work_directory(),
                    ConnectionOptions {
                        app_work_directory: true,
                        ..options
                    },
                ),
            ];
            for (label, enabled, options) in later {
                if enabled && options != baseline.options {
                    let connection = Connection {
                        options,
                        ..baseline
                    };
                    if let Some(summary) = checks.group(label, connection, false, &mut health) {
                        return Some((connection, summary));
                    }
                }
            }
            None
        })();

        let result = if let Some((connection, summary)) = selected {
            checks.text.push_str("\n\n完整纪要及引用检查通过。");
            if let Some(model) = &summary.codex_fallback_model {
                checks
                    .text
                    .push_str(&format!("\n实际使用的备选模型：{model}"));
                Ok(summary)
            } else {
                self.save_summary_profile(&connection).map(|()| summary)
            }
        } else {
            checks.text.push_str("\n\n没有通过完整纪要验证的组合。");
            Err(checks
                .terminal
                .take()
                .or_else(|| control.check().err().map(SummaryFailure::from))
                .unwrap_or_else(|| {
                    if health.capacity {
                        SummaryError::Capacity.into()
                    } else {
                        SummaryError::Execution.into()
                    }
                }))
        };
        let fallback = result
            .as_ref()
            .ok()
            .and_then(|summary| summary.codex_fallback_model.as_deref());
        if let Err(error) =
            self.save_connection_report(baseline.environment, &checks.text, fallback)
        {
            checks
                .text
                .push_str(&format!("\n本地保存自检报告失败。\n{}", error.detail));
        }
        (result, checks.text)
    }
}
