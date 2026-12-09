#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

use bubo_core::{
    model::{Note, Word},
    paths::AppPaths,
    pipeline::Cancellation,
    store::{MeetingData, Store},
    summary::{Codex, CodexSource, SummaryError, SummaryProfile, SummaryStage},
};
use serde_json::{Value, json};

fn database(directory: &Path, starts: &[u64]) -> (Store, MeetingData) {
    let mut store =
        Store::open(directory.join("meeting.sqlite3"), directory.join("audio")).unwrap();
    let meeting = store.create_meeting("纪要测试", 0).unwrap();
    let person = store
        .add_participant(meeting.id, "小林", "#000", None)
        .unwrap();
    store
        .replace_transcript(
            meeting.id,
            starts
                .iter()
                .map(|&start| Word::new(format!("发言 {start}"), start, start + 500))
                .collect(),
        )
        .unwrap();
    for &start in starts {
        store
            .correct_segment(meeting.id, start, start + 500, Some(person.id))
            .unwrap();
    }
    store
        .replace_notes(
            meeting.id,
            &[Note {
                text: "笔记优先事项".into(),
                at_ms: None,
            }],
        )
        .unwrap();
    let data = store.meeting_data(meeting.id).unwrap();
    (store, data)
}

fn fake(directory: &Path, status: &str, script: &str) -> Codex {
    let file = directory.join("codex");
    fs::write(
        &file,
        format!(
            r#"#!/bin/sh
set -eu
fixtures=$(dirname "$0")
if [ "$1" = --version ]; then
  printf '%s\n' 'codex-cli 0.173.0'
  exit 0
fi
if [ "$1" = login ]; then
  [ "$2" = status ]
  {status}
fi
[ "$1" = exec ]
printf '%s\n' "$@" > "$fixtures/args"
found_schema=false
found_sandbox=false
found_approval=false
found_json=false
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output-schema) shift; test -s "$1"; grep -q '"未决问题"' "$1"; grep -q '"maxLength": 20' "$1"; found_schema=true ;;
    --sandbox) shift; [ "$1" = read-only ]; found_sandbox=true ;;
    'approval_policy="never"') found_approval=true ;;
    --json) found_json=true ;;
    --output-last-message) shift; output="$1" ;;
  esac
  shift
done
[ "$found_schema$found_sandbox$found_approval$found_json" = truetruetruetrue ]
cat > "$fixtures/prompt"
echo exec >> "$fixtures/calls"
{script}
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    Codex::new(file)
}

fn draft(start: i64, end: i64, person: &str) -> Value {
    let spans = json!([{ "开始毫秒": start, "结束毫秒": end }]);
    json!({
        "title": "项目进展与待办",
        "概要": { "内容": "项目进展", "时间戳": spans },
        "议题": [],
        "观点": [{ "内容": "同意推进", "发言人": person, "时间戳": spans }],
        "结论": [],
        "待办": [{ "事项": "核对稿件", "负责人": "小林", "截止": null, "时间戳": spans }],
        "未决问题": []
    })
}

fn write_fixture(directory: &Path, name: &str, value: &Value) {
    fs::write(directory.join(name), serde_json::to_vec(value).unwrap()).unwrap();
}

const CHATGPT: &str = "printf '%s\n' 'Logged in using ChatGPT' >&2; exit 0";

#[test]
fn stream_disconnect_switches_to_the_second_group_and_reuses_it_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    write_fixture(path, "valid", &draft(3000, 3500, "小林"));
    fake(
        path,
        CHATGPT,
        r#"
if grep -Eq '^--ignore-user-config$|^model_provider=' "$fixtures/args"; then exit 64; fi
grep -qx 'features.shell_tool=false' "$fixtures/args"
grep -qx 'web_search="disabled"' "$fixtures/args"
if grep -qx -- '--ignore-rules' "$fixtures/args"; then
  echo '{"type":"error","message":"stream disconnected before completion: connection reset"}'
  exit 1
fi
cp "$fixtures/valid" "$output"
"#,
    );
    let root = path.join("app-data");
    let (paths, _) = AppPaths::open(&root).unwrap();
    let preferences = bubo_core::paths::Preferences {
        codex_path: path.join("codex").to_str().unwrap().to_owned(),
        ..paths.preferences().unwrap()
    };
    paths.set_preferences(&preferences).unwrap();
    let mut stages = Vec::new();
    let result = paths
        .codex()
        .unwrap()
        .generate_controlled(&data, &Cancellation::default(), |stage| stages.push(stage))
        .unwrap();
    assert!(result.overview[0].citations[0].verified);
    assert_eq!(
        stages,
        [
            SummaryStage::Preflight,
            SummaryStage::WaitingForModel,
            SummaryStage::TryingConnection(2),
            SummaryStage::CheckingCitations,
        ]
    );
    drop(paths);
    let (paths, _) = AppPaths::open(&root).unwrap();
    let status = paths.codex().unwrap().inspect();
    assert_eq!(
        status.summary_profile,
        Some(SummaryProfile::RespectUserRules)
    );
    assert_eq!(status.summary_profile_source, Some(CodexSource::Auto));
    paths.codex().unwrap().generate(&data).unwrap();
    assert_eq!(
        fs::read_to_string(path.join("calls")).unwrap(),
        "exec\nexec\nexec\n"
    );
}

#[test]
fn legacy_group_retries_in_order_and_exhausts_the_exact_minimal_group() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    fake(
        path,
        CHATGPT,
        r#"
tr '\n' ' ' < "$fixtures/args" >> "$fixtures/groups"
printf '\n' >> "$fixtures/groups"
echo '{"type":"turn.failed","error":{"message":"Stream disconnected before completion: upstream reset at https://proxy.example/v1/responses?token=hidden-query Authorization: Bearer secret-token-42 trace=ABCDEF0123456789abcdef0123456789 status=502"}}'
exit 7
"#,
    );
    let (paths, _) = AppPaths::open(&path.join("app-data")).unwrap();
    write_fixture(
        &paths.root,
        "codex-bridge.json",
        &json!({
            "path": path.join("codex"),
            "path_env": "/usr/bin:/bin",
            "version": "codex-cli 0.173.0",
            "proxy_env": {},
            "summary_profile": "default",
        }),
    );
    let mut stages = Vec::new();
    let failure = paths
        .codex()
        .unwrap()
        .generate_controlled(&data, &Cancellation::default(), |stage| stages.push(stage))
        .unwrap_err();
    assert_eq!(failure.kind, SummaryError::Execution);
    assert_eq!(
        &stages[2..6],
        &[
            SummaryStage::TryingConnection(2),
            SummaryStage::TryingConnection(3),
            SummaryStage::TryingConnection(4),
            SummaryStage::TryingConnection(5),
        ]
    );
    let groups = fs::read_to_string(path.join("groups")).unwrap();
    let prefix = "exec --skip-git-repo-check --ephemeral";
    let safety = "--sandbox read-only -c approval_policy=\"never\"";
    let provider = "-c model_provider=\"openai\"";
    let tools = "-c features.shell_tool=false -c web_search=\"disabled\"";
    let output = "--json --output-schema schema.json --output-last-message answer.json - ";
    assert_eq!(
        groups.lines().take(5).collect::<Vec<_>>(),
        [
            format!(
                "{prefix} --ignore-user-config --ignore-rules {safety} {provider} {tools} {output}"
            ),
            format!("{prefix} --ignore-rules {safety} {provider} {tools} {output}"),
            format!("{prefix} --ignore-rules {safety} {tools} {output}"),
            format!("{prefix} {safety} {tools} {output}"),
            format!("{prefix} {safety} {output}"),
        ]
    );
    assert!(failure.detail.contains("Stream disconnected before completion: upstream reset at https://proxy.example/v1/responses?[已遮蔽] Authorization: Bearer [已遮蔽] trace=[已遮蔽] status=502"));
    for secret in [
        "hidden-query",
        "secret-token-42",
        "ABCDEF0123456789",
        "详细信息已隐藏",
    ] {
        assert!(!failure.detail.contains(secret));
    }
    assert!(stages.contains(&SummaryStage::CheckingConnection(1)));
    assert!(failure.detail.contains("没有通过完整纪要验证的组合"));
    let status = paths.codex().unwrap().inspect();
    assert_eq!(status.summary_profile, Some(SummaryProfile::Default));
    assert_eq!(status.summary_profile_source, Some(CodexSource::Bridge));
}

// The process fixture models the same flags and output file used by the desktop app.
fn flexible_codex(directory: &Path, script: &str) -> AppPaths {
    let executable = directory.join("codex");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
set -eu
fixture=$(dirname "$0")
case "$1" in
    --version) echo 'codex-cli 0.173.0'; exit 0 ;;
    login) echo 'Logged in using ChatGPT' >&2; exit 0 ;;
esac
test "$1" = exec
shift
json=no
schema=no
input=file
: > "$fixture/prompt"
while [ "$#" -gt 0 ]; do
    case "$1" in
        --json) json=yes ;;
        --output-schema) shift; test -s "$1"; schema=yes ;;
        --output-last-message) shift; output=$1 ;;
        --) shift; input=argument; printf '%s' "$1" > "$fixture/prompt" ;;
        -) cat > "$fixture/prompt" ;;
        -m|--model|model_provider=*) exit 64 ;;
    esac
    shift
done
printf '%s %s %s\n' "$json" "$schema" "$input" >> "$fixture/groups"
{script}
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let (paths, _) = AppPaths::open(&directory.join("app-data")).unwrap();
    paths
        .set_preferences(&bubo_core::paths::Preferences {
            codex_path: executable.to_str().unwrap().to_owned(),
            summary_timeout_secs: 3,
            ..paths.preferences().unwrap()
        })
        .unwrap();
    paths
}

#[test]
fn short_success_probes_a_unicode_prefix_and_confirms_inline_schema() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut store, data) = database(path, &[3000]);
    store
        .replace_transcript(
            data.meeting.id,
            vec![Word::new("转".repeat(3000), 3000, 3500)],
        )
        .unwrap();
    let data = store.meeting_data(data.meeting.id).unwrap();
    write_fixture(path, "valid", &draft(3000, 3500, "小林"));
    let paths = flexible_codex(
        path,
        r#"
if grep -qx 'Reply with OK only.' "$fixture/prompt"; then
    printf OK > "$output"
elif [ "$schema" = yes ]; then
    echo '{"type":"turn.failed","error":{"message":"invalid JSON schema"}}'
    exit 1
elif grep -q '以下 JSON Schema' "$fixture/prompt"; then
    cp "$fixture/valid" "$output"
else
    cp "$fixture/prompt" "$fixture/prefix"
    printf truncated > "$output"
fi
"#,
    );
    let mut stages = Vec::new();
    let summary = paths
        .codex()
        .unwrap()
        .generate_controlled(&data, &Cancellation::default(), |stage| stages.push(stage))
        .unwrap();
    assert!(summary.overview[0].citations[0].verified);
    assert!(stages.contains(&SummaryStage::ConnectionAdjusted));
    assert_eq!(
        fs::read_to_string(path.join("prefix"))
            .unwrap()
            .chars()
            .count(),
        2000
    );
    let status = paths.codex().unwrap().inspect();
    assert!(status.connection_options.inline_schema);
    let report = status.connection_report.unwrap();
    assert!(report.contains("正式 prompt 前 2000 字符"));
    assert!(report.contains("schema 对照 · 保留 --output-schema"));
    assert!(report.contains("--output-schema：单项对照成功"));
    assert!(!report.contains("转转转转转"));
    paths.codex().unwrap().generate(&data).unwrap();
    assert!(
        fs::read_to_string(path.join("groups"))
            .unwrap()
            .ends_with("yes no file\n")
    );
}

#[test]
fn short_failure_compares_json_and_stdin_and_reuses_the_working_combination() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    write_fixture(path, "valid", &draft(0, 8000, "小林"));
    let paths = flexible_codex(
        path,
        r#"
if grep -qx 'Reply with OK only.' "$fixture/prompt"; then
    if [ "$json:$input" = yes:file ]; then
        echo '{"type":"error","message":"stream disconnected before completion: request ID 46dcb555-409b-4058-90f1-5717ac239fd1"}'
        exit 1
    fi
    printf OK > "$output"
elif [ "$json:$schema:$input" = no:yes:argument ]; then
    cp "$fixture/valid" "$output"
else
    echo 'ERROR: stream disconnected before completion: request ID 46dcb555-409b-4058-90f1-5717ac239fd1' >&2
    exit 1
fi
"#,
    );
    let status = paths.codex().unwrap().reprobe_connection(|_| {});
    let report = status.connection_report.unwrap();
    assert!(status.error.is_none(), "{report}");
    let expected = ["yes no file", "no no file", "yes no argument"];
    assert_eq!(
        fs::read_to_string(path.join("groups"))
            .unwrap()
            .lines()
            .take(3)
            .collect::<Vec<_>>(),
        expected
    );
    assert!(!report.contains("正式 prompt 前 2000"));
    assert!(report.contains("合并候选 · 成功"));
    assert!(report.contains("缩小候选组合"));
    assert!(report.contains("46dcb555-409b-4058-90f1-5717ac239fd1"));
    assert!(report.contains("<prompt: 19 bytes>"));
    assert!(!report.contains("Reply with OK only."));
    assert!(!report.contains("We agreed to publish"));
    assert!(status.connection_options.plain_output);
    assert!(status.connection_options.prompt_argument);
    assert!(!status.connection_options.inline_schema);
    paths.codex().unwrap().generate(&data).unwrap();
    let groups = fs::read_to_string(path.join("groups")).unwrap();
    assert!(groups.ends_with("no yes argument\n"));
}

#[test]
fn event_log_keeps_first_fifty_types_and_times_agent_message_beyond_the_window() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    write_fixture(path, "valid", &draft(3000, 3500, "小林"));
    let paths = flexible_codex(
        path,
        r#"
echo '{"type":"thread.started"}'
echo '{"type":"turn.started"}'
i=0
while [ "$i" -lt 49 ]; do
    echo '{"type":"item.updated","item":{"type":"reasoning","text":"私人输出"}}'
    i=$((i + 1))
done
printf '%s' '{"type":"item.completed","item":{"type":"agent_message","text":"'
sleep 0.15
printf '%s\n' '私人输出"}}'
sleep 0.25
cp "$fixture/valid" "$output"
"#,
    );
    paths.codex().unwrap().generate(&data).unwrap();
    let log = fs::read_to_string(paths.root.join("bubo-codex.log")).unwrap();
    let events = log
        .lines()
        .find_map(|line| line.strip_prefix("JSON 事件（前 50 条）："))
        .unwrap();
    let types: Vec<_> = events.split(" → ").collect();
    assert_eq!(types.len(), 50);
    assert_eq!(&types[..2], &["thread.started", "turn.started"]);
    assert!(!types.contains(&"item.completed"));
    let timing = log
        .lines()
        .find_map(|line| line.strip_prefix("首个 agent_message："))
        .unwrap();
    let seconds: f64 = timing.strip_suffix(" 秒").unwrap().parse().unwrap();
    assert!((0.10..0.40).contains(&seconds), "{seconds}");
    assert!(log.contains("stdin：文件"));
    assert!(log.contains("转写文本：7 字符"));
    assert!(log.contains("env 键名："));
    assert!(log.contains("HOME："));
    assert!(log.contains("-m：无"));
    assert!(!log.contains("私人输出"));
    assert!(!log.contains("发言 3000"));
}

#[test]
fn generates_strict_json_with_notes_and_persists_checks_in_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut store, data) = database(path, &[3000]);
    write_fixture(path, "valid", &draft(1000, 5500, "小林"));
    fake(path, CHATGPT, r#"cp "$fixtures/valid" "$output""#);
    let (paths, _) = AppPaths::open(&path.join("app-data")).unwrap();
    let mut preferences = paths.preferences().unwrap();
    preferences.codex_path = path.join("codex").to_str().unwrap().to_owned();
    paths.set_preferences(&preferences).unwrap();

    let summary = paths.codex().unwrap().generate(&data).unwrap();
    let log = fs::read_to_string(paths.root.join("bubo-codex.log")).unwrap();
    for stage in ["预检", "生成", "校验引用"] {
        assert!(log.contains(&format!("阶段：{stage}\n耗时：")));
    }
    let prompt = fs::read_to_string(path.join("prompt")).unwrap();
    assert!(prompt.contains("发言 3000"));
    assert!(prompt.contains("笔记优先事项"));
    assert_eq!(summary.title.as_deref(), Some("项目进展与待办"));
    assert!(summary.viewpoints[0].citations[0].verified);
    assert_eq!(summary.actions[0].due, None);
    assert_eq!(summary.actions[0].owner.as_deref(), Some("小林"));

    store
        .set_summary_error(data.meeting.id, "上次生成失败")
        .unwrap();
    store.set_summary(data.meeting.id, Some(&summary)).unwrap();
    drop(store);
    let mut reopened = Store::open(path.join("meeting.sqlite3"), path.join("audio")).unwrap();
    let saved = reopened.meeting_data(data.meeting.id).unwrap();
    assert_eq!(saved.summary, Some(summary));
    assert_eq!(saved.summary_error, None);
}

#[test]
fn configured_summary_deadline_covers_format_retries() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    fake(
        path,
        CHATGPT,
        r#"
if [ "$(wc -l < "$fixtures/calls")" -eq 1 ]; then
  sleep 1
  echo invalid > "$output"
else
  exec sleep 600
fi
"#,
    );
    let (paths, _) = AppPaths::open(&path.join("app-data")).unwrap();
    let mut preferences = paths.preferences().unwrap();
    preferences.codex_path = path.join("codex").to_str().unwrap().to_owned();
    preferences.summary_timeout_secs = 2;
    paths.set_preferences(&preferences).unwrap();

    let start = Instant::now();
    let failure = paths.codex().unwrap().generate(&data).unwrap_err();
    assert_eq!(failure.kind, SummaryError::Timeout);
    assert!(start.elapsed() < Duration::from_millis(2800));
    assert_eq!(
        fs::read_to_string(path.join("calls")).unwrap(),
        "exec\nexec\n"
    );
}

#[test]
fn verified_bridge_injects_proxies_for_every_codex_call_and_selects_its_profile() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    let executable = path.join("codex");
    let (paths, _) = AppPaths::open(&path.join("app-data")).unwrap();
    let mut preferences = paths.preferences().unwrap();
    preferences.summary_timeout_secs = 1;
    paths.set_preferences(&preferences).unwrap();
    write_fixture(path, "valid", &draft(3000, 3500, "小林"));
    fs::write(&executable, r#"#!/bin/sh
set -eu
fixtures=$(dirname "$0")
if [ -f "$fixtures/bridge-active" ]; then
  test "$HTTP_PROXY" = 'http://fixture-secret.invalid'
  test "$HTTPS_PROXY" = 'https://fixture.invalid'
  test "$ALL_PROXY" = 'socks5://fixture.invalid'
  test "$NO_PROXY" = 'localhost,example.invalid'
  test "$http_proxy" = 'http://lower.invalid'
  test "$https_proxy" = 'https://lower.invalid'
  test "$all_proxy" = 'socks5://lower.invalid'
  test "${no_proxy+x}:$no_proxy" = 'x:'
  test -z "${BUBO_UNRELATED_ENV+x}"
else
  test -z "${HTTP_PROXY+x}${HTTPS_PROXY+x}${ALL_PROXY+x}${NO_PROXY+x}${http_proxy+x}${https_proxy+x}${all_proxy+x}${no_proxy+x}"
fi
case "$1" in
  --version) echo 'codex-cli 0.173.0' ;;
  login) echo 'Logged in using ChatGPT' ;;
  exec)
    cat > "$fixtures/last-input"
    printf '%s\n' "$@" > "$fixtures/last-args"
    if [ -z "${HTTPS_PROXY+x}" ]; then
      echo '{"type":"thread.started"}'
      exec sleep 600
    fi
    cp "$fixtures/valid" answer.json ;;
esac
"#).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let environment = json!({
        "path": executable,
        "path_env": "/usr/bin:/bin",
        "version": "codex-cli 0.173.0",
        "source": "auto",
        "proxy_env": {},
    });
    write_fixture(&paths.root, "codex-runtime.json", &environment);
    let codex = paths.codex().unwrap();
    let failure = codex.generate(&data).unwrap_err();
    assert_eq!(failure.kind, SummaryError::Timeout);
    assert!(failure.detail.contains("代理变量已注入：否"));
    let default_args = fs::read_to_string(path.join("last-args")).unwrap();
    assert!(!default_args.contains("--ignore-user-config\n"));
    assert!(default_args.contains("--sandbox\nread-only\n"));
    assert!(!default_args.contains("-c\nmodel_provider=\"openai\"\n"));

    let mut bridge = environment;
    bridge["summary_profile"] = json!("default_provider");
    bridge["proxy_env"] = json!({
        "HTTP_PROXY": "http://fixture-secret.invalid", "HTTPS_PROXY": "https://fixture.invalid",
        "ALL_PROXY": "socks5://fixture.invalid", "NO_PROXY": "localhost,example.invalid",
        "http_proxy": "http://lower.invalid", "https_proxy": "https://lower.invalid",
        "all_proxy": "socks5://lower.invalid", "no_proxy": "", "BUBO_UNRELATED_ENV": "ignored"
    });
    write_fixture(&paths.root, "codex-bridge.json", &bridge);
    fs::write(path.join("bridge-active"), "").unwrap();

    let status = codex.inspect();
    assert_eq!(status.source, Some(CodexSource::Bridge));
    assert_eq!(
        status.summary_profile,
        Some(SummaryProfile::DefaultProvider)
    );
    assert!(status.error.is_none());
    assert!(codex.generate(&data).unwrap().overview[0].citations[0].verified);
    let active_args = fs::read_to_string(path.join("last-args")).unwrap();
    assert_eq!(
        active_args,
        default_args.replace("--sandbox\nread-only\n", "")
    );
    let log = fs::read_to_string(paths.root.join("bubo-codex.log")).unwrap();
    assert!(log.contains("代理变量已注入：否"));
    assert!(log.contains("代理变量已注入：是"));
    assert!(!log.contains("fixture-secret.invalid"));
}

#[test]
fn rejects_a_title_over_twenty_characters_and_retries() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    let mut invalid = draft(3000, 3500, "小林");
    invalid["title"] = json!("字".repeat(21));
    write_fixture(path, "long_title", &invalid);

    let codex = fake(path, CHATGPT, r#"cp "$fixtures/long_title" "$output""#);
    let failure = codex.generate(&data).unwrap_err();
    assert_eq!(failure.kind, SummaryError::InvalidOutput);
    assert!(failure.detail.contains("20 个字"));
    assert!(
        fs::read_to_string(path.join("prompt"))
            .unwrap()
            .contains("上一次返回格式有误")
    );
}

#[test]
fn retries_invalid_json_once_and_rejects_invalid_schema() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    write_fixture(path, "valid", &draft(3000, 3500, "小林"));
    let codex = fake(
        path,
        CHATGPT,
        r#"
if [ "$(wc -l < "$fixtures/calls")" -eq 1 ]; then
  printf 'not json' > "$output"
else
  grep -q '上一次返回格式有误' "$fixtures/prompt"
  cp "$fixtures/valid" "$output"
fi
"#,
    );
    assert!(codex.generate(&data).is_ok());
    assert_eq!(
        fs::read_to_string(path.join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let mut missing_due = draft(3000, 3500, "小林");
    missing_due["待办"][0]
        .as_object_mut()
        .unwrap()
        .remove("截止");
    write_fixture(path, "invalid_schema", &missing_due);
    let codex = fake(path, CHATGPT, r#"cp "$fixtures/invalid_schema" "$output""#);
    let failure = codex.generate(&data).unwrap_err();
    assert_eq!(failure.kind, SummaryError::InvalidOutput);
    assert!(failure.to_string().contains("格式校验"));
    assert!(failure.detail.contains("纪要输出不符合 schema"));
    assert!(failure.detail.contains("退出码：0"));
}

#[test]
fn marks_mismatched_speaker_and_timestamps_independently() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    let mut invalid = draft(3000, 3500, "小周");
    invalid["议题"] = json!([draft(1000, 5501, "小林")["概要"]]);
    invalid["未决问题"] = json!([draft(-1, 3500, "小林")["概要"]]);
    write_fixture(path, "citations", &invalid);
    let codex = fake(path, CHATGPT, r#"cp "$fixtures/citations" "$output""#);
    let result = codex.generate(&data).unwrap();
    assert!(result.overview[0].citations[0].verified);
    assert_eq!(result.viewpoints[0].speaker.as_deref(), Some("小周"));
    assert!(!result.viewpoints[0].citations[0].verified);
    assert!(!result.topics[0].citations[0].verified);
    assert!(!result.open_questions[0].citations[0].verified);
    assert_eq!(result.open_questions[0].citations[0].start_ms, -1);
}

#[test]
fn missing_or_api_key_only_codex_never_submits_a_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut store, data) = database(path, &[3000]);
    let absent = Codex::new(path.join("missing"));
    let error = absent.generate(&data).unwrap_err();
    assert_eq!(error.kind, SummaryError::Missing);
    assert!(error.to_string().contains("找不到 Codex CLI"));
    assert!(error.detail.contains("不可执行"));
    store
        .set_summary_error(data.meeting.id, &error.to_string())
        .unwrap();
    let pending = store.meeting_data(data.meeting.id).unwrap();
    assert_eq!(
        pending.summary_error.as_deref(),
        Some(error.to_string().as_str())
    );
    assert_eq!(pending.words, data.words);
    let codex = fake(path, "echo 'Logged in using an API key'; exit 0", "exit 99");
    assert_eq!(
        codex.generate(&data).unwrap_err().kind,
        SummaryError::LoggedOut
    );
    assert!(!path.join("calls").exists());
}

#[test]
fn splits_by_time_and_payload_size_and_keeps_original_merged_citations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut store, mut data) = database(path, &[3000, 250000]);
    store
        .replace_notes(
            data.meeting.id,
            &[Note {
                text: "长".repeat(12_000),
                at_ms: None,
            }],
        )
        .unwrap();
    data = store.meeting_data(data.meeting.id).unwrap();
    write_fixture(path, "early", &draft(3000, 3500, "小林"));
    write_fixture(path, "late", &draft(250000, 250500, "小林"));
    let mut merged = draft(3000, 3500, "小林");
    merged["概要"]["时间戳"].as_array_mut().unwrap().extend([
        json!({"开始毫秒": 250000, "结束毫秒": 250500}),
        json!({"开始毫秒": 3001, "结束毫秒": 3500}),
    ]);
    write_fixture(path, "merge", &merged);
    write_fixture(
        path,
        "empty",
        &json!({"title":"会议讨论","概要":{"内容":"","时间戳":[]},"议题":[],"观点":[],"结论":[],"待办":[],"未决问题":[]}),
    );
    let codex = fake(
        path,
        CHATGPT,
        r#"
if grep -q '合并以下' "$fixtures/prompt"; then
  cp "$fixtures/merge" "$output"
else
  test "$(wc -c < "$fixtures/prompt")" -lt 18000
  if grep -q '发言 3000' "$fixtures/prompt"; then
    ! grep -q '发言 250000' "$fixtures/prompt"
    cp "$fixtures/early" "$output"
  elif grep -q '发言 250000' "$fixtures/prompt"; then
    cp "$fixtures/late" "$output"
  else
    cp "$fixtures/empty" "$output"
  fi
fi
"#,
    );
    let result = codex.generate(&data).unwrap();
    let checked: Vec<_> = result.overview[0]
        .citations
        .iter()
        .map(|c| (c.start_ms, c.verified))
        .collect();
    assert_eq!(checked, [(3000, true), (250000, true), (3001, false)]);
    assert!(
        fs::read_to_string(path.join("calls"))
            .unwrap()
            .lines()
            .count()
            >= 7
    );
}

#[test]
fn logged_out_preflight_keeps_path_version_and_stderr() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    let codex = fake(
        path,
        "echo 'Not logged in. Run codex login' >&2; exit 1",
        "exit 99",
    );
    let status = codex.inspect();
    assert_eq!(status.path, Some(path.join("codex")));
    assert_eq!(status.version.as_deref(), Some("codex-cli 0.173.0"));
    assert!(status.error.unwrap().contains("codex login"));
    let failure = codex.generate(&data).unwrap_err();
    assert_eq!(failure.kind, SummaryError::LoggedOut);
    assert!(failure.detail.contains("退出码：1"));
    assert!(failure.detail.contains("NOT_LOGGED_IN"));
    assert!(!path.join("calls").exists());
}

#[test]
fn cli_schema_error_logs_only_allowlisted_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut store, data) = database(path, &[3000]);
    let codex = fake(
        path,
        CHATGPT,
        r#"
echo 'WARN: 会议片段的改写与 private.example' >&2
echo 'ERROR: Authorization: Bearer secret-api-token' >&2
echo '笔记优先事项' >&2
echo '{"type":"turn.failed","error":{"message":"invalid JSON schema at path $.概要"}}'
echo '{"type":"thread.started"}'
echo '{"type":"item.started"}'
echo '{"type":"item.updated"}'
echo '{"type":"untrusted-text-event"}'
printf '%s' '{"type":"item.completed","item":{"type":"agent_message","text":"confidential output '
awk 'BEGIN { for (i=0;i<10000;i++) printf "a" }'
echo '"}}'
echo '{"type":"error","message":"request failed (proxy connect error): https://proxy.example/v1"}'
echo 'raw confidential output'
exit 7
"#,
    );
    assert!(codex.inspect().error.is_none());
    let (paths, _) = AppPaths::open(&path.join("app-data")).unwrap();
    let mut preferences = paths.preferences().unwrap();
    preferences.codex_path = path.join("codex").to_str().unwrap().to_owned();
    paths.set_preferences(&preferences).unwrap();
    let failure = paths.codex().unwrap().generate(&data).unwrap_err();
    assert_eq!(failure.kind, SummaryError::InvalidOutput);
    assert!(!failure.detail.contains("详细信息已隐藏"));
    assert!(failure.detail.contains("SCHEMA_INVALID"));
    assert!(failure.detail.contains("退出码：7"));
    assert!(
        failure
            .detail
            .contains("ERROR: invalid JSON schema at path $.概要")
    );
    assert!(
        failure.detail.contains(
            "error · ERROR: request failed (proxy connect error): https://proxy.example/v1"
        )
    );
    let (_, stdout_tail) = failure
        .detail
        .split_once("stdout 尾部脱敏摘要（最后 5 行）\n")
        .unwrap();
    assert_eq!(
        stdout_tail
            .lines()
            .take_while(|line| !line.is_empty())
            .collect::<Vec<_>>(),
        [
            "item.updated",
            "（未知事件类型）",
            "item.completed",
            "error · request failed (proxy connect error): https://proxy.example/v1",
            "（非 JSON 事件）"
        ]
    );
    assert!(!failure.detail.contains("private.example"));
    assert!(!failure.detail.contains("confidential output"));
    assert!(!failure.detail.contains("secret-api-token"));
    assert!(!failure.detail.contains("笔记优先事项"));
    let log = fs::read_to_string(paths.root.join("bubo-codex.log")).unwrap();
    assert!(failure.detail.contains("bubo-codex.log 尾部"));
    for entry in ["SCHEMA_INVALID", "codex-cli 0.173.0", "退出码：7"] {
        assert!(log.contains(entry), "{entry}");
    }
    for private in [
        "secret-api-token",
        "private.example",
        "confidential output",
        "笔记优先事项",
        "stdout 错误事件尾部",
        "stdout 尾部脱敏摘要",
        "https://proxy.example/v1",
        "invalid JSON schema at path",
    ] {
        assert!(!log.contains(private), "{private}");
    }
    let file_mode = fs::metadata(paths.root.join("bubo-codex.log"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(file_mode & 0o777, 0o600);
    store
        .set_summary_failure(data.meeting.id, &failure.to_string(), Some(&failure.detail))
        .unwrap();
    drop(store);
    let mut reopened = Store::open(path.join("meeting.sqlite3"), path.join("audio")).unwrap();
    assert_eq!(
        reopened.summary_error_detail(data.meeting.id).unwrap(),
        Some(failure.detail)
    );
    reopened.set_summary(data.meeting.id, None).unwrap();
    assert_eq!(
        reopened.summary_error_detail(data.meeting.id).unwrap(),
        None
    );
}

#[test]
fn rejects_oversized_summary_without_schema_retry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (_, data) = database(path, &[3000]);
    let codex = fake(
        path,
        CHATGPT,
        r#"dd if=/dev/zero of="$output" bs=1024 count=13 2>/dev/null"#,
    );
    let error = codex.generate(&data).unwrap_err();
    assert_eq!(error.kind, SummaryError::OutputTooLarge);
    assert!(error.detail.contains("OUTPUT_TOO_LARGE"));
    assert_eq!(
        fs::read_to_string(path.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}
