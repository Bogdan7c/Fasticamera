"""Проверки результата сценария ``raw-series`` (denoise 01)."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import smoke_checks_raw_series as checks  # noqa: E402


def good_result() -> dict:
    return {
        "scenario": "raw-series",
        "status": "passed",
        "report": {
            "refusal": None,
            "series": {
                "series_id": "20261129-183012_cam2",
                "directory": "/x/raw-series/20261129-183012_cam2",
                "outcome": "годна",
                "frames_written": 180,
                "frames_skipped": 0,
                "reader_pool_exhaustions": 0,
                "camera_lost_frames": {"counted": 0},
                "timing": {"span_ms": 2983.0, "frames_per_second": 60.0},
                "usable": True,
            },
        },
    }


class RawSeriesChecksTest(unittest.TestCase):
    def test_good_series_has_no_problems_and_a_note_with_the_directory(self) -> None:
        self.assertEqual(checks.check_raw_series(good_result()), [])
        notes = checks.raw_series_notes(good_result())
        self.assertEqual(len(notes), 1)
        self.assertIn("180 кадров", notes[0])
        self.assertIn("60.0 к/с", notes[0])
        self.assertIn("/x/raw-series/20261129-183012_cam2", notes[0])
        self.assertIn("исчерпаний пула 0, потерь камеры 0", notes[0])

    def test_note_names_pool_exhaustions_and_camera_losses_as_separate_numbers(self) -> None:
        result = good_result()
        result["report"]["series"]["reader_pool_exhaustions"] = 1
        result["report"]["series"]["camera_lost_frames"] = {"counted": 3}
        self.assertEqual(checks.check_raw_series(result), [])
        notes = checks.raw_series_notes(result)
        self.assertIn("исчерпаний пула 1, потерь камеры 3", notes[0])

    def test_refusal_unusable_series_and_empty_series_are_each_a_problem(self) -> None:
        refused = good_result()
        refused["report"]["refusal"] = "не хватило места"
        refused["report"]["series"] = None
        problems = checks.check_raw_series(refused)
        self.assertTrue(any("не хватило места" in text for text in problems), problems)

        unusable = good_result()
        unusable["report"]["series"]["usable"] = False
        unusable["report"]["series"]["outcome"] = "отменена"
        self.assertTrue(any("отменена" in text for text in checks.check_raw_series(unusable)))

        empty = good_result()
        empty["report"]["series"]["frames_written"] = 0
        self.assertTrue(any("нет записанных кадров" in text for text in checks.check_raw_series(empty)))

    def test_missing_counter_is_a_problem(self) -> None:
        broken = good_result()
        del broken["report"]["series"]["reader_pool_exhaustions"]
        self.assertTrue(any("reader_pool_exhaustions" in text for text in checks.check_raw_series(broken)))

    def test_uncounted_or_malformed_camera_losses_are_a_problem_not_a_zero(self) -> None:
        for losses in ("not_counted", None, 0, {"counted": "0"}):
            broken = good_result()
            broken["report"]["series"]["camera_lost_frames"] = losses
            problems = checks.check_raw_series(broken)
            self.assertTrue(any("camera_lost_frames" in text for text in problems), (losses, problems))
        uncounted = good_result()
        uncounted["report"]["series"]["camera_lost_frames"] = "not_counted"
        self.assertIn("потери камеры не считались", checks.raw_series_notes(uncounted)[0])


if __name__ == "__main__":
    unittest.main()
