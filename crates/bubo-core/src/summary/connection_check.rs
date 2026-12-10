use std::time::Duration;

use super::{
    AttemptTrace, Cancellation, Codex, CodexStatus, MeetingData, RunControl, SummaryStage,
};

const CHECK_TIMEOUT: Duration = Duration::from_secs(120);

impl Codex {
    pub(super) fn check_connection(
        &self,
        sample: &MeetingData,
        mut progress: impl FnMut(SummaryStage),
    ) -> CodexStatus {
        let cancel = Cancellation::default();
        let control = RunControl::new(self.timeout.min(CHECK_TIMEOUT), &cancel);
        let mut status = CodexStatus::default();
        progress(SummaryStage::Preflight);
        let result = self.preflight(&mut status, true, &control).and_then(|environment| {
            let connection = self.primary_connection(&environment);
            progress(SummaryStage::CheckingConnection(1));
            let mut trace = AttemptTrace::default();
            let result = self.generate_for_connection(
                sample, &connection, &control, &mut progress, Some(&mut trace),
            );
            let outcome = match &result {
                Ok(_) => "完整纪要及引用检查通过。",
                Err(_) => "完整纪要验证失败。",
            };
            let mut report = format!(
                "Codex 连接自检（合成样本）\n实际路径：{:?}\n版本（--version）：{}\n请在终端执行 which codex 对照路径。\n模型：{} · 提供方：openai\n{}{}",
                environment.path,
                environment.version.as_deref().unwrap_or("未知"),
                connection.model,
                outcome,
                trace.details
            );
            if let Err(error) = &result
                && !trace.details.contains(&error.detail)
            {
                report.push_str("\n");
                report.push_str(&error.detail);
            }
            if self.save_connection_report(&environment, &report).is_err() {
                report.push_str("\n本地保存自检报告失败。");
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
}
