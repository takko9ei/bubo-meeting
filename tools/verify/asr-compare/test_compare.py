import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import compare
from metrics import error_rate, onset_error, peak_rss, whisper_words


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
        self.assertEqual(peak_rss("     3200  maximum resident set size\n"), 3200)
        self.assertIsNone(peak_rss("missing"))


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
                ]

            def smoke(turns, source, _):
                self.assertNotEqual(turns[0]["text"], "public transcript")
                self.assertEqual(source, "public_librispeech_reference")
                return {"status": "skipped", "reason": "未确认发送"}

            with (
                patch.object(compare.platform, "system", return_value="Darwin"),
                patch.object(compare.platform, "machine", return_value="arm64"),
                patch.object(compare, "public_sample", side_effect=public),
                patch.object(compare, "normalize", side_effect=lambda sample, *_: sample),
                patch.object(compare, "setup_qwen", side_effect=broken_setup),
                patch.object(compare, "read_glossary", return_value=[secret]),
                patch.object(compare, "setup_whisper", return_value=True),
                patch.object(compare, "evaluate", side_effect=evaluate),
                patch.object(compare, "optional_smoke", side_effect=smoke),
            ):
                self.assertEqual(compare.main(root), 0)
            json_report = (root / "asr-compare.json").read_text()
            md_report = (root / "asr-compare.md").read_text()
            self.assertNotIn(secret, json_report + md_report)
            self.assertNotIn("public transcript", json_report + md_report)
            report = json.loads(json_report)
            self.assertEqual(report["status"], "partial")
            self.assertEqual(report["glossary_terms"], 1)
            self.assertEqual(report["samples"][compare.ZH]["status"], "failed")
            self.assertEqual(report["samples"]["private-001"]["status"], "failed")
            runs = {(row["sample"], row["engine"]): row["status"] for row in report["runs"]}
            self.assertEqual(runs[(compare.EN, compare.QWEN)], "skipped")
            self.assertEqual(runs[(compare.EN, compare.WHISPER)], "ok")
            self.assertEqual(runs[("private-002", compare.WHISPER)], "failed")


if __name__ == "__main__":
    unittest.main()
