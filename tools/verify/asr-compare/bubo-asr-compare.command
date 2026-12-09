#!/bin/sh
# ASR runs locally. --summary-smoke explicitly sends only the bundled public English reference to Codex.
set -eu

if [ "${1:-}" = "--dry-run" ] && [ "$#" -eq 1 ]; then
    cat <<'PLAN'
1. 检查 Apple Silicon、Python 3、打包内的 Metal whisper-cli。
2. 创建 ~/Desktop/bubo-verify-results/asr-compare-work/ 和 asr-compare-input/。
3. 下载并校验公开样本，安装本地 MLX 依赖并缓存已选模型。
4. 统一成 16 kHz 单声道 PCM WAV，记录两个引擎的 CER/WER、RTF、峰值 RSS 和词起点误差。
5. --qwen-profile both 对照 FP16 与 8-bit，--long-zh 追加 600 秒中文，--warmup 单列预热。
6. 自备会议有人工 RTTM 或词时间轴时，评测 DER、词起点误差和归属准确率。
7. 写入 asr-compare.json 与 asr-compare.md；自备录音诊断写入本地专用 JSON。
8. --summary-smoke 单独运行，仅发送公开英文参考给 Codex，写入 summary-smoke.json。
PLAN
    exit 0
fi

umask 077
# Finder does not inherit package-manager paths from the user's interactive shell.
PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$HOME/.npm-global/bin:$HOME/.volta/bin:${PATH:-/usr/bin:/bin}"
export PATH
SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
OUT="$HOME/Desktop/bubo-verify-results"

if ! command -v python3 >/dev/null 2>&1; then
    mkdir -p "$OUT"
    if [ "${1:-}" = "--summary-smoke" ]; then
        printf '%s\n' '{"status":"failed","reason":"找不到 Python 3"}' > "$OUT/summary-smoke.json"
    else
        printf '%s\n' '{"status":"failed","reason":"找不到 Python 3"}' > "$OUT/asr-compare.json"
        printf '%s\n' '# Bubo ASR 对比' '' '找不到 Python 3，无法启动验证。' > "$OUT/asr-compare.md"
    fi
    printf '%s\n' '找不到 Python 3，无法启动验证。' >&2
    exit 1
fi

exec python3 -B "$SCRIPT_DIR/compare.py" "$OUT" "$@"
