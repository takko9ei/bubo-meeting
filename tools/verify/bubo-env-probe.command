#!/bin/sh
# Bubo Meeting 本机环境探针 v1（2026-12-09）
# 只读检查，不安装任何东西，不收集密钥。结果写到桌面 bubo-verify-results/。
set -u
OUT="$HOME/Desktop/bubo-verify-results"
mkdir -p "$OUT"
LOG="$OUT/env-probe.log"
JSON="$OUT/env-probe.json"
: > "$LOG"

say() { echo "$1" | tee -a "$LOG"; }
say "=== Bubo Meeting 环境探针 $(date '+%Y-%m-%d %H:%M:%S %Z') ==="

OS_VER=$(sw_vers -productVersion 2>/dev/null || echo unknown)
OS_BUILD=$(sw_vers -buildVersion 2>/dev/null || echo unknown)
CHIP=$(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown)
RAM_BYTES=$(sysctl -n hw.memsize 2>/dev/null || echo 0)
RAM_GB=$((RAM_BYTES / 1073741824))
DISK_FREE=$(df -h "$HOME" | awk 'NR==2{print $4}')
say "macOS: $OS_VER ($OS_BUILD)"
say "芯片: $CHIP / 内存: ${RAM_GB}GB / 主目录可用磁盘: $DISK_FREE"

check_tool() {
  name="$1"; shift
  if command -v "$name" >/dev/null 2>&1; then
    ver=$("$@" 2>&1 | head -1)
    say "[有] $name: $ver" >&2
    echo "$name=present"
  else
    say "[无] $name 未安装" >&2
    echo "$name=absent"
  fi
}
R_GIT=$(check_tool git git --version)
R_PY=$(check_tool python3 python3 --version)
R_CARGO=$(check_tool cargo cargo --version)
R_NODE=$(check_tool node node --version)
R_FFMPEG=$(check_tool ffmpeg ffmpeg -version)
R_BREW=$(check_tool brew brew --version)

CODEX_STATE="absent"
if command -v codex >/dev/null 2>&1; then
  codex_probe() {
    /usr/bin/perl -MPOSIX=setpgid -e '
      my $pid = fork // die "fork: $!";
      if (!$pid) {
        setpgid(0, 0) == 0 or die "setpgid: $!";
        exec @ARGV or die "exec: $!";
      }
      setpgid($pid, $pid);
      $SIG{ALRM} = sub {
        kill "KILL", -$pid;
        waitpid($pid, 0);
        exit 124;
      };
      alarm 10;
      waitpid($pid, 0);
      my $status = $?;
      alarm 0;
      exit(($status & 127) ? 128 + ($status & 127) : $status >> 8);
    ' codex "$@" </dev/null
  }
  if CODEX_VER=$(codex_probe --version 2>&1); then
    CODEX_VER=$(printf '%s\n' "$CODEX_VER" | head -1)
  elif [ "$?" -eq 124 ]; then
    CODEX_VER="TIMEOUT（版本检查）"
  else
    CODEX_VER="版本不可用"
  fi
  if codex_probe login status >/dev/null 2>&1; then
    CODEX_LOGIN="已登录"
  elif [ "$?" -eq 124 ]; then
    CODEX_LOGIN="TIMEOUT（登录检查）"
  else
    CODEX_LOGIN="未登录或状态不可用"
  fi
  CODEX_STATE="present"
  say "[有] codex: $CODEX_VER"
  say "codex 登录状态: $CODEX_LOGIN"
else
  say "[无] codex 未在 PATH 中（可能装在其他位置）"
fi

say "--- 音频设备 ---"
system_profiler SPAudioDataType 2>/dev/null | grep -E "^\s{4,}[^ ].*:$|Default Input|Default Output|Input Channels|Output Channels|Manufacturer" | head -40 >> "$LOG"
say "(音频设备明细见日志)"

say "--- 麦克风权限（TCC，仅列状态）---"
say "提示：麦克风授权状态需在 系统设置>隐私与安全性>麦克风 中人工确认，脚本不读取 TCC 数据库。"

# JSON 汇总（手工拼装，值均为简单字符串）
cat > "$JSON" <<EOF
{
  "probe": "env-probe-v1",
  "timestamp": "$(date '+%Y-%m-%dT%H:%M:%S%z')",
  "macos": "$OS_VER",
  "macos_build": "$OS_BUILD",
  "chip": "$CHIP",
  "ram_gb": $RAM_GB,
  "disk_free_home": "$DISK_FREE",
  "tools": {
    "git": "$(echo "$R_GIT" | cut -d= -f2)",
    "python3": "$(echo "$R_PY" | cut -d= -f2)",
    "cargo": "$(echo "$R_CARGO" | cut -d= -f2)",
    "node": "$(echo "$R_NODE" | cut -d= -f2)",
    "ffmpeg": "$(echo "$R_FFMPEG" | cut -d= -f2)",
    "brew": "$(echo "$R_BREW" | cut -d= -f2)",
    "codex": "$CODEX_STATE"
  }
}
EOF

say "=== 完成 ==="
say "结果已写入: $OUT"
say "请回到 Muse 对话里说一声「跑完了」，Muse 会取回结果。"
echo ""
if [ -t 0 ]; then
  echo "按回车关闭窗口…"
  read -r _ignored || true
fi
