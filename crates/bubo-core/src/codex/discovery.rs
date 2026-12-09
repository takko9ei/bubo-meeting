use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};

use super::{
    DISCOVERY_TIMEOUT, Invocation, RunControl, SummaryError, SummaryFailure, version_line,
};

pub(crate) const BRIDGE_FILE: &str = "codex-bridge.json";
pub(crate) const CACHE_FILE: &str = "codex-runtime.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexSource {
    Auto,
    Bridge,
    Manual,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct Environment {
    pub(crate) path: PathBuf,
    pub(super) path_env: String,
    pub(crate) version: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Resolved {
    #[serde(flatten)]
    pub(super) environment: Environment,
    pub(super) source: CodexSource,
}

impl Resolved {
    pub(super) fn save(&self, root: &Path) -> Result<(), SummaryFailure> {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(file.as_file_mut(), self).map_err(std::io::Error::from)?;
        file.as_file().sync_all()?;
        file.persist(root.join(CACHE_FILE))
            .map_err(|error| error.error)?;
        Ok(())
    }
}

struct Discovery {
    shell: PathBuf,
    home: Option<PathBuf>,
    primary: Vec<PathBuf>,
    npm_prefixes: Vec<PathBuf>,
    ambient: Vec<PathBuf>,
    system: Vec<PathBuf>,
}

pub(super) fn resolve(
    configured: Option<&Path>,
    root: Option<&Path>,
    refresh: bool,
    directory: &Path,
    control: &RunControl<'_>,
) -> Result<Resolved, SummaryFailure> {
    Discovery {
        shell: if cfg!(target_os = "macos") || Path::new("/bin/zsh").is_file() {
            "/bin/zsh"
        } else {
            "/bin/sh"
        }
        .into(),
        home: env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute()),
        primary: ["/opt/homebrew/bin", "/usr/local/bin"]
            .map(PathBuf::from)
            .into(),
        npm_prefixes: ["NPM_CONFIG_PREFIX", "npm_config_prefix"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .collect(),
        ambient: path_entries(&env::var_os("PATH").unwrap_or_default()),
        system: ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
            .map(PathBuf::from)
            .into(),
    }
    .resolve(configured, root, refresh, directory, control)
}

impl Discovery {
    fn resolve(
        &self,
        configured: Option<&Path>,
        root: Option<&Path>,
        refresh: bool,
        directory: &Path,
        control: &RunControl<'_>,
    ) -> Result<Resolved, SummaryFailure> {
        control.check()?;
        let manual = configured.map(|path| match (path.strip_prefix("~"), &self.home) {
            (Ok(relative), Some(home)) => home.join(relative),
            _ => path.to_owned(),
        });
        if manual.as_deref().is_some_and(|path| !is_executable(path)) {
            return Err(SummaryFailure::new(
                SummaryError::Missing,
                "退出码：未启动\n设置中的 Codex 路径不可执行。",
            ));
        }

        let bridge = root
            .and_then(load_bridge)
            .map(|resolved| resolved.environment);
        if !refresh
            && let Some(cached) =
                root.and_then(|root| read_json::<Resolved>(&root.join(CACHE_FILE)))
            && cached.environment.valid()
            && match (&manual, cached.source) {
                (Some(path), CodexSource::Manual) => *path == cached.environment.path,
                (None, CodexSource::Auto) => true,
                (None, CodexSource::Bridge) => bridge.as_ref().is_some_and(|bridge| {
                    bridge.path == cached.environment.path
                        && bridge.path_env == cached.environment.path_env
                }),
                _ => false,
            }
        {
            return Ok(cached);
        }

        let (shell_program, shell_path) = self.login_shell(directory, control);
        control.check()?;
        let mut primary: Vec<_> = self
            .home
            .iter()
            .map(|home| home.join(".local/bin"))
            .collect();
        primary.extend_from_slice(&self.primary);
        let home_bins: Vec<_> = self
            .home
            .iter()
            .flat_map(|home| {
                [".npm-global/bin", ".codex/bin", ".codex", ".volta/bin"].map(|bin| home.join(bin))
            })
            .collect();
        let prefix_bins: Vec<_> = self.npm_prefixes.iter().map(|p| p.join("bin")).collect();
        let mut bins = shell_path;
        for bin in primary
            .iter()
            .chain(&prefix_bins)
            .chain(&home_bins)
            .chain(&self.system)
            .chain(&self.ambient)
        {
            if !bins.contains(bin) {
                bins.push(bin.clone());
            }
        }

        let installed = || {
            shell_program
                .or_else(|| find("codex", &primary))
                .or_else(|| find("codex", &prefix_bins))
                .or_else(|| npm_codex(directory, &bins, control))
                .or_else(|| find("codex", &home_bins))
                .or_else(|| find("codex", &self.ambient))
                .or_else(|| find("codex", &self.system))
        };
        let (program, source) = if let Some(manual) = manual {
            (manual, CodexSource::Manual)
        } else if let Some(program) = installed() {
            (program, CodexSource::Auto)
        } else if let Some(bridge) = bridge {
            return Ok(Resolved {
                environment: bridge,
                source: CodexSource::Bridge,
            });
        } else {
            control.check()?;
            return Err(SummaryFailure::new(
                SummaryError::Missing,
                "退出码：未启动\n已检查登录 shell、常见安装位置、npm 全局目录和桥接配置。",
            ));
        };

        if let Some(parent) = program.parent()
            && !bins.iter().any(|dir| dir == parent)
        {
            bins.insert(0, parent.to_owned());
        }
        let path_env = join_path(&bins)?;
        Ok(Resolved {
            environment: Environment {
                path: program,
                path_env,
                version: None,
            },
            source,
        })
    }

    fn login_shell(
        &self,
        directory: &Path,
        control: &RunControl<'_>,
    ) -> (Option<PathBuf>, Vec<PathBuf>) {
        let mut command = Command::new(&self.shell);
        command.current_dir(directory).args([
            "-lc",
            r#"printf '\n__BUBO_CODEX__=%s\n__BUBO_PATH__=%s\n' "$(command -v codex)" "$PATH""#,
        ]);
        let Ok(output) = Invocation::run(
            &mut command,
            None,
            "检查登录 shell",
            DISCOVERY_TIMEOUT,
            control,
        ) else {
            return (None, Vec::new());
        };
        let field = |marker| {
            output
                .stdout
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix(marker))
        };
        let program = field("__BUBO_CODEX__=")
            .map(PathBuf::from)
            .filter(|path| is_executable(path));
        let bins = field("__BUBO_PATH__=")
            .map(|path| path_entries(path.as_ref()))
            .unwrap_or_default();
        (program, bins)
    }
}

impl Environment {
    fn valid(&self) -> bool {
        is_executable(&self.path)
            && !self.path_env.is_empty()
            && env::split_paths(&self.path_env).all(|dir| dir.is_absolute())
    }

    pub(crate) fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new(&self.path);
        command
            .current_dir(directory)
            .env("PATH", &self.path_env)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_BASE_URL");
        command
    }
}

fn npm_codex(directory: &Path, bins: &[PathBuf], control: &RunControl<'_>) -> Option<PathBuf> {
    let npm = Environment {
        path: find("npm", bins)?,
        path_env: join_path(bins).ok()?,
        version: None,
    };
    let mut command = npm.command(directory);
    command.args(["prefix", "--global"]);
    let output = Invocation::run(
        &mut command,
        None,
        "检查 npm 全局目录",
        DISCOVERY_TIMEOUT,
        control,
    )
    .ok()?;
    let candidate = Path::new(output.stdout.lines().last()?.trim()).join("bin/codex");
    (output.status.success() && is_executable(&candidate)).then_some(candidate)
}

pub(super) fn load_bridge(root: &Path) -> Option<Resolved> {
    let environment = read_json::<Environment>(&root.join(BRIDGE_FILE))?;
    let version = environment.version.as_deref()?;
    (environment.valid() && version_line(version) == Some(version)).then_some(Resolved {
        environment,
        source: CodexSource::Bridge,
    })
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let file = fs::File::open(path).ok()?;
    serde_json::from_reader(file).ok()
}

fn join_path(bins: &[PathBuf]) -> Result<String, SummaryFailure> {
    env::join_paths(bins)
        .ok()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(|| SummaryFailure::new(SummaryError::Execution, "无法保存 Codex 的 PATH。"))
}

fn path_entries(path: &std::ffi::OsStr) -> Vec<PathBuf> {
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect()
}

fn find(program: &str, bins: &[PathBuf]) -> Option<PathBuf> {
    bins.iter()
        .map(|bin| bin.join(program))
        .find(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    path.is_absolute()
        && path.metadata().is_ok_and(|metadata| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            metadata.is_file()
        })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn executable(path: &Path, script: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_owned()
    }

    fn fixture(directory: &Path) -> Discovery {
        Discovery {
            shell: directory.join("fake-zsh"),
            home: Some(directory.join("home")),
            primary: vec![directory.join("opt/bin")],
            npm_prefixes: vec![directory.join("prefix")],
            ambient: vec![directory.join("ambient/bin")],
            system: Vec::new(),
        }
    }

    #[test]
    fn manual_then_login_shell_then_common_and_npm_locations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let probe = fixture(root);
        let home = probe.home.as_ref().unwrap();
        let manual = executable(&root.join("manual/custom-codex"), "exit 0");
        let login = executable(&root.join("login/bin/codex"), "exit 0");
        let local = executable(&home.join(".local/bin/codex"), "exit 0");
        let opt = executable(&root.join("opt/bin/codex"), "exit 0");
        let prefix = executable(&root.join("prefix/bin/codex"), "exit 0");
        let npm = executable(&root.join("npm global/bin/codex"), "exit 0");
        let npm_global = executable(&home.join(".npm-global/bin/codex"), "exit 0");
        let dot_codex = executable(&home.join(".codex/bin/codex"), "exit 0");
        let ambient = executable(&root.join("ambient/bin/codex"), "exit 0");
        executable(
            &root.join("login/bin/npm"),
            &format!(
                "test \"$*\" = 'prefix --global' && printf '%s\\n' '{}'",
                npm.parent().unwrap().parent().unwrap().display(),
            ),
        );
        executable(
            &probe.shell,
            &format!(
                "test \"$1\" = -lc && printf '%s\\n' 'shell startup message' '__BUBO_CODEX__={}' '__BUBO_PATH__={}'",
                login.display(),
                login.parent().unwrap().display(),
            ),
        );

        let manual_result = probe
            .resolve(Some(&manual), None, true, root, &RunControl::default())
            .unwrap();
        assert_eq!(manual_result.source, CodexSource::Manual);
        assert_eq!(manual_result.environment.path, manual);
        assert!(
            env::split_paths(&manual_result.environment.path_env)
                .any(|p| p == login.parent().unwrap())
        );
        assert_eq!(
            probe
                .resolve(
                    Some(&root.join("missing")),
                    None,
                    true,
                    root,
                    &RunControl::default()
                )
                .unwrap_err()
                .kind,
            SummaryError::Missing
        );

        for expected in [
            login, local, opt, prefix, npm, npm_global, dot_codex, ambient,
        ] {
            let resolved = probe
                .resolve(None, None, true, root, &RunControl::default())
                .unwrap();
            assert_eq!(resolved.source, CodexSource::Auto);
            assert_eq!(resolved.environment.path, expected);
            fs::remove_file(expected).unwrap();
        }
        assert_eq!(
            probe
                .resolve(None, None, true, root, &RunControl::default())
                .unwrap_err()
                .kind,
            SummaryError::Missing
        );
    }

    #[test]
    fn bridge_falls_back_after_auto_and_invalidates_changed_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let probe = fixture(root);
        let bridge_path = executable(&root.join("bridge/bin/codex"), "exit 0");
        let bridge = Environment {
            path: bridge_path,
            path_env: root.join("bridge/bin").to_str().unwrap().to_owned(),
            version: Some("codex-cli 0.173.0".into()),
        };
        let bridge_file = root.join(BRIDGE_FILE);
        fs::write(&bridge_file, serde_json::to_vec(&bridge).unwrap()).unwrap();

        let auto_path = executable(
            &probe.home.as_ref().unwrap().join(".local/bin/codex"),
            "exit 0",
        );
        let auto = probe
            .resolve(None, Some(root), true, root, &RunControl::default())
            .unwrap();
        assert_eq!(auto.source, CodexSource::Auto);
        auto.save(root).unwrap();

        let bridge_cached_or_auto = probe
            .resolve(None, Some(root), false, root, &RunControl::default())
            .unwrap();
        assert_eq!(bridge_cached_or_auto.environment.path, auto_path);
        fs::remove_file(auto_path).unwrap();
        let fallback = probe
            .resolve(None, Some(root), false, root, &RunControl::default())
            .unwrap();
        assert_eq!(fallback.source, CodexSource::Bridge);
        assert_eq!(fallback.environment, bridge);
        fallback.save(root).unwrap();

        let changed = Environment {
            path_env: root.join("bridge/new-node-bin").to_str().unwrap().into(),
            ..bridge
        };
        fs::write(&bridge_file, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            probe
                .resolve(None, Some(root), false, root, &RunControl::default())
                .unwrap()
                .environment,
            changed
        );

        let manual = executable(&root.join("manual"), "exit 0");
        assert_eq!(
            probe
                .resolve(
                    Some(&manual),
                    Some(root),
                    false,
                    root,
                    &RunControl::default()
                )
                .unwrap()
                .source,
            CodexSource::Manual
        );
        let auto_path = executable(
            &probe.home.as_ref().unwrap().join(".local/bin/codex"),
            "exit 0",
        );
        assert_eq!(
            probe
                .resolve(None, Some(root), true, root, &RunControl::default())
                .unwrap()
                .environment
                .path,
            auto_path
        );
    }

    #[test]
    fn later_calls_reuse_persisted_shell_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let probe = fixture(root);
        let helper = executable(&root.join("shell/node/bin/node-for-codex"), "echo found");
        let cli = executable(&root.join("shell/codex/bin/codex"), "node-for-codex");
        let bins = join_path(&[
            cli.parent().unwrap().into(),
            helper.parent().unwrap().into(),
        ])
        .unwrap();
        executable(
            &probe.shell,
            &format!(
                "printf '%s\\n' '__BUBO_CODEX__={}' '__BUBO_PATH__={bins}'",
                cli.display(),
            ),
        );
        let discovered = probe
            .resolve(None, Some(root), true, root, &RunControl::default())
            .unwrap();
        discovered.save(root).unwrap();
        fs::remove_file(&probe.shell).unwrap();

        let restored = probe
            .resolve(None, Some(root), false, root, &RunControl::default())
            .unwrap();
        assert_eq!(restored.environment, discovered.environment);
        let output = restored.environment.command(root).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"found\n");
    }
}
