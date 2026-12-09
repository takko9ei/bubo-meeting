#!/bin/bash
set -euo pipefail
umask 077

fail() {
  printf 'Codex 桥接配置失败：%s\n' "$1" >&2
  exit 1
}

source_dir=$(cd -- "$(/usr/bin/dirname -- "${BASH_SOURCE[0]}")" && pwd)
schema="$source_dir/summary.schema.json"
prompt="$source_dir/summary-prompt.txt"
if [[ ! -r "$schema" || ! -r "$prompt" ]]; then
  schema="$source_dir/../../crates/bubo-core/src/summary.schema.json"
  prompt="$source_dir/../../crates/bubo-core/src/summary-prompt.txt"
fi
[[ -r "$schema" && -r "$prompt" ]] || fail '找不到纪要模板。请从完整仓库或 Bubo Meeting 应用包内运行此脚本。'

# Finder launches apps with a shorter PATH than Terminal's login shell.
codex_path=$(type -P codex || true)
if [[ "$codex_path" != /* || ! -x "$codex_path" ]]; then
  login_env=$(/usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' 5 /bin/zsh -lc \
    'printf "\n__BUBO_CODEX__=%s\n__BUBO_PATH__=%s\n" "$(command -v codex)" "$PATH"') \
    || fail '无法在 5 秒内读取登录 shell。请检查终端的 zsh 配置后重试。'
  codex_path=$(printf '%s\n' "$login_env" | /usr/bin/sed -n 's/^__BUBO_CODEX__=//p' | /usr/bin/tail -n 1)
  PATH=$(printf '%s\n' "$login_env" | /usr/bin/sed -n 's/^__BUBO_PATH__=//p' | /usr/bin/tail -n 1)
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

work_dir=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/bubo-codex.XXXXXXXX") \
  || fail '无法创建临时目录。'
config_tmp=""
cleanup() {
  /bin/rm -rf -- "$work_dir"
  if [[ -n "$config_tmp" ]]; then /bin/rm -f -- "$config_tmp"; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cd -- "$work_dir"
run_codex() {
  local seconds=$1
  shift
  /usr/bin/perl -e 'alarm shift; exec @ARGV or die $!;' "$seconds" "$codex_path" "$@"
}
run_codex 5 --version > version.txt 2>&1 \
  || fail 'Codex 版本检查失败或超时。请在终端运行 codex --version 检查安装。'
version_pattern='^(codex-cli|OpenAI Codex) v?[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}(-(alpha|beta|rc)\.[0-9]{1,5})?$'
version=$(/usr/bin/grep -E "$version_pattern" version.txt | /usr/bin/head -n 1) \
  || fail 'Codex 未返回可识别的版本。请检查安装。'

config_dir="$HOME/Library/Application Support/com.takko9ei.bubo-meeting"
/bin/mkdir -p -- "$config_dir" || fail '无法创建 Bubo Meeting 应用配置目录。'
config_tmp=$(/usr/bin/mktemp "$config_dir/.codex-bridge.XXXXXXXX") || fail '无法创建桥接配置。'
/bin/cat > setup.js <<'JXA'
ObjC.import('Foundation');

function run(args) {
  if (args[0] === 'bridge') {
    return JSON.stringify({ path: args[1], path_env: args[2], version: args[3] }, null, 2);
  }
  const data = $.NSFileManager.defaultManager.contentsAtPath(args[1]);
  const text = $.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding);
  const summary = JSON.parse(ObjC.unwrap(text));
  const arrays = ['议题', '观点', '结论', '待办', '未决问题'];
  if (typeof summary?.概要?.内容 !== 'string' || !summary.概要.内容.trim() ||
      !Array.isArray(summary.概要.时间戳) ||
      !summary.概要.时间戳.some(span => span.开始毫秒 === 0 && span.结束毫秒 === 8000) ||
      !arrays.every(key => Array.isArray(summary[key]))) {
    throw Error('Invalid summary');
  }
}
JXA
/usr/bin/osascript -l JavaScript setup.js bridge "$codex_path" "$PATH" "$version" > "$config_tmp" 2>/dev/null \
  || fail '无法生成桥接配置 JSON。'
/bin/mv -f -- "$config_tmp" "$config_dir/codex-bridge.json" || fail '无法写入桥接配置。'
config_tmp=""

if ! run_codex 5 login status > status.txt 2>&1 ||
   ! /usr/bin/grep -iqE '^Logged in using ChatGPT[[:space:]]*$' status.txt; then
  fail '已写入桥接配置，登录检查未通过。请运行 codex login，使用 ChatGPT 登录后再次运行脚本。'
fi

printf '已保存桥接配置（%s）。正在发送公开英文样本，验证 Codex 纪要…\n' "$version"
/bin/cat "$prompt" > smoke.txt
/bin/cat >> smoke.txt <<'SAMPLE'

整理这一批公开会议资料（每行一个 JSON 记录）：
{"来源":"转录","开始毫秒":0,"结束毫秒":8000,"发言人":"Alex","内容":"We agreed to publish the documentation on Friday. Alex will check the examples before publication."}
SAMPLE
run_codex 300 exec --skip-git-repo-check --ephemeral --ignore-user-config --ignore-rules \
  --sandbox read-only -c 'approval_policy="never"' -c 'model_provider="openai"' \
  -c 'features.shell_tool=false' -c 'web_search="disabled"' --json \
  --output-schema "$schema" --output-last-message "$work_dir/answer.json" - \
  < smoke.txt > stdout.txt 2> stderr.txt \
  || fail '已写入桥接配置，公开样本纪要调用失败或超时。请检查网络与 Codex 账号后重试。'
[[ -s answer.json && $(/usr/bin/wc -c < answer.json) -le 12288 ]] \
  || fail '已写入桥接配置，公开样本纪要为空或超过大小限制。'
/usr/bin/osascript -l JavaScript setup.js validate "$work_dir/answer.json" >/dev/null 2>&1 \
  || fail '已写入桥接配置，公开样本纪要未通过格式和引用检查。'
printf 'Codex 桥接配置成功。公开英文样本纪要验证通过，请回到 Bubo Meeting 的设置页重新检查。\n'
