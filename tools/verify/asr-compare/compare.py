#!/usr/bin/env python3
"""Run the Apple Silicon comparison and write a shareable, text-free metrics report."""
import fcntl
import hashlib
import json
import math
import os
import platform
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import wave
import zipfile
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

from metrics import error_rate, onset_error, peak_rss, units, whisper_words

HERE = Path(__file__).resolve().parent
REFERENCES = HERE / "references"
QWEN = "qwen3-asr-1.7b-mlx+forcedaligner-0.6b"
WHISPER = "whisper-large-v3-turbo-coreml"
ENGINES = (QWEN, WHISPER)
ZH = "sherpa-four-speakers-zh"
EN = "librispeech-1089-134686-0000"
JA = "fleurs-ja-dev-10411584430488337925"
FLEURS_MEMBER = "dev/10411584430488337925.wav"
WHISPER_WEIGHTS = "ggml-large-v3-turbo.bin"
COREML_MODEL = "ggml-large-v3-turbo-encoder.mlmodelc"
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


class StageError(Exception):
    """Only fixed, shareable descriptions and numeric exit codes."""


def command(args, stage, *, timeout, env=None, stdin=None, capture=False):
    try:
        process = subprocess.Popen(
            args, env=env, cwd=env["TMPDIR"] if env else None,
            stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE if capture else subprocess.DEVNULL,
            stderr=subprocess.PIPE, start_new_session=True,
        )
        with process:
            try:
                stdout, stderr = process.communicate(input=stdin, timeout=timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt):
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.communicate()
                raise
        result = subprocess.CompletedProcess(args, process.returncode, stdout, stderr)
    except FileNotFoundError:
        raise StageError(f"{stage}：找不到所需的程序") from None
    except subprocess.TimeoutExpired:
        raise StageError(f"{stage}：超时") from None
    if result.returncode != 0:
        raise StageError(f"{stage}：进程退出码 {result.returncode}")
    return result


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
    if language not in {"zh", "ja", "en"}:
        raise StageError("自备样本文件名须以 .zh.wav、.ja.wav 或 .en.wav 结尾")
    reference = path.with_suffix(".txt")
    if not reference.is_file():
        raise StageError("缺少对应的 UTF-8 参考文本 TXT")
    return Sample(sample_id, language, path, reference.read_text(encoding="utf-8-sig"))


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


def setup_qwen(work, env):
    venv = work / "venv"
    python = venv / "bin" / "python"
    command([sys.executable, "-m", "venv", str(venv)], "准备验证 venv", timeout=240, env=env)
    dependencies = [
        "mlx-qwen3-asr==0.4.4", "mlx==0.32.5", "nagisa==0.3.2",
        "numpy==2.5.5", "huggingface-hub==2.6.0",
    ]
    command(
        [str(python), "-m", "pip", "--disable-pip-version-check", "install",
         "--only-binary=:all:", "--index-url", "https://pypi.org/simple", *dependencies],
        "安装 MLX 与日文分词依赖（arm64 wheels）", timeout=1800, env=env,
    )
    command([str(python), str(HERE / "qwen_worker.py"), "download"],
            "检查 MLX 并下载 Qwen 权重与对齐器", timeout=7350, env=env)
    return python


def setup_whisper(work, env):
    binary = HERE / "bin" / "whisper-cli"
    if not os.access(binary, os.X_OK):
        raise StageError("缺少打包的 arm64 CoreML whisper-cli")
    weights = download(
        work / WHISPER_WEIGHTS, WHISPER_HF + WHISPER_WEIGHTS,
        "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69", env,
    )
    def complete_encoder(directory):
        required = ("coremldata.bin", "model.mil", "weights/weight.bin")
        return all((directory / name).is_file() and (directory / name).stat().st_size > 0 for name in required)

    encoder = work / COREML_MODEL
    if not complete_encoder(encoder):
        filename = COREML_MODEL + ".zip"
        archive = download(
            work / filename, WHISPER_HF + filename,
            "84bedfe895bd7b5de6e8e89a0803dfc5addf8c0c5bc4c937451716bf7cf7988a", env,
        )
        with tempfile.TemporaryDirectory(dir=work, prefix="encoder-") as staging:
            with zipfile.ZipFile(archive) as bundle:
                files = [item for item in bundle.namelist() if item.startswith(COREML_MODEL + "/")]
                bundle.extractall(staging, files)
            extracted = Path(staging) / COREML_MODEL
            if not complete_encoder(extracted):
                raise StageError("CoreML 压缩包中找不到编译好的编码器")
            if encoder.exists():
                shutil.rmtree(encoder)
            extracted.rename(encoder)
        archive.unlink()
    return binary, weights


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


def evaluate(sample, engine, settings, temporary, env, reference_words, glossary):
    output = temporary / f"{sample.id}-{engine}.json"
    output.unlink(missing_ok=True)
    stdin = None
    if engine == QWEN:
        args = [str(settings), str(HERE / "qwen_worker.py"), str(sample.wav), sample.language, str(output)]
        stdin = json.dumps(glossary).encode("utf-8")
    else:
        binary, weights = settings
        args = [
            str(binary), "-m", str(weights), "-f", str(sample.wav), "-l", sample.language,
            "-nfa", "-dtw", "large.v3.turbo", "-ojf", "-of", str(output.with_suffix("")),
        ]
        if glossary:
            args.extend(["--prompt", ", ".join(glossary)])
    started = time.perf_counter()
    process = command(["/usr/bin/time", "-l", *args], "引擎推理", timeout=3600, env=env, stdin=stdin)
    wall = time.perf_counter() - started
    stderr = process.stderr.decode("utf-8", errors="replace")
    data = json.loads(output.read_text(encoding="utf-8", errors="replace"))
    result = {"audio_s": sample.duration_s, "process_wall_s": wall, "peak_rss_bytes": peak_rss(stderr)}
    warnings = []
    if engine == QWEN:
        inference = data["inference_s"]
        text = data["text"]
        aligned = data["segments"] or []
        turns = [
            {"text": word["text"], "start_ms": round(word["start"] * 1000), "end_ms": round(word["end"] * 1000)}
            for word in aligned
        ]
        if not turns and text.strip():
            warnings.append("Qwen 未返回词时间戳")
        words = [(turn["text"], turn["start_ms"]) for turn in turns]
    else:
        if "Core ML model loaded" not in stderr:
            raise StageError("Whisper 日志未确认 CoreML 已加载")
        match = re.search(r"^bubo_inference_seconds=([0-9.]+)$", stderr, re.MULTILINE)
        inference = float(match[1]) if match else None
        segments = data["transcription"]
        turns = whisper_turns(segments)
        text = " ".join(turn["text"] for turn in turns)
        words = whisper_words(segments) if reference_words else []
    if inference is None or not math.isfinite(inference) or inference <= 0:
        inference = None
        warnings.append("缺少有效推理计时")
    if result["peak_rss_bytes"] is None:
        warnings.append("缺少 /usr/bin/time -l 峰值 RSS")
    timing = onset_error(reference_words, words) if reference_words else None
    if timing and timing["matched_words"] == 0:
        warnings.append("参考对齐没有匹配到带时间戳的词")
    result.update(
        status="warning" if warnings else "ok", warnings=warnings,
        inference_s=inference, rtf=inference / sample.duration_s if inference is not None else None,
        error_rate=error_rate(sample.reference, text, sample.language), word_onset_error=timing,
    )
    return result, turns


def optional_smoke(turns, source, env):
    binary = HERE / "bin" / "summary_smoke"
    if not os.access(binary, os.X_OK):
        return {"status": "failed", "reason": "缺少打包的 Rust 纪要冒烟程序"}
    if not turns:
        return {"status": "skipped", "reason": "没有带时间戳的公开英文转录稿"}
    try:
        agreed = input("将公开英文样本转录文本发送至 Codex 云端进行纪要冒烟？输入 y 确认，回车跳过 [y/N] ").lower().strip()
    except EOFError:
        agreed = ""
    if agreed != "y":
        return {"status": "skipped", "reason": "未确认发送公开英文转录文本"}
    result = command(
        [str(binary)], "纪要冒烟", timeout=660, env=env, capture=True,
        stdin=json.dumps(turns).encode("utf-8"),
    )
    return {**json.loads(result.stdout), "sample": EN, "transcript_source": source}


def failure(error):
    if isinstance(error, StageError):
        reason = str(error)
    else:
        # OS/decoder exceptions can contain filenames or data. Share only the error class.
        reason = f"本机数据读取或处理失败（{type(error).__name__}）"
    return {"status": "failed", "reason": reason}


def step(label, action):
    print(label, flush=True)
    try:
        return action(), {"status": "ok"}
    except Exception as error:
        result = failure(error)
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


def compare(work, inputs, temporary, results):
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
    try:
        reference_words = json.loads((REFERENCES / "en.words.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        results["setup"]["word_reference"] = failure(error)
        reference_words = None

    samples = []
    for sample_id in PUBLIC:
        sample, status = step(
            f"准备公开样本 {sample_id}",
            lambda: normalize(public_sample(sample_id, work, temporary, env), temporary, env),
        )
        results["samples"][sample_id] = {"kind": "public", **status}
        if sample:
            samples.append(sample)
    private_paths = sorted(path for path in inputs.iterdir() if path.is_file() and path.suffix.lower() == ".wav")
    for index, path in enumerate(private_paths, 1):
        sample_id = f"private-{index:03}"
        sample, status = step(
            f"准备自备样本 {sample_id}",
            lambda: normalize(private_sample(sample_id, path), temporary, env),
        )
        results["samples"][sample_id] = {"kind": "private", **status}
        if sample:
            samples.append(sample)

    smoke_turns, smoke_source = [], None
    for engine, setup in zip(ENGINES, (setup_qwen, setup_whisper)):
        settings, status = step(f"准备 {engine}", lambda: setup(work, env))
        results["setup"][engine] = status
        for sample in samples:
            row = {"sample": sample.id, "language": sample.language, "engine": engine}
            if settings is None:
                row.update(status="skipped", reason="引擎准备失败")
            else:
                outcome, status = step(
                    f"评测 {sample.id} / {engine}",
                    lambda: evaluate(sample, engine, settings, temporary, env,
                                     reference_words if sample.id == EN else None, glossary),
                )
                row.update(status)
                if outcome:
                    metrics, turns = outcome
                    row.update(metrics)
                    if sample.id == EN and turns and not smoke_turns and not glossary:
                        smoke_turns, smoke_source = turns, engine
            results["runs"].append(row)
    for row in results["runs"]:
        results["samples"][row["sample"]]["language"] = row["language"]

    if not smoke_turns and reference_words:
        smoke_turns = [{"text": word["word"], "start_ms": word["start_ms"], "end_ms": word["end_ms"]}
                       for word in reference_words]
        smoke_source = "public_librispeech_reference"
    smoke, status = step("纪要冒烟（仅公开英文转录）", lambda: optional_smoke(smoke_turns, smoke_source, env))
    results["summary_smoke"] = smoke if smoke is not None else status


def report(results):
    def number(value):
        return "—" if value is None else f"{value:.3f}"

    lines = [
        "# Bubo ASR 对比", "", f"起始 UTC 时间 {results['started_at']}", f"整体状态 **{results['status']}**",
        "", "峰值 RSS 单位为字节。RTF 为含词时间戳的推理耗时除以音频秒数，进程耗时另列。",
        "词起点误差仅对有独立参考对齐的词计算，报告匹配数和平均绝对误差。", "",
        "| 样本 | 语言 | 引擎 | 状态 | CER/WER | 音频秒 | 推理秒 | 进程秒 | RTF | 峰值 RSS | 字词起点平均误差 |",
        "| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |",
    ]
    for row in results["runs"]:
        error_rate_data = row.get("error_rate")
        accuracy = "—" if error_rate_data is None else f"{error_rate_data['name']} {error_rate_data['value']:.1%}"
        timing = row.get("word_onset_error")
        alignment = "—" if timing is None else f"{number(timing['mae_ms'])} ms ({timing['matched_words']}/{timing['reference_words']})"
        cells = [row["sample"], row["language"], row["engine"], row["status"], accuracy,
                 *(number(row.get(key)) for key in ("audio_s", "inference_s", "process_wall_s", "rtf")),
                 str(row.get("peak_rss_bytes") or "—"), alignment]
        lines.append("| " + " | ".join(cells) + " |")
    lines.extend(["", "## 执行详情", ""])
    for label, value in {**results["setup"], **results["samples"]}.items():
        lines.append(f"- {label} · {value['status']}" + (f" · {value['reason']}" if "reason" in value else ""))
    for row in results["runs"]:
        details = [row["reason"]] if "reason" in row else row.get("warnings", [])
        for detail in details:
            lines.append(f"- {row['sample']} / {row['engine']} · {detail}")
    if "glossary_terms" in results:
        lines.extend(["", f"两个引擎使用的术语数 {results['glossary_terms']}。"])
    lines.extend(["", "## 纪要冒烟", ""])
    smoke = results["summary_smoke"]
    lines.append(f"- 状态 {smoke['status']}" + (f" · {smoke['reason']}" if "reason" in smoke else ""))
    if "transcript_source" in smoke:
        lines.append(f"- 转录来源 {smoke['transcript_source']}")
    if "elapsed_s" in smoke:
        schema = {True: "通过", False: "失败", None: "未取得输出"}[smoke["schema_valid"]]
        lines.append(f"- 耗时 {number(smoke['elapsed_s'])} 秒 · Schema {schema}")
    if "references" in smoke:
        references = smoke["references"]
        lines.append(f"- 引用核实 {references['verified']}/{references['total']} · "
                     f"有未核实或无引用的条目 {references['items_with_unverified_or_missing_references']}")
        lines.append("- 结构 " + " · ".join(f"{section} {count}" for section, count in smoke["sections"].items()))
    return "\n".join(lines) + "\n"


def main(out):
    work = out / "asr-compare-work"
    inputs = out / "asr-compare-input"
    for path in (out, work, inputs):
        path.mkdir(parents=True, exist_ok=True)
    with (work / "run.lock").open("w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("已有一个 ASR 对比正在运行，其结果将写入桌面验证目录。", flush=True)
            return 1
        return run_and_report(out, work, inputs)


def run_and_report(out, work, inputs):
    results = {
        "version": 1, "started_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "platform": {"system": platform.system(), "arch": platform.machine(), "version": platform.mac_ver()[0]},
        "setup": {}, "samples": {}, "runs": [],
        "summary_smoke": {"status": "skipped", "reason": "未执行"},
    }
    try:
        with tempfile.TemporaryDirectory(dir=work, prefix="run-") as directory:
            compare(work, inputs, Path(directory), results)
    except KeyboardInterrupt:
        results["setup"]["run"] = {"status": "failed", "reason": "用户中断"}
    except Exception as error:
        results["setup"]["run"] = failure(error)
    statuses = [item["status"] for item in
                [*results["setup"].values(), *results["samples"].values(), *results["runs"]]]
    if not any(row["status"] in {"ok", "warning"} for row in results["runs"]):
        results["status"] = "failed"
    elif any(status != "ok" for status in statuses) or results["summary_smoke"]["status"] != "ok":
        results["status"] = "partial"
    else:
        results["status"] = "ok"
    for name, content in (
        ("asr-compare.json", json.dumps(results, ensure_ascii=False, indent=2, allow_nan=False) + "\n"),
        ("asr-compare.md", report(results)),
    ):
        report_path = out / name
        with tempfile.NamedTemporaryFile(dir=out, mode="w", encoding="utf-8", delete=False) as output:
            output.write(content)
        Path(output.name).replace(report_path)
    print(f"完成。结果已写入 {out / 'asr-compare.json'} 和 {out / 'asr-compare.md'}", flush=True)
    return 1 if results["status"] == "failed" else 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1]).resolve()))
