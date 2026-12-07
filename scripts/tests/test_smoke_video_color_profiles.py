"""Проверки `smoke_checks_video_record` для сценария `video-color-profiles` (сессия 03)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import smoke_checks_video_record  # noqa: E402


class VideoColorProfilesSmokeTests(unittest.TestCase):
    def test_accepts_clean_four_clip_report(self) -> None:
        result = {
            "status": "passed",
            "report": {
                "kind": "video-color-profiles",
                "clips_total": 4,
                "clips_passed": 4,
                "clips_failed": 0,
                "view_assist_verified": True,
                "cpu_video_frame_copies": 0,
                "clips": [
                    {
                        "label": "hlg10_4k60",
                        "color": "Hdr10Hlg",
                        "view_assist": "flat_log",
                        "encoded_video_frames": 90,
                        "file_size_bytes": 12_000_000,
                        "file_path": "video_color_profiles/hlg10_4k60.mp4",
                    }
                ],
                "violations": [],
            },
        }
        self.assertEqual(smoke_checks_video_record.check_video_color_profiles(result), [])
        notes = smoke_checks_video_record.video_color_profiles_notes(result)
        self.assertIn("clips=4/4", notes[0])

    def test_rejects_unverified_view_assist_or_cpu_copies(self) -> None:
        result = {
            "status": "passed",
            "report": {
                "kind": "video-color-profiles",
                "clips_total": 4,
                "clips_passed": 3,
                "clips_failed": 1,
                "view_assist_verified": False,
                "cpu_video_frame_copies": 2,
                "violations": ["pq10 failed"],
            },
        }
        problems = smoke_checks_video_record.check_video_color_profiles(result)
        self.assertTrue(any("cpu_video_frame_copies" in p for p in problems))
        self.assertTrue(any("view_assist_verified" in p for p in problems))
        self.assertTrue(any("3" in p for p in problems))


if __name__ == "__main__":
    unittest.main()
