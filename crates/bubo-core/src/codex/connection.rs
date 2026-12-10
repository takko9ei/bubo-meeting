use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use super::{
    Codex, Environment, Invocation, LaunchDiagnostics, RunControl, SummaryError, SummaryFailure,
};

const ANSWER_FILE: &str = "answer.json";
static SUMMARY_ARGS: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("summary-args.json"))
        .expect("valid bundled Codex summary arguments")
});

pub(super) fn default_model() -> &'static str {
    SUMMARY_ARGS
        .windows(2)
        .find(|pair| pair[0] == "-m")
        .map(|pair| pair[1].as_str())
        .expect("bundled Codex arguments specify a model")
}

pub(crate) struct Connection<'a> {
    pub(crate) environment: &'a Environment,
    pub(crate) model: &'a str,
}

pub(crate) struct Prompt<'a> {
    pub(crate) text: &'a str,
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
    pub(crate) fn primary_connection<'a>(&'a self, environment: &'a Environment) -> Connection<'a> {
        Connection {
            environment,
            model: self.effective_model(),
        }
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
        if has_external_instructions(path)? {
            return Err(SummaryFailure::new(
                SummaryError::Execution,
                "检测到 Codex 用户或工作目录说明文件。为避免将其中的内容发往云端，纪要请求未发送。",
            ));
        }

        let mut command = connection.environment.command(path);
        let mut args = SUMMARY_ARGS.iter();
        while let Some(arg) = args.next() {
            command.arg(arg);
            if arg == "-m" {
                args.next();
                command.arg(connection.model);
            }
        }
        let input = path.join("input.txt");
        fs::write(&input, prompt.text)?;
        let mut launch =
            LaunchDiagnostics::capture(&mut command, prompt.text, prompt.transcript_chars, false);
        launch.record_model(Some(connection.model), "openai", false);
        let response = Invocation::run_inner(
            &mut command,
            Some(File::open(input)?),
            Invocation::SUMMARY_STAGE,
            timeout,
            control,
            Some((&launch, true, super::SILENCE_TIMEOUT)),
        )?;
        if response.status.success()
            && response
                .observed_model
                .as_deref()
                .is_some_and(|model| model != connection.model)
        {
            return Err(response.failure(
                SummaryError::Execution,
                "CLI 报告使用了不同模型，纪要未保存。",
            ));
        }
        Ok(Reply {
            response,
            directory,
        })
    }
}

fn has_external_instructions(directory: &Path) -> io::Result<bool> {
    let codex_home = env::var_os("CODEX_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".codex")));
    if codex_home.as_ref().is_some_and(|path| !path.is_absolute()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CODEX_HOME must be absolute",
        ));
    }
    let directory = directory.canonicalize()?;
    for parent in codex_home
        .iter()
        .map(PathBuf::as_path)
        .chain(directory.ancestors())
    {
        for name in ["AGENTS.md", "AGENTS.override.md"] {
            match parent.join(name).symlink_metadata() {
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(false)
}
