use std::{
    fs::{self, File},
    io::{self, Read},
    path::PathBuf,
    process::Command,
    time::Duration,
};

use super::{
    Codex, ConnectionOptions, Environment, Invocation, LaunchDiagnostics, RunControl,
    SummaryFailure, SummaryProfile, discovery::ShellRuntime,
};

pub(super) const ANSWER_FILE: &str = "answer.json";
const SCHEMA_FILE: &str = "schema.json";

pub(crate) struct Connection<'a> {
    pub(crate) environment: &'a Environment,
    pub(crate) profile: SummaryProfile,
    pub(crate) options: ConnectionOptions,
    pub(crate) shell: Option<&'a ShellRuntime>,
}

pub(crate) struct Prompt<'a> {
    pub(crate) text: &'a str,
    pub(crate) schema: Option<&'a str>,
    pub(crate) transcript_chars: usize,
}

pub(crate) struct Reply {
    pub(crate) response: Invocation,
    directory: tempfile::TempDir,
}

impl Reply {
    pub(crate) fn read(&self, limit: u64) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        File::open(self.directory.path().join(ANSWER_FILE))?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

impl Codex {
    pub(crate) fn capture_shell(
        &self,
        environment: &Environment,
        control: &RunControl<'_>,
    ) -> Option<ShellRuntime> {
        let directory = tempfile::tempdir().ok()?;
        ShellRuntime::capture(environment, directory.path(), control)
    }

    pub(crate) fn has_app_work_directory(&self) -> bool {
        self.storage.is_some()
    }

    pub(crate) fn invoke_summary(
        &self,
        connection: &Connection<'_>,
        prompt: Prompt<'_>,
        timeout: Duration,
        control: &RunControl<'_>,
    ) -> Result<Reply, SummaryFailure> {
        let directory = tempfile::tempdir()?;
        let path = directory.path();
        let work = if let Some(root) = self
            .storage
            .as_ref()
            .filter(|_| connection.options.app_work_directory)
        {
            let root = root.join("codex-work");
            fs::create_dir_all(&root)?;
            Some(tempfile::tempdir_in(root)?)
        } else {
            None
        };
        let file_arg = |name: &str| {
            if work.is_some() {
                path.join(name)
            } else {
                PathBuf::from(name)
            }
        };
        let mut command = connection
            .environment
            .command(work.as_ref().map_or(path, |work| work.path()));
        if let Some(shell) = connection.shell.filter(|_| connection.options.login_shell) {
            shell.apply(&mut command);
        }
        let options = connection.options;
        options.apply_profile(connection.profile, &mut command);
        if !options.plain_output {
            command.arg("--json");
        }
        if let Some(schema) = prompt.schema {
            fs::write(path.join(SCHEMA_FILE), schema)?;
            command.arg("--output-schema").arg(file_arg(SCHEMA_FILE));
        }
        // The CLI writes the final message independently of its stdout mode.
        command
            .arg("--output-last-message")
            .arg(file_arg(ANSWER_FILE));
        let input = setup_input(&mut command, path, options.prompt_argument, prompt.text)?;
        let launch = LaunchDiagnostics::capture(
            &mut command,
            prompt.text,
            prompt.transcript_chars,
            input.is_none(),
        );
        let mut result = Invocation::run_inner(
            &mut command,
            input,
            Invocation::SUMMARY_STAGE,
            timeout,
            control,
            Some((&launch, !options.plain_output)),
        );
        if let Err(error) = &mut result {
            if fs::metadata(path.join(ANSWER_FILE)).is_ok_and(|file| file.len() > 0) {
                error.retry_connection = false;
            }
            self.log_failure(
                error.kind,
                connection.environment.version.as_deref(),
                &error.log_detail,
            );
        }
        Ok(Reply {
            response: result?,
            directory,
        })
    }
}

fn setup_input(
    command: &mut Command,
    directory: &std::path::Path,
    argument: bool,
    text: &str,
) -> io::Result<Option<File>> {
    // A positional argument cannot represent NUL and Linux limits each argument to 128 KiB.
    // Production chunks stay below that limit. Preserve byte-for-byte input for other callers.
    if argument && !text.contains('\0') && text.len() < 96 * 1024 && text != "-" {
        command.arg("--").arg(text);
        Ok(None)
    } else {
        command.arg("-");
        let input = directory.join("input.txt");
        fs::write(&input, text)?;
        File::open(input).map(Some)
    }
}
