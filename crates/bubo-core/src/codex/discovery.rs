use std::{
    collections::BTreeMap,
    env, fmt, fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};

use super::{
    DISCOVERY_TIMEOUT, Invocation, RunControl, SummaryError, SummaryFailure, SummaryProfile,
    version_line,
};

pub(crate) const BRIDGE_FILE: &str = "codex-bridge.json";
pub(crate) const CACHE_FILE: &str = "codex-runtime.json";
pub(super) const PROXY_NAMES: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

const TLS_NAMES: [&str; 5] = [
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
];

pub(crate) struct ShellRuntime {
    path: String,
    tls: BTreeMap<String, String>,
}

impl ShellRuntime {
    pub(super) fn capture(
        environment: &Environment,
        directory: &Path,
        control: &RunControl<'_>,
    ) -> Option<Self> {
        let shell = env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|shell| {
                is_executable(shell)
                    && matches!(
                        shell.file_name().and_then(|name| name.to_str()),
                        Some("zsh" | "bash" | "sh" | "ksh")
                    )
            })
            .unwrap_or_else(default_login_shell);
        let fields = shell_fields(&shell, "-lic", directory, control)?;
        let mut bins = path_entries(fields.get("PATH")?.as_ref());
        if bins.is_empty() {
            return None;
        }
        for bin in path_entries(environment.path_env.as_ref()) {
            if !bins.contains(&bin) {
                bins.push(bin);
            }
        }
        let path = join_path(&bins).ok()?;
        let tls: BTreeMap<_, _> = TLS_NAMES
            .into_iter()
            .filter_map(|key| fields.get(key).map(|value| (key.to_owned(), value.clone())))
            .collect();
        if path == environment.path_env
            && tls
                .iter()
                .all(|(key, value)| env::var(key).as_ref() == Ok(value))
        {
            return None;
        }
        Some(Self { path, tls })
    }

    pub(super) fn apply(&self, command: &mut Command) {
        command.env("PATH", &self.path).envs(&self.tls);
    }
}

#[derive(Clone, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
struct ProxyEnvironment(BTreeMap<String, String>);

impl fmt::Debug for ProxyEnvironment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProxyEnvironment")
            .finish_non_exhaustive()
    }
}

impl ProxyEnvironment {
    fn capture(mut get: impl FnMut(&str) -> Option<String>) -> Self {
        Self(
            PROXY_NAMES
                .into_iter()
                .filter_map(|key| {
                    get(key)
                        .filter(|value| !value.contains('\0'))
                        .map(|value| (key.to_owned(), value))
                })
                .collect(),
        )
    }
}

pub(super) fn proxies_injected(command: &Command) -> bool {
    command.get_envs().any(|(key, value)| {
        value.is_some() && key.to_str().is_some_and(|key| PROXY_NAMES.contains(&key))
    })
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy_env: Option<ProxyEnvironment>,
    #[serde(
        default,
        deserialize_with = "SummaryProfile::from_bridge",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) summary_profile: Option<SummaryProfile>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Resolved {
    #[serde(flatten)]
    pub(super) environment: Environment,
    pub(super) source: CodexSource,
}

impl Resolved {
    pub(super) fn save(&self, root: &Path) -> Result<(), SummaryFailure> {
        write_json(&root.join(CACHE_FILE), self)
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

#[derive(Default)]
struct LoginEnvironment {
    program: Option<PathBuf>,
    bins: Vec<PathBuf>,
    proxies: Option<ProxyEnvironment>,
}

pub(super) fn resolve(
    configured: Option<&Path>,
    root: Option<&Path>,
    refresh: bool,
    directory: &Path,
    control: &RunControl<'_>,
) -> Result<Resolved, SummaryFailure> {
    Discovery {
        shell: default_login_shell(),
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
        if manual.is_none()
            && let Some(verified) = &bridge
            && verified.summary_profile.is_some()
        {
            return Ok(Resolved {
                environment: verified.clone(),
                source: CodexSource::Bridge,
            });
        }
        if !refresh
            && let Some(cached) =
                root.and_then(|root| read_json::<Resolved>(&root.join(CACHE_FILE)))
            && cached.environment.valid()
            && cached.environment.proxy_env.is_some()
            && match (&manual, cached.source) {
                (Some(path), CodexSource::Manual) => *path == cached.environment.path,
                (None, CodexSource::Auto) => true,
                (None, CodexSource::Bridge) => bridge.as_ref().is_some_and(|bridge| {
                    bridge.path == cached.environment.path
                        && bridge.path_env == cached.environment.path_env
                        && bridge.proxy_env == cached.environment.proxy_env
                        && bridge.summary_profile == cached.environment.summary_profile
                }),
                _ => false,
            }
        {
            return Ok(cached);
        }

        let LoginEnvironment {
            program: shell_program,
            mut bins,
            proxies,
        } = self.login_shell(directory, control);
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
        } else if let Some(mut bridge) = bridge {
            bridge.proxy_env.get_or_insert_with(|| {
                proxies.unwrap_or_else(|| ProxyEnvironment::capture(|key| env::var(key).ok()))
            });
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
                proxy_env: Some(
                    proxies.unwrap_or_else(|| ProxyEnvironment::capture(|key| env::var(key).ok())),
                ),
                summary_profile: None,
            },
            source,
        })
    }

    fn login_shell(&self, directory: &Path, control: &RunControl<'_>) -> LoginEnvironment {
        let Some(fields) = shell_fields(&self.shell, "-lc", directory, control) else {
            return LoginEnvironment::default();
        };
        LoginEnvironment {
            program: fields
                .get("CODEX")
                .map(PathBuf::from)
                .filter(|path| is_executable(path)),
            bins: fields
                .get("PATH")
                .map(|path| path_entries(path.as_ref()))
                .unwrap_or_default(),
            proxies: Some(ProxyEnvironment::capture(|key| fields.get(key).cloned())),
        }
    }
}

fn default_login_shell() -> PathBuf {
    if cfg!(target_os = "macos") || Path::new("/bin/zsh").is_file() {
        "/bin/zsh"
    } else {
        "/bin/sh"
    }
    .into()
}

fn shell_fields(
    shell: &Path,
    mode: &str,
    directory: &Path,
    control: &RunControl<'_>,
) -> Option<BTreeMap<String, String>> {
    let mut command = Command::new(shell);
    command
        .current_dir(directory)
        .args([mode, include_str!("login-env.sh")]);
    let output = Invocation::run(
        &mut command,
        None,
        "检查登录 shell",
        DISCOVERY_TIMEOUT,
        control,
    )
    .ok()?;
    let (_, fields) = output.stdout.split_once("\0BUBO_ENV_V1\0")?;
    Some(
        fields
            .split('\0')
            .take_while(|field| !field.is_empty())
            .filter_map(|field| field.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
}

impl Environment {
    fn valid(&self) -> bool {
        is_executable(&self.path)
            && !self.path_env.is_empty()
            && env::split_paths(&self.path_env).all(|dir| dir.is_absolute())
    }

    pub(super) fn with_bridge(&self, bridge: Option<&Self>) -> Self {
        let mut effective = self.clone();
        if let Some(bridge) = bridge {
            let same_program = self.path == bridge.path
                || fs::canonicalize(&self.path).ok().is_some_and(|path| {
                    fs::canonicalize(&bridge.path).is_ok_and(|bridge_path| path == bridge_path)
                });
            let local = self.proxy_env.as_ref().map(|proxies| &proxies.0);
            let bridged = bridge.proxy_env.as_ref().map(|proxies| &proxies.0);
            if local.is_some() || bridged.is_some() {
                effective.proxy_env = Some(ProxyEnvironment::capture(|key| {
                    let local = local.and_then(|values| values.get(key));
                    let bridged = bridged.and_then(|values| values.get(key));
                    if same_program && bridge.summary_profile.is_some() {
                        bridged.or(local).cloned()
                    } else {
                        local.or(bridged).cloned()
                    }
                }));
            }
            if same_program {
                effective.summary_profile = bridge.summary_profile;
                if bridge.summary_profile.is_some() {
                    effective.path_env.clone_from(&bridge.path_env);
                }
            }
        }
        effective
    }

    pub(crate) fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new(&self.path);
        command
            .current_dir(directory)
            .env("PATH", &self.path_env)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_BASE_URL");
        for key in PROXY_NAMES {
            let value = match &self.proxy_env {
                Some(proxies) => proxies
                    .0
                    .get(key)
                    .filter(|value| !value.contains('\0'))
                    .map(Into::into),
                None => env::var_os(key),
            };
            if let Some(value) = value {
                command.env(key, value);
            } else {
                command.env_remove(key);
            }
        }
        command
    }
}

fn npm_codex(directory: &Path, bins: &[PathBuf], control: &RunControl<'_>) -> Option<PathBuf> {
    let npm = Environment {
        path: find("npm", bins)?,
        path_env: join_path(bins).ok()?,
        version: None,
        proxy_env: None,
        summary_profile: None,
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
    let mut environment = read_json::<Environment>(&root.join(BRIDGE_FILE))?;
    if let Some(proxies) = environment.proxy_env.as_mut() {
        proxies
            .0
            .retain(|key, value| PROXY_NAMES.contains(&key.as_str()) && !value.contains('\0'));
    }
    let version = environment.version.as_deref()?;
    (environment.valid() && version_line(version) == Some(version)).then_some(Resolved {
        environment,
        source: CodexSource::Bridge,
    })
}

pub(crate) fn has_current_runtime(root: &Path) -> bool {
    read_json::<Resolved>(&root.join(CACHE_FILE))
        .is_some_and(|cached| cached.environment.valid() && cached.environment.proxy_env.is_some())
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let file = fs::File::open(path).ok()?;
    serde_json::from_reader(file).ok()
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), SummaryFailure> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().expect("storage directory"))?;
    serde_json::to_writer(file.as_file_mut(), value).map_err(std::io::Error::from)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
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
                "test \"$1\" = -lc && printf 'shell startup message\\n\\000BUBO_ENV_V1\\000CODEX=%s\\000PATH=%s\\000\\000' '{}' '{}'",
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
            proxy_env: Some(ProxyEnvironment::default()),
            summary_profile: None,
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
        let helper = executable(
            &root.join("shell/node/bin/node-for-codex"),
            "test \"$HTTPS_PROXY\" = 'http://fixture.invalid' && test \"${no_proxy+x}:$no_proxy\" = 'x:' && test -z \"${HTTP_PROXY+x}\" && echo found",
        );
        let cli = executable(&root.join("shell/codex/bin/codex"), "node-for-codex");
        let bins = join_path(&[
            cli.parent().unwrap().into(),
            helper.parent().unwrap().into(),
        ])
        .unwrap();
        executable(
            &probe.shell,
            &format!(
                "printf '\\000BUBO_ENV_V1\\000CODEX=%s\\000PATH=%s\\000HTTPS_PROXY=%s\\000no_proxy=\\000\\000' '{}' '{bins}' 'http://fixture.invalid'",
                cli.display(),
            ),
        );
        let discovered = probe
            .resolve(None, Some(root), true, root, &RunControl::default())
            .unwrap();
        discovered.save(root).unwrap();
        assert_eq!(
            fs::metadata(root.join(CACHE_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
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
