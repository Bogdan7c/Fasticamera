"""Проверки `smoke_checks_video_record` для сценария `video-storage-otg` (сессия 05)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

from smoke_checks_video_record import check_video_storage_otg, video_storage_otg_notes  # noqa: E402


class VideoStorageOtgCheckTests(unittest.TestCase):
    def test_accepts_valid_internal_and_usb_reports(self) -> None:
        base_ok = {
            "status": "passed",
            "report": {
                "kind": "video-storage-otg",
                "usb_otg_unavailable_rejected": True,
                "usb_otg_tested": False,
                "usb_otg_status": "no_persisted_saf_trees",
                "clips_total": 2,
                "clips_passed": 2,
                "clips_failed": 0,
                "cpu_video_frame_copies": 0,
                "clips": [
                    {
                        "label": "dcim_mediastore_system_mp4",
                        "destination": "dcim_mediastore",
                        "muxer": "system_media_muxer",
                        "media_uri": "content://media/external/video/media/101",
                        "file_size_bytes": 1_500_000,
                        "encoded_video_frames": 120,
                        "encoded_audio_frames": 90,
                        "space_estimate_ok": True,
                        "space_free_bytes": 50_000_000_000,
                        "space_remaining_seconds": 12000,
                    },
                    {
                        "label": "rust_isom_mp4_aac",
                        "destination": "dcim_mediastore",
                        "muxer": "rust_isom_muxer",
                        "media_uri": "content://media/external/video/media/102",
                        "file_size_bytes": 1_600_000,
                        "encoded_video_frames": 120,
                        "encoded_audio_frames": 90,
                        "space_estimate_ok": True,
                        "space_free_bytes": 50_000_000_000,
                        "space_remaining_seconds": 12000,
                    },
                ],
                "violations": [],
            },
        }
        self.assertEqual(check_video_storage_otg(base_ok), [])
        notes = video_storage_otg_notes(base_ok)
        self.assertTrue(any("clips=2/2" in line for line in notes))

        usb_ok = {
            "status": "passed",
            "report": {
                **base_ok["report"],
                "usb_otg_tested": True,
                "usb_otg_status": "ready",
                "clips_total": 5,
                "clips_passed": 5,
            },
        }
        self.assertEqual(check_video_storage_otg(usb_ok), [])

    def test_rejects_unrejected_missing_usb_or_failed_clip(self) -> None:
        bad = {
            "status": "passed",
            "report": {
                "kind": "video-storage-otg",
                "usb_otg_unavailable_rejected": False,
                "usb_otg_tested": True,
                "clips_total": 5,
                "clips_passed": 4,
                "clips_failed": 1,
                "cpu_video_frame_copies": 0,
                "violations": [],
            },
        }
        problems = check_video_storage_otg(bad)
        self.assertTrue(any("USB OTG" in p for p in problems))
        self.assertTrue(any("5/5/0" in p for p in problems))


if __name__ == "__main__":
    unittest.main()
