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
                "camera_dropped_frames": 0,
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
        del broken["report"]["series"]["camera_dropped_frames"]
        self.assertTrue(any("camera_dropped_frames" in text for text in checks.check_raw_series(broken)))


if __name__ == "__main__":
    unittest.main()
