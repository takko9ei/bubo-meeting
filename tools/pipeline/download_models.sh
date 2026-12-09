#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
mkdir -p models samples
releases=https://github.com/k2-fsa/sherpa-onnx/releases/download
whisper_version=v1.8.3
whisper_model=${WHISPER_MODEL:-base}
if [[ ! "$whisper_model" =~ ^[a-z0-9][a-z0-9.-]*$ ]]; then
    echo "无效的 WHISPER_MODEL 模型名称" >&2
    exit 2
fi

download() {
    local url=$1 dest=$2
    if [[ ! -s "$dest" ]]; then
        curl --fail --location --retry 2 --connect-timeout 15 --output "$dest.part" "$url"
        mv -- "$dest.part" "$dest"
    fi
}

if [[ ! -s models/sherpa-onnx-pyannote-segmentation-3-0/model.onnx ]]; then
    archive=models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2
    download "$releases/speaker-segmentation-models/${archive##*/}" "$archive"
    # 只解压运行所需的模型文件。
    model_dir=models/sherpa-onnx-pyannote-segmentation-3-0
    mkdir -p "$model_dir"
    tar -xOjf "$archive" sherpa-onnx-pyannote-segmentation-3-0/model.onnx > "$model_dir/model.onnx.part"
    mv -- "$model_dir/model.onnx.part" "$model_dir/model.onnx"
fi
download "$releases/speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx" \
    models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx
download "$releases/asr-models/silero_vad.onnx" models/silero_vad.onnx
download "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$whisper_model.bin" \
    "models/ggml-$whisper_model.bin"
download "$releases/speaker-segmentation-models/0-four-speakers-zh.wav" samples/0-four-speakers-zh.wav
download "https://raw.githubusercontent.com/ggml-org/whisper.cpp/$whisper_version/samples/jfk.wav" samples/jfk.wav
