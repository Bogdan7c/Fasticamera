"""Проверки `smoke_checks_video_lens` для сценария `video-lens-flip` (сессия 08)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import smoke_checks_video_lens  # noqa: E402


def _clean_report() -> dict:
    return {
        "status": "passed",
        "report": {
            "kind": "video-lens-flip",
            "clips_total": 2,
            "clips_passed": 2,
            "clips_failed": 0,
            "warm_promotions": 2,
            "held_transition_frames": 24,
            "front_doubled_frames": 45,
            "lens_locked_rejections": 1,
            "front_fps_actual": 30,
            "back_restored_fps": 60,
            "cpu_video_frame_copies": 0,
            "leaked_leases": 0,
            "frames_leaked": 0,
            "validation_errors": 0,
            "validation_warnings": 0,
            "violations": [],
        },
    }


class VideoLensFlipSmokeTests(unittest.TestCase):
    def test_accepts_clean_lens_flip_report(self) -> None:
        result = _clean_report()
        self.assertEqual(smoke_checks_video_lens.check_video_lens_flip(result), [])
        notes = smoke_checks_video_lens.video_lens_flip_notes(result)
        self.assertIn("clips=2/2", notes[0])
        self.assertIn("front_fps=30->back_fps=60", notes[0])
        self.assertIn("front_doubled=45", notes[0])

    def test_the_old_field_name_no_longer_satisfies_the_check(self) -> None:
        # Приложение отдаёт front_doubled_frames: отчёт со старым именем должен быть отвергнут, а не принят молча.
        result = _clean_report()
        result["report"]["front_upsampled_frames"] = result["report"].pop("front_doubled_frames")
        problems = smoke_checks_video_lens.check_video_lens_flip(result)
        self.assertEqual(len(problems), 1)
        self.assertIn("front_doubled_frames=None", problems[0])

    def test_rejects_missing_warm_upsample_blur_or_lock_rejection(self) -> None:
        result = _clean_report()
        result["report"]["warm_promotions"] = 0
        result["report"]["held_transition_frames"] = 0
        result["report"]["front_doubled_frames"] = 0
        result["report"]["lens_locked_rejections"] = 0
        result["report"]["front_fps_actual"] = 60
        problems = smoke_checks_video_lens.check_video_lens_flip(result)
        self.assertTrue(any("warm_promotions" in p for p in problems))
        self.assertTrue(any("held_transition_frames" in p for p in problems))
        self.assertTrue(any("front_doubled_frames" in p for p in problems))
        self.assertTrue(any("lens_locked_rejections" in p for p in problems))
        self.assertTrue(any("front_fps_actual" in p for p in problems))


if __name__ == "__main__":
    unittest.main()
