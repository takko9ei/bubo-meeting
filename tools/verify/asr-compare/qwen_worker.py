"""MLX side of the benchmark. Run only inside the benchmark venv."""
import json
import sys
import time
from pathlib import Path

ASR_MODELS = {
    "quality": ("Qwen/Qwen3-ASR-1.7B", "7278e1e70fe206f11671096ffdd38061171dd6e5"),
    "speed": ("moona3k/mlx-qwen3-asr-1.7b-8bit", "22c8abe6a6772122dda5905967d7496d1d3e8dd2"),
}
ALIGNER = ("Qwen/Qwen3-ForcedAligner-0.6B", "c7cbfc2048c462b0d63a45797104fc9db3ad62b7")


def model_paths(profile, local_only):
    from huggingface_hub import snapshot_download

    return [
        snapshot_download(
            repo_id, revision=revision, local_files_only=local_only,
            allow_patterns=["*.json", "*.safetensors", "*.txt", "*.model"],
            token=False,
        )
        for repo_id, revision in (ASR_MODELS[profile], ALIGNER)
    ]


def infer(source, language, output, profile, warmup, glossary=()):
    import mlx.core as mx
    from mlx_qwen3_asr import transcribe
    from mlx_qwen3_asr.audio import load_audio_np
    from mlx_qwen3_asr.forced_aligner import ForcedAligner

    # Use the same model and tokenizer caches as the pinned transcribe() implementation.
    from mlx_qwen3_asr.load_models import _ModelHolder
    from mlx_qwen3_asr.transcribe import _TokenizerHolder

    class TimedAligner(ForcedAligner):
        elapsed_s = 0.0
        calls = 0

        def align(self, audio, text, language):
            mx.synchronize()
            started = time.perf_counter()
            aligned = super().align(audio, text, language)
            mx.synchronize()
            self.elapsed_s += time.perf_counter() - started
            self.calls += 1
            return aligned

    load_started = time.perf_counter()
    model_path, aligner_path = model_paths(profile, local_only=True)
    model, _ = _ModelHolder.get(model_path, dtype=mx.float16)
    mx.eval(model.parameters())
    _TokenizerHolder.get(_ModelHolder.get_resolved_path(model_path, dtype=mx.float16))
    aligner = TimedAligner(model_path=aligner_path)
    aligner._ensure_loaded()
    aligner_model, _ = _ModelHolder.get(aligner_path, dtype=mx.float16)
    mx.eval(aligner_model.parameters())
    if language == "ja":
        import nagisa  # noqa: F401. Require the Japanese tokenizer to import successfully.
    mx.synchronize()
    model_load_s = time.perf_counter() - load_started

    audio = load_audio_np(source)
    # Upstream decodes and aligns ~30 s low-energy chunks sequentially. Keep the
    # allocator's free-block cache bounded on long recordings.
    if len(audio) > 120 * 16000:
        mx.set_cache_limit(512 * 1024 * 1024)
    options = dict(model=model_path, language=language or None, forced_aligner=aligner,
                   return_timestamps=True, return_chunks=True, context=", ".join(glossary))
    warmup_s = 0.0
    if warmup:
        warmup_started = time.perf_counter()
        transcribe(audio[:5 * 16000], **options)
        mx.synchronize()
        warmup_s = time.perf_counter() - warmup_started
        aligner.elapsed_s = 0.0
        aligner.calls = 0

    mx.reset_peak_memory()
    started = time.perf_counter()
    result = transcribe(audio, **options)
    mx.synchronize()
    elapsed = time.perf_counter() - started
    chunks = result.chunks or []
    Path(output).write_text(json.dumps({
        "text": result.text, "segments": result.segments,
        "inference_s": elapsed, "asr_s": elapsed - aligner.elapsed_s,
        "alignment_s": aligner.elapsed_s, "model_load_s": model_load_s, "warmup_s": warmup_s,
        "chunks": len(chunks), "aligned_chunks": aligner.calls,
        "truncated_chunks": sum(bool(chunk["truncated"]) for chunk in chunks),
        "mlx_peak_active_bytes": mx.get_peak_memory(),
    }), encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1] == "download":
        import mlx.core as mx
        import nagisa  # noqa: F401

        if not mx.metal.is_available():
            raise RuntimeError("MLX GPU unavailable")
        model_paths(sys.argv[2], local_only=False)
    else:
        _, source, language, output, profile, warmup = sys.argv
        infer(source, language, output, profile, warmup == "1", json.load(sys.stdin))
