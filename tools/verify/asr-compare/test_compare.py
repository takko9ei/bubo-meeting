import json
import sys
import tempfile
import wave
import unittest
from pathlib import Path
from unittest.mock import patch

import compare
from metrics import error_rate, onset_error, whisper_words


class MetricsTests(unittest.TestCase):
    def test_cer_and_wer(self):
        self.assertEqual(error_rate("測試，Ａ。", "測試a", "zh")["value"], 0)
        self.assertEqual(error_rate("カタカナ　です。", "カタカナです", "ja")["value"], 0)
        self.assertEqual(error_rate("Don't say that!", "DON’T SAY THIS", "en")["value"], 1 / 3)

    def test_dtw_word_starts_and_independent_reference(self):
        words = whisper_words([{"tokens": [
            {"text": "[_BEG_]", "t_dtw": 0}, {"text": "  contra", "t_dtw": 15},
            {"text": "ct", "t_dtw": 17}, {"text": " test", "t_dtw": 32},
            {"text": " missing", "t_dtw": -1},
        ]}])
        self.assertEqual(words, [("contract", 150), ("test", 320), ("missing", None)])
        metrics = onset_error(
            [{"word": "contract", "start_ms": 110}, {"word": "test", "start_ms": 300},
             {"word": "missing", "start_ms": 350}],
            words,
        )
        self.assertEqual((metrics["matched_words"], metrics["reference_words"], metrics["mae_ms"]), (2, 3, 30))


class RunnerTests(unittest.TestCase):

    def test_saved_glossary_overrides_default_including_an_empty_list(self):
        with tempfile.TemporaryDirectory() as path:
            home = Path(path)
            self.assertIn("SSQ", compare.read_glossary(home))
            settings = home / "Library/Application Support/com.takko9ei.bubo-meeting/preferences.json"
            settings.parent.mkdir(parents=True)
            for glossary in (["HRV", "晕动症"], []):
                settings.write_text(json.dumps({"glossary": glossary}), encoding="utf-8")
                self.assertEqual(compare.read_glossary(home), glossary)

    def test_independent_failures_and_no_private_payload_in_reports(self):
        secret = "private-filename-and-reference"
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            inputs = root / "asr-compare-input"
            inputs.mkdir()
            (inputs / f"{secret}.en.wav").touch()
            (inputs / f"{secret}.en.txt").write_text(secret)
            (inputs / "missing.zh.wav").touch()
            def public(sample_id, *_):
                if sample_id == compare.ZH:
                    raise compare.StageError("公开文件下载：进程退出码 22")
                return compare.Sample(sample_id, "en", root / "public.wav", "public transcript")

            def broken_setup(*_):
                raise compare.StageError("依赖下载中断")

            def evaluate(sample, engine, *_):
                if sample.id.startswith("private"):
                    raise OSError(secret)
                return {"status": "ok", "rtf": 0.17}, [
                    {"text": "public transcript", "start_ms": 0, "end_ms": 900}
                ], [], None

            with (
                patch.object(compare.platform, "system", return_value="Darwin"),
                patch.object(compare.platform, "machine", return_value="arm64"),
                patch.object(compare, "public_sample", side_effect=public),
                patch.object(compare, "normalize", side_effect=lambda sample, *_: sample),
                patch.object(compare, "setup_qwen", side_effect=broken_setup),
                patch.object(compare, "setup_whisper", return_value=True),
                patch.object(compare, "evaluate", side_effect=evaluate),
                patch.object(compare, "smoke", side_effect=AssertionError("ASR must not run summary")),
            ):
                self.assertEqual(compare.main(root), 0)
            json_report = (root / "asr-compare.json").read_text()
            md_report = (root / "asr-compare.md").read_text()
            self.assertNotIn(secret, json_report + md_report)
            self.assertNotIn("public transcript", json_report + md_report)
            report = json.loads(json_report)
            self.assertEqual(report["status"], "partial")
            self.assertEqual(report["samples"][compare.ZH]["status"], "failed")
            self.assertEqual(report["samples"]["private-001"]["status"], "failed")
            runs = {(row["sample"], row["engine"]): row["status"] for row in report["runs"]}
            self.assertEqual(runs[(compare.EN, compare.QWEN)], "skipped")
            self.assertEqual(runs[(compare.EN, compare.WHISPER)], "ok")
            self.assertEqual(runs[("private-002", compare.WHISPER)], "failed")

    def test_engine_failure_injection_records_bounded_output(self):
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            inputs = root / "asr-compare-input"
            inputs.mkdir()
            (inputs / "secret.en.wav").touch()
            (inputs / "secret.en.txt").write_text("test")
            binary = root / "fake-whisper"
            binary.write_text(f"#!{sys.executable}\n"
                              "import pathlib,sys\n"
                              "sample = pathlib.Path(sys.argv[sys.argv.index('-f')+1]).stem\n"
                              "print('old-line' + 'x' * 8000)\n"
                              "print('diagnostic stdout for ' + sample)\n"
                              "print('error: could not load encoder for ' + sample, file=sys.stderr)\n"
                              "sys.exit(1)\n")
            binary.chmod(0o755)

            def normalize(sample, *_):
                sample.duration_s = 1
                return sample

            with (
                patch.object(compare.platform, "system", return_value="Darwin"),
                patch.object(compare.platform, "machine", return_value="arm64"),
                patch.dict(compare.PUBLIC, {compare.EN: compare.PUBLIC[compare.EN]}, clear=True),
                patch.object(compare, "public_sample", return_value=compare.Sample(compare.EN, "en", root / "public.wav", "test")),
                patch.object(compare, "normalize", side_effect=normalize),
                patch.object(compare, "setup_qwen", side_effect=compare.StageError("MLX unavailable")),
                patch.object(compare, "setup_whisper", return_value=(binary, root / "missing-model")),
            ):
                self.assertEqual(compare.main(root), 1)
            report = json.loads((root / "asr-compare.json").read_text())
            public, private = [row for row in report["runs"] if row["engine"] == compare.WHISPER]
            self.assertEqual(public["returncode"], 1)
            self.assertIn("could not load encoder", public["reason"])
            self.assertIn("error: could not load encoder", public["stderr_tail"])
            self.assertIn("diagnostic stdout for public", public["stdout_tail"])
            self.assertNotIn("old-line", public["stdout_tail"])
            self.assertGreater(public["peak_rss_bytes"], 0)
            self.assertNotIn("stderr_tail", private)
            self.assertNotIn("secret", json.dumps(report))
            local = root / private["local_diagnostics"]
            self.assertIn("encoder for secret", local.read_text())
            self.assertEqual(local.stat().st_mode & 0o777, 0o600)

    def test_summary_timeout_leaves_asr_report_intact(self):
        import summary_check

        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            report = root / "asr-compare.json"
            report.write_text('{"status":"ok"}')
            binary = root / "bin" / "summary_smoke"
            binary.parent.mkdir()
            binary.write_text("#!/bin/sh\necho 'waiting on Codex' >&2\nexec /bin/sleep 60\n")
            binary.chmod(0o755)
            options = compare.parse_args([str(root), "--summary-smoke"])
            state = {"available_bytes": 2**30}
            with (
                patch.object(compare, "HERE", root),
                patch.object(summary_check, "SEGMENT_TIMEOUT", 1),
                patch.object(summary_check, "memory_state", return_value=state),
            ):
                self.assertEqual(compare.main(root, options), 1)
            self.assertEqual(report.read_text(), '{"status":"ok"}')
            result = json.loads((root / "summary-smoke.json").read_text())
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["segments"][0]["returncode"], -9)
            self.assertIn("waiting on Codex", result["segments"][0]["stderr_tail"])
            self.assertEqual(result["segments"][0]["memory_after"], state)

    def test_long_sample_is_exactly_600_seconds(self):
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            wav = root / "source.wav"
            with wave.open(str(wav), "wb") as audio:
                audio.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
                audio.writeframes(b"\x01\x00" * (56 * 16000))
            sample = compare.long_sample(compare.Sample(compare.ZH, "zh", wav, "中文"), root)
            with wave.open(str(sample.wav), "rb") as audio:
                self.assertEqual(audio.getnframes(), 600 * 16000)
                self.assertEqual(audio.readframes(1), b"\x01\x00")
                audio.setpos(56 * 16000)
                self.assertEqual(audio.readframes(1), bytes(2))
                audio.setpos(60 * 16000)
                self.assertEqual(audio.readframes(1), b"\x01\x00")
            self.assertEqual(sample.reference.splitlines(), ["中文"] * 10)


if __name__ == "__main__":
    unittest.main()
