"""Проверки `smoke_checks_video_dual_cam` для сценария `video-dual-cam` (сессия 09)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import smoke_checks_video_dual_cam  # noqa: E402


def _clean_report() -> dict:
    return {
        "status": "passed",
        "report": {
            "kind": "video-dual-cam",
            "clips_total": 2,
            "clips_passed": 2,
            "clips_failed": 0,
            "dual_cam_open_count": 1,
            "secondary_frames_imported": 380,
            "secondary_frames_rendered": 379,
            "secondary_reused_ticks": 390,
            "pip_frames_composed_display": 800,
            "pip_frames_composed_encoder": 760,
            "held_transition_frames": 18,
            "standby_promotions": 0,
            "secondary_frames_during_rear_switch": 58,
            "saw_ultrawide_during_dual_cam": True,
            "cpu_video_frame_copies": 0,
            "primary_leaked_leases": 0,
            "primary_frames_leaked": 0,
            "secondary_leaked_leases": 0,
            "secondary_frames_leaked": 0,
            "secondary_leases_leaked_on_teardown": 0,
            "validation_errors": 0,
            "validation_warnings": 0,
            "violations": [],
        },
    }


class VideoDualCamSmokeTests(unittest.TestCase):
    def test_accepts_clean_dual_cam_report(self) -> None:
        result = _clean_report()
        self.assertEqual(smoke_checks_video_dual_cam.check_video_dual_cam(result), [])
        notes = smoke_checks_video_dual_cam.video_dual_cam_notes(result)
        self.assertIn("clips=2/2", notes[0])
        self.assertIn("open_count=1", notes[0])

    def test_rejects_secondary_leak_reopen_or_missing_ultrawide(self) -> None:
        result = _clean_report()
        result["report"]["dual_cam_open_count"] = 2
        result["report"]["secondary_leaked_leases"] = 1
        result["report"]["saw_ultrawide_during_dual_cam"] = False
        result["report"]["secondary_frames_during_rear_switch"] = 0
        problems = smoke_checks_video_dual_cam.check_video_dual_cam(result)
        self.assertTrue(any("dual_cam_open_count" in p for p in problems))
        self.assertTrue(any("secondary_leaked_leases" in p for p in problems))
        self.assertTrue(any("saw_ultrawide_during_dual_cam" in p for p in problems))
        self.assertTrue(any("secondary_frames_during_rear_switch" in p for p in problems))


if __name__ == "__main__":
    unittest.main()
