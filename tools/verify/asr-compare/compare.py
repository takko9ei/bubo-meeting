#!/usr/bin/env python3
"""Run the Apple Silicon comparison and write a shareable, text-free metrics report."""
import argparse
import fcntl
import hashlib
import json
import math
import os
import platform
import re
import shutil
import sys
import tarfile
import tempfile
import time
import wave
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

from metrics import error_rate, onset_error, units, whisper_words
from runner import StageError, command
from summary_check import smoke

HERE = Path(__file__).resolve().parent
REFERENCES = HERE / "references"
LOCAL_DIAGNOSTICS = "asr-compare-local-diagnostics.json"
QWEN = "qwen3-asr-1.7b-mlx+forcedaligner-0.6b"
QWEN_SPEED = "qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b"
WHISPER = "whisper-large-v3-turbo-metal"
ZH = "sherpa-four-speakers-zh"
EN = "librispeech-1089-134686-0000"
JA = "fleurs-ja-dev-10411584430488337925"
FLEURS_MEMBER = "dev/10411584430488337925.wav"
WHISPER_WEIGHTS = "ggml-large-v3-turbo.bin"
LONG_ZH = "sherpa-four-speakers-zh-600s"
ZH_RTF_TARGET = 0.5
WHISPER_HF = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/"
PUBLIC = {
    ZH: ("zh", "zh.wav",
         "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/0-four-speakers-zh.wav",
         "bedf036caed208386c67b4ef4b11f83d74dd0d420b102163a1c33cd09cde7010"),
    EN: ("en", "en.wav",
         "https://huggingface.co/datasets/podscripter-project/test-fixtures/resolve/6e1c1eced6e68bb35b1f1d89c56478229201a2f7/en/librispeech_test_clean_1089_134686_0000.wav",
         "0b1785dba56f22af426ccb25d318f7e103558fd40e1c3ab064b455dba2afae12"),
    JA: ("ja", "ja-dev.tar.gz",
         "https://huggingface.co/datasets/google/fleurs/resolve/70bb2e84b976b7e960aa89f1c648e09c59f894dd/data/ja_jp/audio/dev.tar.gz",
         "2547f19203e1272aeba99c2235326fea525d6cfb9348bafbea2c3a7929e8e441"),
}


def download(target, url, digest, env):
    def valid(path):
        if not path.is_file():
            return False
        with path.open("rb") as stream:
            return hashlib.file_digest(stream, "sha256").hexdigest() == digest

    if valid(target):
        return target
    partial = target.with_suffix(target.suffix + ".partial")
    try:
        command(
            ["/usr/bin/curl", "-q", "--fail", "--location", "--retry", "2", "--retry-all-errors", "--connect-timeout",
             "20", "--max-time", "7200", "--silent", "--show-error", "--output", str(partial), url],
            "公开文件下载", timeout=7350, env=env,
        )
        if not valid(partial):
            raise StageError("公开文件 SHA-256 校验失败")
        partial.replace(target)
    finally:
        partial.unlink(missing_ok=True)
    return target


@dataclass
class Sample:
    id: str
    language: str
    wav: Path
    reference: str
    duration_s: float = 0.0
    reference_words: Path | None = None
    reference_rttm: Path | None = None


def public_sample(sample_id, work, temporary, env):
    language, filename, url, digest = PUBLIC[sample_id]
    source = download(work / filename, url, digest, env)
    if sample_id == JA:
        with tarfile.open(source, "r:gz") as archive:
            audio = archive.extractfile(FLEURS_MEMBER)
            if audio is None:
                raise StageError("FLEURS 包中找不到指定 WAV")
            source = temporary / "fleurs.wav"
            with audio, source.open("wb") as output:
                shutil.copyfileobj(audio, output)
    return Sample(sample_id, language, source, (REFERENCES / f"{language}.txt").read_text(encoding="utf-8"))


def private_sample(sample_id, path):
    language = path.stem.rsplit(".", 1)[-1].lower()
    if language not in {"zh", "ja", "en", "mixed"}:
        raise StageError("自备样本文件名须以 .zh.wav、.ja.wav、.en.wav 或 .mixed.wav 结尾")
    reference = path.with_suffix(".txt")
    if not reference.is_file():
        raise StageError("缺少对应的 UTF-8 参考文本 TXT")
    sample = Sample(sample_id, language, path, reference.read_text(encoding="utf-8-sig"))
    for field, suffix in (("reference_words", ".words.json"), ("reference_rttm", ".rttm")):
        annotation = path.with_suffix(suffix)
        if annotation.is_file():
            setattr(sample, field, annotation)
    return sample


def normalize(sample, temporary, env):
    if not units(sample.reference, sample.language):
        raise StageError("参考文本无可评测内容")
    normalized = temporary / f"{sample.id}.wav"
    command(
        ["/usr/bin/afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1",
         str(sample.wav), str(normalized)],
        "WAV 转为 16 kHz 单声道", timeout=900, env=env,
    )
    with wave.open(str(normalized), "rb") as audio:
        if (audio.getframerate(), audio.getnchannels(), audio.getsampwidth()) != (16000, 1, 2):
            raise StageError("WAV 规格校验失败")
        sample.duration_s = audio.getnframes() / audio.getframerate()
    if not sample.duration_s:
        raise StageError("WAV 没有音频帧")
    sample.wav = normalized
    return sample


def long_sample(source, temporary):
    target = temporary / f"{LONG_ZH}.wav"
    with wave.open(str(source.wav), "rb") as audio:
        params = audio.getparams()
        frames = audio.readframes(audio.getnframes())
    gap_frames = 60 * params.framerate - params.nframes
    with wave.open(str(target), "wb") as audio:
        audio.setparams(params)
        for _ in range(10):
            audio.writeframes(frames)
            audio.writeframes(bytes(gap_frames * params.sampwidth))
    return Sample(LONG_ZH, "zh", target, "\n".join([source.reference] * 10), 600.0)


def prepare_venv(work, env, stage, dependencies):
    venv = work / "venv"
    python = venv / "bin" / "python"
    if not python.is_file():
        command([sys.executable, "-m", "venv", str(venv)], "准备验证 venv", timeout=240, env=env)
    command([str(python), "-m", "pip", "--disable-pip-version-check", "install",
             "--only-binary=:all:", "--index-url", "https://pypi.org/simple", *dependencies],
            stage, timeout=1800, env=env)
    return python


def setup_qwen(work, env):
    dependencies = [
        "mlx-qwen3-asr==0.4.4", "mlx==0.32.5", "nagisa==0.3.2",
        "numpy==2.5.5", "huggingface-hub==2.6.0",
    ]
    return prepare_venv(work, env, "安装 MLX 与日文分词依赖（arm64 wheels）", dependencies)


def setup_whisper(work, env):
    binary = HERE / "bin" / "whisper-cli"
    if not os.access(binary, os.X_OK):
        raise StageError("缺少打包的 arm64 Metal whisper-cli")
    weights = download(
        work / WHISPER_WEIGHTS, WHISPER_HF + WHISPER_WEIGHTS,
        "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69", env,
    )
    return binary, weights


def whisper_infer(binary, weights, wav, language, output, env, *, preset="large.v3.turbo", duration_ms=None, glossary=()):
    args = [str(binary), "-m", str(weights), "-f", str(wav), "-l", language,
            "-nfa", "-dtw", preset, "-ojf", "-of", str(output.with_suffix(""))]
    if duration_ms:
        args += ["-d", str(duration_ms)]
    if glossary:
        args += ["--prompt", ", ".join(glossary)]
    process = command(args, "Whisper 推理", timeout=3600, env=env)
    try:
        data = json.loads(output.read_text(encoding="utf-8", errors="replace"))
        if not isinstance(data["transcription"], list):
            raise ValueError("transcription")
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise StageError("Whisper 推理：缺少有效转录 JSON", process) from error
    return process, data


def whisper_turns(segments):
    return [
        {"text": segment["text"], "start_ms": segment["offsets"]["from"], "end_ms": segment["offsets"]["to"]}
        for segment in segments if segment["text"].strip()
    ]



def read_glossary(home):
    settings = Path(home) / "Library/Application Support/com.takko9ei.bubo-meeting/preferences.json"
    try:
        glossary = json.loads(settings.read_text(encoding="utf-8"))["glossary"]
        if not isinstance(glossary, list) or not all(isinstance(term, str) for term in glossary):
            raise ValueError("invalid glossary")
        return glossary
    except FileNotFoundError:
        bundled = HERE / "default-glossary.txt"
        source = HERE.parents[2] / "crates/bubo-core/src/default-glossary.txt"
        return (bundled if bundled.is_file() else source).read_text(encoding="utf-8").splitlines()
    except (OSError, KeyError, ValueError, TypeError):
        raise StageError("无法读取桌面应用的术语表") from None


def evaluate(sample, engine, settings, temporary, env, reference_words, warmup=False, glossary=()):
    output = temporary / f"{sample.id}-{engine}.json"
    output.unlink(missing_ok=True)
    started = time.perf_counter()
    language = "auto" if sample.language == "mixed" else sample.language
    details = {}
    warnings = []
    if engine in {QWEN, QWEN_SPEED}:
        profile = "quality" if engine == QWEN else "speed"
        args = [str(settings), str(HERE / "qwen_worker.py"), str(sample.wav),
                "" if language == "auto" else language,
                str(output), profile, str(int(warmup))]
        process = command(args, "Qwen 推理", timeout=3600, env=env,
                          stdin=json.dumps(list(glossary)).encode("utf-8"))
        try:
            data = json.loads(output.read_text(encoding="utf-8"))
            inference = data["inference_s"]
            text = data["text"]
            aligned = data["segments"] or []
            turns = [
                {"text": word["text"], "start_ms": round(word["start"] * 1000), "end_ms": round(word["end"] * 1000)}
                for word in aligned
            ]
            details.update({key: data[key] for key in ("asr_s", "alignment_s", "model_load_s", "warmup_s",
                           "chunks", "aligned_chunks", "truncated_chunks", "mlx_peak_active_bytes")})
        except (OSError, ValueError, TypeError, KeyError) as error:
            raise StageError("Qwen 推理：缺少有效转录 JSON", process) from error
        if not turns and text.strip():
            warnings.append("Qwen 未返回词时间戳")
        if details["truncated_chunks"]:
            warnings.append(f"Qwen 有 {details['truncated_chunks']} 个分片达到生成上限")
        words = [(word["text"], word["start_ms"]) for word in turns]
        details["asr_rtf"] = details["asr_s"] / sample.duration_s
        details["alignment_rtf"] = details["alignment_s"] / sample.duration_s
    else:
        binary, weights = settings
        process, data = whisper_infer(binary, weights, sample.wav, language, output, env, glossary=glossary)
        match = re.search(r"^bubo_inference_seconds=([0-9.]+)$", process.stderr_tail, re.MULTILINE)
        inference = float(match[1]) if match else None
        segments = data["transcription"]
        text = " ".join(turn["text"] for turn in whisper_turns(segments))
        turns = []
        words = whisper_words(segments, sample.language) if reference_words or sample.reference_words else []
        details["metal_active"] = ("using Metal backend" in process.stderr_head
                                   and "failed to initialize Metal backend" not in process.stderr_head)
        if not details["metal_active"]:
            warnings.append("Whisper 日志未确认 Metal 已启用")
    wall = time.perf_counter() - started
    if inference is None or not math.isfinite(inference) or inference <= 0:
        inference = None
        warnings.append("缺少有效推理计时")
    if not process.peak_rss_bytes:
        warnings.append("缺少峰值 RSS")
    if not units(text, sample.language):
        warnings.append("转录未包含可评测文字")
    timing = onset_error(reference_words, words, sample.language) if reference_words else None
    if timing and timing["matched_words"] == 0:
        warnings.append("参考对齐没有匹配到带时间戳的词")
    result = dict(details, audio_s=sample.duration_s, process_wall_s=wall, peak_rss_bytes=process.peak_rss_bytes,
                  status="warning" if warnings else "ok", warnings=warnings,
                  inference_s=inference, rtf=inference / sample.duration_s if inference is not None else None,
                  error_rate=error_rate(sample.reference, text, sample.language), word_onset_error=timing)
    if sample.language == "zh" and engine in {QWEN, QWEN_SPEED} and inference is not None:
        result["slower_stage"] = "asr" if details["asr_s"] >= details["alignment_s"] else "alignment"
        result["alignment_share"] = details["alignment_s"] / inference
        result["meets_zh_rtf_target"] = result["rtf"] <= ZH_RTF_TARGET
    return result, turns, words, output


def failure(error, private=False):
    if isinstance(error, StageError):
        return error.failure(private)
    # OS/decoder exceptions can contain filenames or data.
    return {"status": "failed", "reason": f"本机数据读取或处理失败（{type(error).__name__}）"}


def step(label, action, *, local_diagnostics=None):
    print(label, flush=True)
    try:
        return action(), {"status": "ok"}
    except Exception as error:
        result = failure(error, private=local_diagnostics is not None)
        if local_diagnostics is not None and isinstance(error, StageError) and error.output:
            local_diagnostics.append({"step": label, **error.failure()})
            result["local_diagnostics"] = LOCAL_DIAGNOSTICS
        print(result["reason"], flush=True)
        return None, result


def environment(work, temporary):
    env = os.environ.copy()
    for key in ("HF_TOKEN", "HUGGING_FACE_HUB_TOKEN", "HF_HUB_CACHE", "HF_XET_CACHE",
                "HUGGINGFACE_HUB_CACHE", "HF_ASSETS_CACHE", "HF_TOKEN_PATH",
                "PIP_EXTRA_INDEX_URL", "PIP_TARGET", "PIP_PREFIX", "PIP_USER", "PIP_LOG", "UV_CACHE_DIR"):
        env.pop(key, None)
    env.update(
        TMPDIR=str(temporary), XDG_CACHE_HOME=str(work / "cache"),
        HF_HOME=str(work / "hf"), HF_HUB_DISABLE_IMPLICIT_TOKEN="1", HF_XET_CHUNK_CACHE_SIZE_BYTES="0",
        PIP_CACHE_DIR=str(work / "pip"), PIP_CONFIG_FILE=os.devnull,
        PYTHONPYCACHEPREFIX=str(work / "pycache"), PYTHONNOUSERSITE="1",
        LC_ALL="en_US.UTF-8",
    )
    return env


def json_command(args, label, env, payload=None, timeout=900):
    stdin = payload
    if isinstance(payload, dict):
        stdin = json.dumps(payload).encode()
    output = command(args, label, env=env, timeout=timeout, stdin=stdin, capture=True)
    try:
        return json.loads(output.stdout)
    except (ValueError, TypeError) as error:
        raise StageError(f"{label}：输出 JSON 无效", output) from error


def speaker_scores(sample, python, work, env):
    binary = HERE / "bin" / "pipeline_core"
    if not os.access(binary, os.X_OK):
        raise StageError("缺少打包的 Rust 分离评测程序 pipeline_core")
    started = time.perf_counter()
    intervals = json_command([str(binary), "diarize", str(sample.wav), str(work / "diarization-models")],
                             "运行桌面分离引擎", env, timeout=1800)
    diarization_wall = time.perf_counter() - started
    scored = json_command([str(python), str(HERE / "speaker_eval.py"), "der"], "计算 DER", env,
                          {"reference": str(sample.reference_rttm), "intervals": intervals,
                           "audio_ms": round(sample.duration_s * 1000)})
    scored["metrics"]["process_wall_s"] = diarization_wall
    return intervals, scored["mapping"], scored["metrics"]


def timed_word_scores(sample, python, env, diarization, engine, turns, onsets, raw):
    assigned, mapping = None, None
    if diarization is not None:
        intervals, mapping, _ = diarization
        binary = str(HERE / "bin" / "pipeline_core")
        if engine == WHISPER:
            words = json_command([binary, "whisper-words"], "解析 Whisper 词时间轴", env, raw.read_bytes())["words"]
        else:
            words = [dict(word, speaker=None, attribution="uncertain") for word in turns]
        assigned = json_command([binary, "align"], "投影词归属", env,
                                {"words": words, "diarization_intervals": intervals})["words"]
    return json_command([str(python), str(HERE / "speaker_eval.py"), "words"], "计算词时间戳与归属", env,
                        {"reference": str(sample.reference_words), "audio_ms": round(sample.duration_s * 1000),
                         "language": sample.language, "onset": onsets, "assigned": assigned, "mapping": mapping})


def compare(work, inputs, temporary, results, options, local_diagnostics):
    env = environment(work, temporary)
    support = platform.system() == "Darwin" and platform.machine() == "arm64"
    if not support:
        results["setup"]["host"] = {"status": "failed", "reason": "实际推理需要 Apple Silicon macOS"}
        return
    results["setup"]["host"] = {"status": "ok"}
    glossary, status = step("读取桌面术语表", lambda: read_glossary(env.get("HOME", str(Path.home()))))
    results["setup"]["glossary"] = status
    glossary = glossary or []
    results["glossary_terms"] = len(glossary)
    reference_words = None
    if not options.meeting_only:
        try:
            reference_words = json.loads((REFERENCES / "en.words.json").read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            results["setup"]["word_reference"] = failure(error)

    samples = []
    for sample_id in (() if options.meeting_only else PUBLIC):
        sample, status = step(
            f"准备公开样本 {sample_id}",
            lambda: normalize(public_sample(sample_id, work, temporary, env), temporary, env),
        )
        results["samples"][sample_id] = {"kind": "public", **status}
        if not sample:
            continue
        samples.append(sample)
        if sample_id == ZH and options.long_zh:
            long, status = step("拼接 600 秒中文样本", lambda: long_sample(sample, temporary))
            results["samples"][LONG_ZH] = {"kind": "synthetic", **status}
            if long:
                samples.append(long)
    if options.long_zh and LONG_ZH not in results["samples"]:
        results["samples"][LONG_ZH] = {"kind": "synthetic", "status": "skipped", "reason": "中文源样本准备失败"}

    private_paths = sorted(path for path in inputs.iterdir() if path.is_file() and path.suffix.lower() == ".wav")
    if options.meeting_only and not private_paths:
        results["setup"]["inputs"] = {"status": "failed", "reason": "asr-compare-input 中没有 WAV"}
    for index, path in enumerate(private_paths, 1):
        sample_id = f"private-{index:03}"
        sample, status = step(
            f"准备自备样本 {sample_id}",
            lambda: normalize(private_sample(sample_id, path), temporary, env),
            local_diagnostics=local_diagnostics,
        )
        results["samples"][sample_id] = {"kind": "private", **status}
        if sample:
            samples.append(sample)
    if not samples:
        return

    eval_python = None
    diarizations = {}
    if any(sample.reference_rttm or sample.reference_words for sample in samples):
        eval_python, status = step("准备人工参考评测依赖", lambda: prepare_venv(
            work, env, "安装 DER 与词流匹配依赖", ["scipy==1.18.1", "rapidfuzz==3.14.3", "numpy==2.5.5"],
        ))
        results["setup"]["speaker_eval"] = status
        if eval_python:
            for sample in samples:
                if sample.reference_rttm:
                    value, status = step(f"评测 {sample.id} / 说话人分离",
                                         lambda: speaker_scores(sample, eval_python, work, env),
                                         local_diagnostics=local_diagnostics)
                    results["samples"][sample.id]["diarization"] = status
                    if value is not None:
                        diarizations[sample.id] = value
                        status.update(value[2])

    qwen_python, status = step("准备 Qwen MLX", lambda: setup_qwen(work, env))
    results["setup"]["qwen_mlx"] = status

    def setup_profile(profile):
        if qwen_python:
            command([str(qwen_python), str(HERE / "qwen_worker.py"), "download", profile],
                    "检查 MLX 并下载 Qwen 权重与对齐器", timeout=7350, env=env)
        return qwen_python

    engine_setups = []
    if options.qwen_profile in {"quality", "both"}:
        engine_setups.append((QWEN, lambda: setup_profile("quality")))
    if options.qwen_profile in {"speed", "both"}:
        engine_setups.append((QWEN_SPEED, lambda: setup_profile("speed")))
    engine_setups.append((WHISPER, lambda: setup_whisper(work, env)))

    for engine, setup in engine_setups:
        settings, status = step(f"准备 {engine}", setup)
        results["setup"][engine] = status if settings is not None or status["status"] != "ok" else {
            "status": "skipped", "reason": "MLX 环境准备失败"}
        for sample in samples:
            if sample.id == LONG_ZH and engine == WHISPER:
                continue
            row = {"sample": sample.id, "language": sample.language, "engine": engine}
            sample_status = results["samples"][sample.id]
            sample_status["language"] = sample.language
            private_logs = local_diagnostics if sample_status["kind"] == "private" else None
            if settings is None:
                row.update(status="skipped", reason="引擎准备失败")
            else:
                outcome, status = step(
                    f"评测 {sample.id} / {engine}",
                    lambda: evaluate(sample, engine, settings, temporary, env,
                                     reference_words if sample.id == EN else None, options.warmup, glossary),
                    local_diagnostics=private_logs,
                )
                row.update(status)
                if outcome:
                    metrics, turns, onsets, raw = outcome
                    row.update(metrics)
                    diarization = diarizations.get(sample.id)
                    if diarization is not None:
                        row["der"] = diarization[2]["der"]
                    if sample.reference_words and eval_python:
                        scored, status = step(
                            f"评测 {sample.id} / {engine} / 人工词参考",
                            lambda: timed_word_scores(sample, eval_python, env, diarization, engine, turns, onsets, raw),
                            local_diagnostics=private_logs,
                        )
                        row["evaluation"] = status
                        if scored is None:
                            row["status"] = "warning"
                            row["warnings"].append("人工词参考评测失败")
                        else:
                            row.update(scored)
            results["runs"].append(row)


def report(results):
    def number(value):
        return "—" if value is None else f"{value:.3f}"

    lines = [
        "# Bubo ASR 对比", "", f"起始 UTC 时间 {results['started_at']}", f"整体状态 **{results['status']}**",
        "", "峰值 RSS 单位为字节。RTF 为含词时间戳的推理耗时除以音频秒数，进程耗时另列。",
        "词起点误差仅对独立参考中匹配且有时间戳的词计算。DER 使用共享的桌面分离结果。", "",
        "| 样本 | 语言 | 引擎 | 状态 | CER/WER | DER | 归属 | 音频秒 | ASR 秒 | 对齐秒 | 推理秒 | 进程秒 | RTF | 峰值 RSS | MLX 峰值 | 起点 MAE |",
        "| --- | --- | --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
    ]
    for row in results["runs"]:
        error_rate_data = row.get("error_rate")
        accuracy = "—" if error_rate_data is None else f"{error_rate_data['name']} {error_rate_data['value']:.1%}"
        timing = row.get("word_onset_error")
        alignment = "—" if timing is None else f"{number(timing['mae_ms'])} ms ({timing['matched_words']}/{timing['reference_words']})"
        der = row.get("der")
        attribution = row.get("speaker_attribution", {}).get("accuracy")
        cells = [row["sample"], row["language"], row["engine"], row["status"], accuracy,
                 "—" if der is None else f"{der:.1%}", "—" if attribution is None else f"{attribution:.1%}",
                 *(number(row.get(key)) for key in ("audio_s", "asr_s", "alignment_s", "inference_s", "process_wall_s", "rtf")),
                 str(row.get("peak_rss_bytes") or "—"), str(row.get("mlx_peak_active_bytes") or "—"), alignment]
        lines.append("| " + " | ".join(cells) + " |")
    lines.extend(["", "## 执行详情", ""])
    for label, value in {**results["setup"], **results["samples"]}.items():
        lines.append(f"- {label} · {value['status']}" + (f" · {value['reason']}" if "reason" in value else ""))
        if "diarization" in value and value["diarization"]["status"] != "ok":
            lines.append(f"  - 说话人分离 · {value['diarization']['reason']}")
    for row in results["runs"]:
        details = [row["reason"]] if "reason" in row else row.get("warnings", [])
        for detail in details:
            lines.append(f"- {row['sample']} / {row['engine']} · {detail}")
        if "slower_stage" in row:
            stage = "ASR" if row["slower_stage"] == "asr" else "ForcedAligner"
            target = "达到" if row["meets_zh_rtf_target"] else "未达到"
            lines.append(f"- {row['sample']} / {row['engine']} · 耗时较多 {stage} · 对齐占 {row['alignment_share']:.1%}"
                         f" · 识别阶段 RTF {row['asr_rtf']:.3f} · {target} RTF ≤ {ZH_RTF_TARGET}")
    return "\n".join(lines) + "\n"


def atomic_write(path, content):
    with tempfile.NamedTemporaryFile(dir=path.parent, mode="w", encoding="utf-8", delete=False) as output:
        output.write(content)
    Path(output.name).replace(path)


def write_json(path, result):
    atomic_write(path, json.dumps(result, ensure_ascii=False, indent=2, allow_nan=False) + "\n")


def main(out, options=None):
    if options is None:
        options = parse_args([str(out)])
    work = out / "asr-compare-work"
    inputs = out / "asr-compare-input"
    for path in (out, work, inputs):
        path.mkdir(parents=True, exist_ok=True)
    with (work / "run.lock").open("w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("已有验证任务正在运行。", flush=True)
            return 1
        if options.summary_smoke:
            with tempfile.TemporaryDirectory(dir=work, prefix="summary-") as directory:
                env = environment(work, Path(directory))
                result, status = step("纪要冒烟（仅公开英文参考）",
                                      lambda: smoke(HERE / "bin" / "summary_smoke",
                                                    REFERENCES / "en.words.json", env))
                smoke_report = out / "summary-smoke.json"
                write_json(smoke_report, result if result is not None else status)
                print(f"纪要冒烟结果已写入 {smoke_report}", flush=True)
                return int((result or status)["status"] == "failed")
        return run_and_report(out, work, inputs, options)


def run_and_report(out, work, inputs, options):
    results = {
        "version": 2, "started_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "platform": {"system": platform.system(), "arch": platform.machine(), "version": platform.mac_ver()[0]},
        "options": {"qwen_profile": options.qwen_profile, "warmup": options.warmup, "long_zh": options.long_zh,
                    "meeting_only": options.meeting_only},
        "setup": {}, "samples": {}, "runs": [],
    }
    local_diagnostics = []
    try:
        with tempfile.TemporaryDirectory(dir=work, prefix="run-") as directory:
            compare(work, inputs, Path(directory), results, options, local_diagnostics)
    except KeyboardInterrupt:
        results["setup"]["run"] = {"status": "failed", "reason": "用户中断"}
    except Exception as error:
        results["setup"]["run"] = failure(error)
    statuses = [item["status"] for item in
                [*results["setup"].values(), *results["samples"].values(), *results["runs"]]]
    statuses.extend(item["diarization"]["status"] for item in results["samples"].values() if "diarization" in item)
    if not any(row["status"] in {"ok", "warning"} for row in results["runs"]):
        results["status"] = "failed"
    elif any(status != "ok" for status in statuses):
        results["status"] = "partial"
    else:
        results["status"] = "ok"
    write_json(out / "asr-compare.json", results)
    atomic_write(out / "asr-compare.md", report(results))
    if local_diagnostics:
        write_json(out / LOCAL_DIAGNOSTICS, {"runs": local_diagnostics})
    else:
        (out / LOCAL_DIAGNOSTICS).unlink(missing_ok=True)
    print(f"完成。结果已写入 {out / 'asr-compare.json'} 和 {out / 'asr-compare.md'}", flush=True)
    return 1 if results["status"] == "failed" else 0


def parse_args(args=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--qwen-profile", choices=("quality", "speed", "both"), default="quality",
                        help="quality 为 FP16，speed 为 8-bit，两档均输出 ForcedAligner 词时间戳")
    parser.add_argument("--warmup", action="store_true", help="计时前用同一模型处理前 5 秒，预热时间单列")
    parser.add_argument("--long-zh", action="store_true", help="追加 600 秒拼接中文样本，评测 Qwen")
    parser.add_argument("--meeting-only", action="store_true", help="只运行自备会议样本")
    parser.add_argument("--summary-smoke", action="store_true",
                        help="独立运行纪要冒烟，将公开英文参考转录发送给 Codex")
    options = parser.parse_args(args)
    if options.meeting_only and options.long_zh:
        parser.error("--meeting-only 与 --long-zh 不能同时使用")
    if options.summary_smoke and (options.meeting_only or options.long_zh or options.warmup
                                  or options.qwen_profile != "quality"):
        parser.error("--summary-smoke 请单独运行")
    return options


if __name__ == "__main__":
    os.umask(0o077)
    options = parse_args()
    sys.exit(main(options.out.resolve(), options))
