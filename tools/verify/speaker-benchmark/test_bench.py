import json
from pathlib import Path
import unittest

from bench import SAMPLE_RATE, score_intervals, summarize
from prepare_ami import select_window


class SpeakerScoringTest(unittest.TestCase):
    def test_label_permutation_has_zero_error(self):
        reference = [("a", 0, 6), ("b", 6, 10)]
        hypothesis = [("group-2", 0, 6), ("group-1", 6, 10)]
        result = score_intervals(reference, hypothesis, 10)
        self.assertEqual(result["der"], 0.0)
        self.assertEqual(result["predicted_count"], 2)

    def test_overlap_and_silence_keep_miss_and_false_alarm_separate(self):
        reference = [("a", 10, 30), ("b", 20, 40)]
        hypothesis = [("x", 10, 30), ("y", 24, 45)]
        result = score_intervals(reference, hypothesis, 50)
        self.assertEqual(result["reference_speaker_samples"], 40)
        self.assertEqual(result["miss_samples"], 4)
        self.assertEqual(result["false_alarm_samples"], 5)
        self.assertEqual(result["confusion_samples"], 0)
        self.assertEqual(result["overlap_audio_samples"], 10)
        self.assertEqual(result["silence_audio_samples"], 20)
        self.assertAlmostEqual(result["der"], 9 / 40)

    def test_merged_speakers_and_split_single_speaker_both_count_as_confusion(self):
        one = [("a", 0, 20)]
        two = [("x", 0, 10), ("y", 10, 20)]
        split = score_intervals(one, two, 20)
        merged = score_intervals(two, one, 20)
        self.assertEqual(split["reference_count"], 1)
        self.assertEqual(split["predicted_count"], 2)
        self.assertEqual(merged["reference_count"], 2)
        self.assertEqual(merged["predicted_count"], 1)
        self.assertEqual(split["confusion_samples"], 10)
        self.assertEqual(merged["confusion_samples"], 10)
        self.assertEqual(merged["miss_samples"], 0)

    def test_uses_global_assignment_rather_than_largest_local_pair(self):
        reference = [("a", 0, 17), ("b", 17, 25)]
        hypothesis = [("x", 0, 9), ("y", 9, 17), ("x", 17, 25)]
        result = score_intervals(reference, hypothesis, 25)
        self.assertEqual(result["confusion_samples"], 9)

    def test_overlapping_intervals_of_one_label_are_not_two_speakers(self):
        reference = [("a", 0, 8), ("a", 4, 12)]
        hypothesis = [("x", 0, 12)]
        result = score_intervals(reference, hypothesis, 13)
        self.assertEqual(result["reference_speaker_samples"], 12)
        self.assertEqual(result["reference_count"], 1)
        self.assertEqual(result["overlap_audio_samples"], 0)

    def test_timing_summary_weights_both_error_and_runtime_by_duration(self):
        short = score_intervals([("a", 0, 10)], [], 10)
        long = score_intervals([("a", 0, 50)], [("x", 0, 50)], 50)
        result = summarize([{**short, "wall_s": 10 / SAMPLE_RATE, "sample_count": 10},
                            {**long, "wall_s": 20 / SAMPLE_RATE, "sample_count": 50}])
        self.assertEqual(result["correct_counts"], 1)
        self.assertEqual(result["count_mae"], 0.5)
        self.assertAlmostEqual(result["micro_der"], 1 / 6)
        self.assertAlmostEqual(result["rtf"], 0.5)

    def test_synth_splits_keep_distinct_phrases_and_single_speaker_controls(self):
        recipes = json.loads(Path(__file__).with_name("fixtures.json").read_text())
        phrases = []
        for meetings in recipes.values():
            counts = sorted(len({turn[0] for turn in meeting["turns"]}) for meeting in meetings)
            self.assertEqual(counts, [1, 1, 2, 2, 3])
            self.assertTrue(any(turn[1] < 0 for meeting in meetings for turn in meeting["turns"]))
            phrases.append({turn[3] for meeting in meetings for turn in meeting["turns"]})
        self.assertFalse(phrases[0] & phrases[1])

    def test_public_window_selection_uses_reference_and_clips_to_excerpt(self):
        reference = [("a", 119 * SAMPLE_RATE, 134 * SAMPLE_RATE),
                     ("b", 140 * SAMPLE_RATE, 159 * SAMPLE_RATE)]
        start, selected = select_window(reference, 200 * SAMPLE_RATE)
        self.assertEqual(start, 120)
        self.assertEqual(selected, [("a", 0, 14 * SAMPLE_RATE),
                                    ("b", 20 * SAMPLE_RATE, 35 * SAMPLE_RATE)])


if __name__ == "__main__":
    unittest.main()
