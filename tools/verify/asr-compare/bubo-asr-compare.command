#!/bin/sh
# Bubo Meeting 本机 ASR 对比。首次下载约 10 GB，建议准备 15 GB 可用磁盘。
# 下载 Qwen3-ASR-1.7B、Qwen3-ForcedAligner-0.6B、Whisper large-v3-turbo 权重和
# CoreML 编码器、中英日公开样本、MLX Python 依赖。所有文件写入桌面验证目录。
# Python 依赖仅进入验证目录内的 venv。无需安装 Homebrew 包、Rust 或 ffmpeg。
# 自备 WAV 和参考文本只在本机评测。纪要冒烟须单独确认且仅发送公开样本的英文转录。
set -eu

if [ "${1:-}" = "--dry-run" ] && [ "$#" -eq 1 ]; then
    cat <<'PLAN'
1. 检查 Apple Silicon、Python 3、打包内的 CoreML whisper-cli 和纪要冒烟程序。
2. 创建 ~/Desktop/bubo-verify-results/asr-compare-work/ 和 asr-compare-input/。
3. 下载并校验 sherpa-onnx 四人中文 WAV、LibriSpeech 英文 WAV、FLEURS 日文 dev 包（取一条）。
4. 在工作目录建 venv，从 PyPI 安装 mlx-qwen3-asr 与日文分词等依赖。
5. 在工作目录下载两组模型（约 10 GB，预留 15 GB），解压 Whisper CoreML 编码器。
6. 逐条转成 16 kHz 单声道 PCM WAV，两个引擎分别运行，计 CER/WER、RTF、峰值 RSS 与参考词起点误差。
7. 经确认后用同一 Rust 纪要引擎和本机 ChatGPT 登录态对公开英文样本转录稿冒烟。
8. 在桌面验证目录写 asr-compare.json 与 asr-compare.md。单项失败登记，继续其他项目。
PLAN
    exit 0
fi
if [ "$#" -ne 0 ]; then
    printf '%s\n' '用法：bubo-asr-compare.command [--dry-run]' >&2
    exit 2
fi

umask 077
# Finder does not inherit package-manager paths from the user's interactive shell.
PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$HOME/.npm-global/bin:$HOME/.volta/bin:${PATH:-/usr/bin:/bin}"
export PATH
SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
OUT="$HOME/Desktop/bubo-verify-results"
mkdir -p "$OUT/asr-compare-work" "$OUT/asr-compare-input"
printf '%s\n' '首次运行下载约 10 GB，建议有 15 GB 可用磁盘。' \
    '自备样本放在桌面 bubo-verify-results/asr-compare-input/，格式为 xxx.zh.wav / xxx.zh.txt（或 .ja、.en）。'

if ! command -v python3 >/dev/null 2>&1; then
    printf '%s\n' '{"status":"failed","reason":"找不到 Python 3，无法启动验证"}' > "$OUT/asr-compare.json"
    printf '%s\n' '# Bubo ASR 对比' '' '找不到 Python 3，无法启动验证。' > "$OUT/asr-compare.md"
    exit 1
fi

exec python3 -B "$SCRIPT_DIR/compare.py" "$OUT"
