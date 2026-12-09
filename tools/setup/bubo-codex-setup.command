#!/bin/bash
set +x
set -euo pipefail
umask 077

fail() {
  printf 'Codex 桥接配置失败：%s\n' "$1" >&2
  exit 1
}

run_bounded() {
  /usr/bin/perl -MPOSIX=setpgid -e '
    my $seconds = shift;
    my $pid = fork // die "fork: $!";
    if (!$pid) {
      setpgid(0, 0) == 0 or die "setpgid: $!";
      exec @ARGV or die "exec: $!";
    }
    setpgid($pid, $pid);
    sub stop {
      kill "KILL", -$pid;
      waitpid($pid, 0);
      exit $_[0];
    }
    $SIG{ALRM} = sub { stop(124) };
    $SIG{INT} = sub { stop(130) };
    $SIG{TERM} = sub { stop(143) };
    alarm $seconds;
    waitpid($pid, 0);
    my $status = $?;
    alarm 0;
    exit(($status & 127) ? 128 + ($status & 127) : $status >> 8);
  ' "$@"
}

check_timeout() {
  if [[ "$1" = 124 ]]; then fail "TIMEOUT：$2超过 $3 秒。"; fi
}

source_dir=$(cd -- "$(/usr/bin/dirname -- "${BASH_SOURCE[0]}")" && pwd)
if [[ -r "$source_dir/summary.schema.json" ]]; then
  templates="$source_dir"
  command_templates="$source_dir"
else
  templates="$source_dir/../../crates/bubo-core/src"
  command_templates="$templates/codex"
fi
schema="$templates/summary.schema.json"
prompt="$templates/summary-prompt.txt"
args_template="$command_templates/summary-args.json"
login_probe="$command_templates/login-env.sh"
[[ -r "$schema" && -r "$prompt" && -r "$args_template" && -r "$login_probe" ]] \
  || fail '找不到纪要模板。请从完整仓库或 Bubo Meeting 应用包内运行此脚本。'

work_dir=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/bubo-codex.XXXXXXXX") \
  || fail '无法创建临时目录。'
config_tmp=""
# shellcheck disable=SC2329 # Used by the EXIT trap.
cleanup() {
  /bin/rm -rf -- "$work_dir"
  if [[ -n "$config_tmp" ]]; then /bin/rm -f -- "$config_tmp"; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Finder launches apps with a shorter PATH than Terminal's login shell.
codex_path=$(type -P codex || true)
if [[ "$codex_path" != /* || ! -x "$codex_path" ]]; then
  run_bounded 5 /bin/zsh -lc "$(/bin/cat "$login_probe")" </dev/null > "$work_dir/login-env" 2>/dev/null \
    || fail '无法在 5 秒内读取登录 shell。请检查终端的 zsh 配置后重试。'
  codex_path=""
  while IFS= read -r -d '' field; do
    case "$field" in
      BUBO_ENV_V1) ;;
      *) continue ;;
    esac
    while IFS= read -r -d '' field && [[ -n "$field" ]]; do
      case "$field" in
        CODEX=*) codex_path="${field#*=}" ;;
        PATH=*) PATH="${field#*=}" ;;
        HTTP_PROXY=*|HTTPS_PROXY=*|ALL_PROXY=*|NO_PROXY=*|http_proxy=*|https_proxy=*|all_proxy=*|no_proxy=*)
          export "${field?}" ;;
      esac
    done
    break
  done < "$work_dir/login-env"
  /bin/rm -f -- "$work_dir/login-env"
fi
[[ "$codex_path" == /* && -f "$codex_path" && -x "$codex_path" ]] \
  || fail '找不到可执行的 Codex CLI。请安装 Codex，并确认在终端能运行 codex --version。'
# The app uses absolute PATH entries from a private working directory.
IFS=: read -r -a captured_bins <<< "$PATH"
execution_path=""
for bin in "${captured_bins[@]}"; do
  if [[ "$bin" == /* ]]; then
    execution_path="${execution_path:+$execution_path:}$bin"
  fi
done
[[ -n "$execution_path" ]] || fail '没有可用的绝对 PATH 条目。请检查终端 PATH。'
export PATH="$execution_path"
unset OPENAI_API_KEY CODEX_API_KEY OPENAI_BASE_URL

proxy_injected=否
for name in HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY http_proxy https_proxy all_proxy no_proxy; do
  if [[ ${!name+x} ]]; then proxy_injected=是; break; fi
done
printf '代理变量已注入：%s\n' "$proxy_injected"

cd -- "$work_dir"
run_bounded 10 "$codex_path" --version </dev/null > version.txt 2>&1 || {
  check_timeout "$?" 'Codex 版本检查' 10
  fail 'Codex 版本检查失败。请在终端运行 codex --version 检查安装。'
}
version_pattern='^(codex-cli|OpenAI Codex) v?[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}(-(alpha|beta|rc)\.[0-9]{1,5})?$'
version=$(/usr/bin/grep -E "$version_pattern" version.txt | /usr/bin/head -n 1) \
  || fail 'Codex 未返回可识别的版本。请检查安装。'

config_dir="$HOME/Library/Application Support/com.takko9ei.bubo-meeting"
/bin/mkdir -p -- "$config_dir" || fail '无法创建 Bubo Meeting 应用配置目录。'
/bin/cat > setup.js <<'JXA'
ObjC.import('Foundation');

function readJSON(path) {
  const data = $.NSFileManager.defaultManager.contentsAtPath(path);
  const text = $.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding);
  return JSON.parse(ObjC.unwrap(text));
}

function run(args) {
  if (args[0] === 'bridge') {
    const proxy_env = {};
    const env = $.NSProcessInfo.processInfo.environment;
    for (const name of ['HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY',
                        'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy']) {
      const value = ObjC.unwrap(env.objectForKey(name));
      if (typeof value === 'string') proxy_env[name] = value;
    }
    return JSON.stringify({ path: args[1], path_env: args[2], version: args[3],
      proxy_env, summary_profile: args[4] || null }, null, 2);
  }
  if (args[0] === 'profiles' || args[0] === 'args') {
    const template = readJSON(args[1]);
    const profiles = ['default', ...template.filter(arg => typeof arg !== 'string').map(arg => arg.drop_from)];
    if (args[0] === 'profiles') return profiles.join('\n');
    const selected = profiles.indexOf(args[2]);
    if (selected < 0) throw Error('Unknown summary profile');
    const result = [];
    for (const arg of template) {
      if (typeof arg === 'string') result.push(arg);
      else if (selected < profiles.indexOf(arg.drop_from)) result.push(...arg.args);
    }
    return result.join('\n');
  }
  const summary = readJSON(args[1]);
  const arrays = ['议题', '观点', '结论', '待办', '未决问题'];
  if (typeof summary?.title !== 'string' || !summary.title.trim() ||
      Array.from(summary.title.trim()).length > 20 || /[\r\n]/.test(summary.title) ||
      typeof summary?.概要?.内容 !== 'string' || !summary.概要.内容.trim() ||
      !Array.isArray(summary.概要.时间戳) ||
      !summary.概要.时间戳.some(span => span.开始毫秒 === 0 && span.结束毫秒 === 8000) ||
      !arrays.every(key => Array.isArray(summary[key]))) {
    throw Error('Invalid summary');
  }
}
JXA

save_bridge() {
  config_tmp=$(/usr/bin/mktemp "$config_dir/.codex-bridge.XXXXXXXX") || fail '无法创建桥接配置。'
  /usr/bin/osascript -l JavaScript setup.js bridge "$codex_path" "$PATH" "$version" "$1" > "$config_tmp" 2>/dev/null \
    || fail '无法生成桥接配置 JSON。'
  /bin/mv -f -- "$config_tmp" "$config_dir/codex-bridge.json" || fail '无法写入桥接配置。'
  config_tmp=""
}

run_bounded 10 "$codex_path" login status </dev/null > status.txt 2>&1 || {
  login_exit=$?
  save_bridge ''
  check_timeout "$login_exit" 'Codex 登录检查' 10
  fail '已写入桥接配置，登录检查未通过。请运行 codex login，使用 ChatGPT 登录后再次运行脚本。'
}
if ! /usr/bin/grep -iqE '^Logged in using ChatGPT[[:space:]]*$' status.txt; then
  save_bridge ''
  fail '已写入桥接配置，登录检查未通过。请运行 codex login，使用 ChatGPT 登录后再次运行脚本。'
fi

printf '已找到 Codex（%s）。正在发送公开英文样本，验证 Codex 纪要…\n' "$version"
/bin/cp -- "$schema" schema.json
/bin/cat "$prompt" > input.txt
/bin/cat >> input.txt <<'SAMPLE'

整理这一批会议资料（每行一个 JSON 记录）：
{"来源":"转录","开始毫秒":0,"结束毫秒":8000,"发言人":"Alex","内容":"We agreed to publish the documentation on Friday. Alex will check the examples before publication."}
SAMPLE

profiles=$(/usr/bin/osascript -l JavaScript setup.js profiles "$args_template" 2>/dev/null) \
  || fail '无法读取候选参数组。'
while IFS= read -r profile; do
  case "$profile" in
    default) label='默认参数' ;;
    user_config) label='去掉 --ignore-user-config' ;;
    default_sandbox) label='再去掉 --sandbox read-only' ;;
    default_provider) label='再去掉 model_provider 覆盖' ;;
    *) fail '未知候选参数组。' ;;
  esac
  printf '测试参数组 %s（每组最多 300 秒）…\n' "$label"
  args_text=$(/usr/bin/osascript -l JavaScript setup.js args "$args_template" "$profile" 2>/dev/null) \
    || fail '无法读取候选参数。'
  args=()
  while IFS= read -r arg; do args+=("$arg"); done <<< "$args_text"
  /bin/rm -f -- answer.json
  if run_bounded 300 "$codex_path" "${args[@]}" < input.txt > stdout.txt 2> stderr.txt; then
    if [[ -s answer.json && $(/usr/bin/wc -c < answer.json) -le 12288 ]] &&
      /usr/bin/osascript -l JavaScript setup.js validate "$work_dir/answer.json" >/dev/null 2>&1; then
      save_bridge "$profile"
      printf '参数组 %s 验证通过，已保存桥接配置。请回到 Bubo Meeting 的设置页重新检查。\n' "$label"
      exit 0
    fi
    printf '参数组 %s 失败，纪要未通过格式和引用检查。\n' "$label"
  else
    smoke_exit=$?
    if [[ "$smoke_exit" = 124 ]]; then
      printf '参数组 %s 超时（TIMEOUT，300 秒）。\n' "$label"
    else
      printf '参数组 %s 失败，Codex 退出码 %s。\n' "$label" "$smoke_exit"
    fi
  fi
done <<< "$profiles"
save_bridge ''
fail '所有参数组均未通过。已保存 PATH 和代理环境，可在应用内重试并查看错误详情。'
