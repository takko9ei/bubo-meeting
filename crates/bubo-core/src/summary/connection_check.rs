use std::time::{Duration, Instant};

use super::{
    Cancellation, Codex, CodexStatus, Connection, ConnectionOptions, MeetingData, Prompt, Reply,
    Request, RunControl, SCHEMA, Summary, SummaryError, SummaryFailure, SummaryProfile,
    SummaryStage, chunks, read_draft,
};

const SHORT: &str = "Reply with OK only.";
const CHECK_TIMEOUT: Duration = Duration::from_secs(12 * 60);
const CALL_TIMEOUT: Duration = Duration::from_secs(65);
const PREFIX_CHARS: usize = 2000;

pub(super) struct CheckedConnection {
    pub(super) selected: Option<(ConnectionOptions, Summary)>,
    pub(super) report: String,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Change {
    Schema,
    Json,
    Stdin,
    Cwd,
    Shell,
    Model,
}

impl Change {
    const ALL: [Self; 6] = [
        Self::Schema,
        Self::Json,
        Self::Stdin,
        Self::Cwd,
        Self::Shell,
        Self::Model,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Schema => "--output-schema",
            Self::Json => "--json",
            Self::Stdin => "prompt 传递方式",
            Self::Cwd => "应用数据目录下的空 cwd",
            Self::Shell => "登录 shell 的 PATH / TLS 环境",
            Self::Model => "模型 / provider 覆盖",
        }
    }

    fn apply(self, options: &mut ConnectionOptions) {
        match self {
            Self::Schema => options.inline_schema = true,
            Self::Json => options.plain_output = !options.plain_output,
            Self::Stdin => options.prompt_argument = !options.prompt_argument,
            Self::Cwd => options.app_work_directory = true,
            Self::Shell => options.login_shell = true,
            Self::Model => options.no_model_overrides = true,
        }
    }
}

struct Checks<'a, F> {
    codex: &'a Codex,
    control: &'a RunControl<'a>,
    report: &'a mut F,
    text: String,
    count: usize,
    stopped: bool,
}

impl<F: FnMut(SummaryStage)> Checks<'_, F> {
    fn run(
        &mut self,
        label: &str,
        connection: &Connection<'_>,
        prompt: Prompt<'_>,
        validate: impl FnOnce(&Reply) -> Result<(), SummaryFailure>,
    ) -> bool {
        if self.stopped || self.control.check().is_err() {
            self.stopped = true;
            return false;
        }
        self.count += 1;
        (self.report)(SummaryStage::CheckingConnection(self.count));
        let started = Instant::now();
        let result = self.codex.invoke_summary(
            connection,
            prompt,
            self.codex.timeout.min(CALL_TIMEOUT),
            self.control,
        );
        let result = result.and_then(|reply| {
            if !reply.response.status.success() {
                return Err(reply.response.failure(reply.response.classify(), ""));
            }
            validate(&reply)?;
            self.codex.log(
                None,
                connection.environment.version.as_deref(),
                &reply.response.metadata(""),
            );
            Ok(reply.response.probe_detail())
        });
        let (outcome, detail) = match result {
            Ok(detail) => ("成功", detail),
            Err(error) => {
                self.stopped = matches!(
                    error.kind,
                    SummaryError::Quota
                        | SummaryError::LoggedOut
                        | SummaryError::Cancelled
                        | SummaryError::Missing
                );
                self.codex.log_failure(
                    error.kind,
                    connection.environment.version.as_deref(),
                    &error.log_detail,
                );
                ("失败", error.detail)
            }
        };
        self.text.push_str(&format!(
            "\n\n{}. {label} · {outcome} · {} 毫秒\n{detail}",
            self.count,
            started.elapsed().as_millis(),
        ));
        outcome == "成功"
    }

    fn full(
        &mut self,
        label: &str,
        connection: &Connection<'_>,
        request: &Request,
        same_schema_text: bool,
    ) -> bool {
        let text = request.prompt(connection.options.inline_schema || same_schema_text);
        self.run(
            label,
            connection,
            Prompt {
                text: &text,
                schema: (!connection.options.inline_schema).then_some(SCHEMA),
                transcript_chars: request.transcript_chars,
            },
            |reply| read_draft(reply).map(|_| ()),
        )
    }
}

fn short_reply(reply: &Reply) -> Result<(), SummaryFailure> {
    if reply
        .read(1024)
        .is_ok_and(|bytes| bytes.trim_ascii() == b"OK")
    {
        Ok(())
    } else {
        Err(reply
            .response
            .failure(SummaryError::InvalidOutput, "短自检未收到预期的 OK。"))
    }
}

fn prefix_transcript_chars(prefix: &str) -> usize {
    prefix
        .lines()
        .filter(|line| line.starts_with(r#"{"来源":"转录","#))
        .filter_map(|line| line.split_once(r#""内容":"#).map(|(_, field)| field))
        .filter_map(|field| {
            if let Some(complete) = field.strip_suffix('}')
                && let Ok(text) = serde_json::from_str::<String>(complete)
            {
                return Some(text);
            }
            if !field.starts_with('"') {
                return None;
            }
            // The prefix can stop inside a JSON escape or just before the closing quote.
            std::iter::once(field.len())
                .chain(field.char_indices().rev().take(6).map(|(index, _)| index))
                .find_map(|end| {
                    serde_json::from_str::<String>(&format!("{}\"", &field[..end])).ok()
                })
        })
        .map(|text| text.chars().count())
        .sum()
}

impl Codex {
    pub(super) fn check_connection(
        &self,
        sample: &MeetingData,
        mut report: impl FnMut(SummaryStage),
    ) -> CodexStatus {
        let cancel = Cancellation::default();
        let control = RunControl::new(self.timeout, &cancel);
        let mut status = CodexStatus::default();
        report(SummaryStage::Preflight);
        let result = self
            .preflight(&mut status, true, &control)
            .and_then(|environment| {
                let profile = status.summary_profile.unwrap_or_default();
                let options = status.connection_options;
                let shell = if options.login_shell {
                    self.capture_shell(&environment, &control)
                } else {
                    None
                };
                let connection = Connection {
                    environment: &environment,
                    profile,
                    options,
                    shell: shell.as_ref(),
                };
                let request = Request::for_chunk(chunks(sample, &control)?.remove(0));
                let checked =
                    self.diagnose(sample, &connection, &request, &cancel, &mut report, false);
                status.connection_report = Some(checked.report);
                if let Some((options, _)) = checked.selected {
                    self.save_summary_profile(&environment, profile, options, &mut status)?;
                    Ok(())
                } else {
                    Err(SummaryError::Execution.into())
                }
            });
        if let Err(error) = result {
            self.log_failure(error.kind, status.version.as_deref(), &error.log_detail);
            status.error_code = Some(error.kind.code());
            status.error = Some(error.to_string());
            if status.connection_report.is_none() {
                status.error_detail = Some(error.detail);
            }
        }
        status
    }

    pub(super) fn diagnose(
        &self,
        data: &MeetingData,
        baseline: &Connection<'_>,
        request: &Request,
        cancel: &Cancellation,
        report: &mut impl FnMut(SummaryStage),
        failed_formal: bool,
    ) -> CheckedConnection {
        let control = RunControl::new(CHECK_TIMEOUT, cancel);
        let mut checks = Checks {
            codex: self,
            control: &control,
            report,
            text: "Codex 连接自检".into(),
            count: 0,
            stopped: false,
        };
        let short_options = ConnectionOptions {
            app_work_directory: baseline.options.app_work_directory,
            login_shell: baseline.options.login_shell,
            // Keep the input and output modes being diagnosed, without model/provider overrides.
            prompt_argument: baseline.options.prompt_argument,
            ..ConnectionOptions::default()
        };
        let short = Connection {
            profile: SummaryProfile::Minimal,
            options: short_options,
            ..*baseline
        };
        let short_prompt = || Prompt {
            text: SHORT,
            schema: None,
            transcript_chars: 0,
        };
        let short_ok = checks.run("短 prompt", &short, short_prompt(), short_reply);
        let mut preferred = Vec::new();
        if short_ok && failed_formal {
            let full = request.prompt(baseline.options.inline_schema);
            let end = full
                .char_indices()
                .nth(PREFIX_CHARS)
                .map_or(full.len(), |(index, _)| index);
            let prefix = &full[..end];
            let success = checks.run(
                "正式 prompt 前 2000 字符",
                &short,
                Prompt {
                    text: prefix,
                    schema: None,
                    transcript_chars: prefix_transcript_chars(prefix),
                },
                |reply| {
                    if reply.read(super::RESPONSE_BYTES).is_ok_and(|bytes| {
                        !bytes.trim_ascii().is_empty()
                            && bytes.len() as u64 <= super::RESPONSE_BYTES
                    }) {
                        Ok(())
                    } else {
                        Err(reply.response.failure(
                            SummaryError::InvalidOutput,
                            "截断提示没有生成可读取的最终消息。",
                        ))
                    }
                },
            );
            checks.text.push_str(if success {
                "\n短提示和截断提示均返回成功；完整输入、schema 或组合差异仍需对照。"
            } else {
                "\n短提示成功，截断提示失败；规模或内容可能相关，尚无法区分。"
            });
        } else if !short_ok {
            for (change, label) in [
                (Change::Json, "短 prompt · 仅去掉 --json"),
                (Change::Stdin, "短 prompt · 仅切换 stdin / 参数"),
            ] {
                let mut options = short.options;
                change.apply(&mut options);
                let variant = Connection { options, ..short };
                if checks.run(label, &variant, short_prompt(), short_reply) {
                    preferred.push(change);
                }
            }
        }

        let captured_shell = if checks.stopped || baseline.shell.is_some() {
            None
        } else {
            self.capture_shell(baseline.environment, &control)
        };
        let shell = captured_shell.as_ref().or(baseline.shell);
        let baseline = Connection { shell, ..*baseline };
        let mut outcome = [(Change::Schema, "待测"); 6];
        let mut changes = Vec::new();
        for (result, change) in outcome.iter_mut().zip(Change::ALL) {
            let available = match change {
                Change::Schema => !baseline.options.inline_schema,
                Change::Cwd => {
                    !baseline.options.app_work_directory && self.has_app_work_directory()
                }
                Change::Shell => !baseline.options.login_shell && shell.is_some(),
                Change::Model => {
                    !baseline.options.no_model_overrides && baseline.profile.overrides_model()
                }
                Change::Json | Change::Stdin => true,
            };
            *result = (
                change,
                if available {
                    "待测"
                } else if change == Change::Model {
                    "当前 argv 无模型 / provider 覆盖"
                } else if change == Change::Shell && shell.is_none() {
                    "登录 shell 未返回可用的不同 PATH / TLS 设置"
                } else {
                    "当前已启用或不可用"
                },
            );
            if available {
                changes.push(change);
            }
        }
        // A short-prompt result only determines trial order. Persist only after a full draft
        // and the normal summary/citation path succeed.
        changes.sort_by_key(|change| !preferred.contains(change));
        let mut selected = None;
        let verify = |checks: &mut Checks<'_, _>, options: ConnectionOptions| {
            if checks.control.check().is_err() {
                return None;
            }
            let connection = Connection {
                options,
                ..baseline
            };
            let result =
                self.generate_for_connection(data, &connection, &control, checks.report, &mut None);
            match result {
                Ok(summary)
                    if failed_formal
                        || summary.overview.iter().any(|item| {
                            !item.text.trim().is_empty()
                                && item.citations.iter().any(|citation| citation.verified)
                        }) =>
                {
                    Some((options, summary))
                }
                Ok(_) => {
                    checks
                        .text
                        .push_str("\n完整纪要验证失败：公开样本没有可核实的概要引用。");
                    None
                }
                Err(error) => {
                    checks
                        .text
                        .push_str(&format!("\n完整纪要验证失败\n{}", error.detail));
                    checks.stopped = matches!(
                        error.kind,
                        SummaryError::Quota | SummaryError::LoggedOut | SummaryError::Cancelled
                    );
                    None
                }
            }
        };
        if checks.full("完整 prompt · 原连接对照", &baseline, request, false) {
            selected = verify(&mut checks, baseline.options);
            checks
                .text
                .push_str("\n原连接对照已成功，未观察到可归因于候选差异的失败。");
        }

        for &change in &changes {
            if selected.is_some() || checks.stopped || control.check().is_err() {
                break;
            }
            let mut options = baseline.options;
            change.apply(&mut options);
            let variant = Connection {
                options,
                ..baseline
            };
            let schema_control = change == Change::Schema
                && checks.full(
                    "schema 对照 · 保留 --output-schema，正文也内嵌相同要求",
                    &baseline,
                    request,
                    true,
                );
            let label = format!("完整 prompt · 仅改变 {}", change.label());
            if checks.full(&label, &variant, request, false) {
                let result = if schema_control {
                    "内嵌要求的两组均成功，不能归因于该选项"
                } else {
                    "单项对照成功，原连接对照失败"
                };
                outcome
                    .iter_mut()
                    .find(|entry| entry.0 == change)
                    .unwrap()
                    .1 = result;
                let options = if schema_control {
                    baseline.options
                } else {
                    options
                };
                selected = verify(&mut checks, options);
            } else if !checks.stopped && control.check().is_ok() {
                outcome
                    .iter_mut()
                    .find(|entry| entry.0 == change)
                    .unwrap()
                    .1 = "单项调整未恢复";
            }
        }

        if selected.is_none() && changes.len() > 1 && !checks.stopped && control.check().is_ok() {
            let configured = |changes: &[Change]| {
                let mut options = baseline.options;
                for change in changes {
                    change.apply(&mut options);
                }
                Connection {
                    options,
                    ..baseline
                }
            };
            let middle = changes.len().div_ceil(2);
            let (left, right) = changes.split_at(middle);
            let transport = [Change::Json, Change::Stdin];
            let plans = [
                preferred.as_slice(),
                transport.as_slice(),
                changes.as_slice(),
                left,
                right,
            ];
            let mut tried = Vec::new();
            let working = plans.into_iter().find(|plan| {
                if plan.len() < 2 || tried.contains(plan) {
                    return false;
                }
                tried.push(*plan);
                checks.full("完整 prompt · 合并候选", &configured(plan), request, false)
            });
            if let Some(working) = working {
                let mut active = working.to_vec();
                // Drop halves first, then individual changes, keeping a successful combination.
                let mut width = active.len().div_ceil(2);
                while width > 0 && active.len() > 1 && !checks.stopped && control.check().is_ok() {
                    let mut offset = 0;
                    while offset < active.len() && !checks.stopped && control.check().is_ok() {
                        let remaining: Vec<_> = active
                            .iter()
                            .copied()
                            .enumerate()
                            .filter(|(index, _)| !(offset..offset + width).contains(index))
                            .map(|(_, change)| change)
                            .collect();
                        if !remaining.is_empty()
                            && checks.full(
                                "完整 prompt · 缩小候选组合",
                                &configured(&remaining),
                                request,
                                false,
                            )
                        {
                            active = remaining;
                        } else {
                            offset += width;
                        }
                    }
                    width /= 2;
                }
                selected = verify(&mut checks, configured(&active).options);
                if selected.is_some() {
                    for (change, result) in &mut outcome {
                        if active.contains(change) {
                            *result = "通过完整纪要验证的组合包含此项；单项因果未确定";
                        }
                    }
                }
            }
        }
        checks.text.push_str("\n\n候选差异结论");
        for (change, result) in outcome {
            checks
                .text
                .push_str(&format!("\n- {}：{result}", change.label()));
        }
        if let Some((options, _)) = &selected {
            checks
                .text
                .push_str(&format!("\n完整纪要及引用检查通过。连接选项：{options:?}"));
        } else if control.check().is_err() {
            checks
                .text
                .push_str("\n自检达到总时限或已取消。未保存新的连接配置。");
        } else {
            checks
                .text
                .push_str("\n没有通过完整纪要验证的组合。未保存新的连接配置。");
        }
        self.log(
            None,
            baseline.environment.version.as_deref(),
            checks
                .text
                .split_once("\n\n候选差异结论")
                .map_or("自检已完成", |(_, conclusions)| conclusions),
        );
        if cancel.check().is_ok()
            && let Err(error) = self.save_connection_report(baseline.environment, &checks.text)
        {
            checks
                .text
                .push_str(&format!("\n自检报告保存失败。{}", error.detail));
        }
        CheckedConnection {
            selected,
            report: checks.text,
        }
    }
}
