"""Проверки `smoke_checks_video_stab` для сценариев `video-stab-probe` и `video-stab-handheld` (сессия 07)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import smoke_checks_video_stab  # noqa: E402


def _clean_report() -> dict:
    return {
        "status": "passed",
        "report": {
            "kind": "video-stab-probe",
            "clips_total": 5,
            "clips_passed": 5,
            "clips_failed": 0,
            "readout_aspect": "4:3",
            "cpu_video_frame_copies": 0,
            "leaked_leases": 0,
            "frames_leaked": 0,
            "validation_errors": 0,
            "validation_warnings": 0,
            "clips_summary": [
                "off_4k60:off:tail_timeout=0:deg=0:4000000",
                "action_4k60_ois_on:action:tail_timeout=0:deg=0:4100000",
                "action_4k60_ois_off:action:tail_timeout=0:deg=0:4100000",
                "horizon_4k60:horizon:tail_timeout=0:deg=0:4200000",
                "horizon360_1080p60:horizon:tail_timeout=0:deg=0:2200000",
            ],
            "violations": [],
        },
    }


class VideoStabSmokeTests(unittest.TestCase):
    def test_accepts_clean_five_clip_report(self) -> None:
        result = _clean_report()
        self.assertEqual(smoke_checks_video_stab.check_video_stab(result), [])
        notes = smoke_checks_video_stab.video_stab_notes(result)
        self.assertIn("clips=5/5", notes[0])
        self.assertIn("action_4k60_ois_on:0(deg=0)", notes[0])

    def test_rejects_leaked_leases_cpu_copies_degraded_and_stop_tail_timeout(self) -> None:
        result = _clean_report()
        result["report"]["leaked_leases"] = 2
        result["report"]["cpu_video_frame_copies"] = 1
        result["report"]["clips_summary"][1] = "action_4k60_ois_on:action:tail_timeout=1:deg=40:4100000"
        problems = smoke_checks_video_stab.check_video_stab(result)
        self.assertTrue(any("leaked_leases" in p for p in problems))
        self.assertTrue(any("cpu_video_frame_copies" in p for p in problems))
        self.assertTrue(any("stop_tail_timeouts" in p for p in problems))
        self.assertTrue(any("stabilizer_degraded_frames" in p for p in problems))


if __name__ == "__main__":
    unittest.main()
