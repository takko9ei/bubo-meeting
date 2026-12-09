"""MLX side of the benchmark. Run only inside the benchmark venv."""
import json
import sys
import time
from pathlib import Path

MODELS = (
    ("Qwen/Qwen3-ASR-1.7B", "7278e1e70fe206f11671096ffdd38061171dd6e5"),
    ("Qwen/Qwen3-ForcedAligner-0.6B", "c7cbfc2048c462b0d63a45797104fc9db3ad62b7"),
)


def model_paths(local_only):
    from huggingface_hub import snapshot_download

    return [
        snapshot_download(
            repo_id, revision=revision, local_files_only=local_only,
            allow_patterns=["*.json", "*.safetensors", "*.txt", "*.model"],
            token=False,
        )
        for repo_id, revision in MODELS
    ]


def infer(source, language, output, glossary):
    import mlx.core as mx
    from mlx_qwen3_asr import transcribe
    from mlx_qwen3_asr.audio import load_audio_np
    from mlx_qwen3_asr.forced_aligner import ForcedAligner

    # The pinned release exposes lazy loaders. Preload the same cached instances
    # transcribe() uses, so the clock covers recognition and alignment.
    from mlx_qwen3_asr.load_models import _ModelHolder
    from mlx_qwen3_asr.transcribe import _TokenizerHolder

    model_path, aligner_path = model_paths(local_only=True)
    model, _ = _ModelHolder.get(model_path, dtype=mx.float16)
    mx.eval(model.parameters())
    _TokenizerHolder.get(_ModelHolder.get_resolved_path(model_path, dtype=mx.float16))
    aligner = ForcedAligner(model_path=aligner_path)
    aligner._ensure_loaded()
    aligner_model, _ = _ModelHolder.get(aligner_path, dtype=mx.float16)
    mx.eval(aligner_model.parameters())
    audio = load_audio_np(source)
    if language == "ja":
        import nagisa  # noqa: F401. Require the Japanese tokenizer to import successfully.

    started = time.perf_counter()
    result = transcribe(
        audio, model=model_path, language=language, forced_aligner=aligner,
        return_timestamps=True, context=", ".join(glossary),
    )
    elapsed = time.perf_counter() - started
    Path(output).write_text(
        json.dumps({"text": result.text, "segments": result.segments, "inference_s": elapsed}),
        encoding="utf-8",
    )


if __name__ == "__main__":
    if sys.argv[1:] == ["download"]:
        import mlx.core as mx
        import nagisa  # noqa: F401

        if not mx.metal.is_available():
            raise RuntimeError("MLX GPU unavailable")
        model_paths(local_only=False)
    else:
        infer(*sys.argv[1:], json.load(sys.stdin))
