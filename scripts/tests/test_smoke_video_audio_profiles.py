"""Проверки `smoke_checks_video_record` для сценариев `video-audio-profiles` и `video-audio-clap` (сессия 04)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

from smoke_checks_video_record import check_video_audio_profiles, video_audio_profiles_notes  # noqa: E402


class VideoAudioProfilesCheckTests(unittest.TestCase):
    def test_accepts_valid_four_clip_report(self) -> None:
        result = {
            "status": "passed",
            "report": {
                "kind": "video-audio-profiles",
                "clips_total": 4,
                "clips_passed": 4,
                "clips_failed": 0,
                "cpu_video_frame_copies": 0,
                "bluetooth_sco_activated_unexpectedly": False,
                "clips": [
                    {
                        "label": "vendor_aac_mp4",
                        "actual_backend": "AudioRecordCamcorder",
                        "container": "mp4_aac",
                        "requested_source": "Auto",
                        "actual_source": "Auto",
                        "fell_back_to_built_in": False,
                        "bluetooth_hfp_warning": False,
                        "a2dp_before": True,
                        "a2dp_during": True,
                        "a2dp_after": True,
                        "bluetooth_sco_on": False,
                        "timestamps_available": 90,
                        "file_size_bytes": 5_000_000,
                        "file_path": "/sdcard/.../vendor_aac_mp4.mp4",
                    }
                ],
                "violations": [],
            },
        }
        self.assertEqual(check_video_audio_profiles(result), [])
        notes = video_audio_profiles_notes(result)
        self.assertTrue(any("clips=4/4" in line for line in notes))

    def test_rejects_unexpected_sco_or_failed_clip(self) -> None:
        bad = {
            "status": "passed",
            "report": {
                "kind": "video-audio-clap",
                "clips_total": 2,
                "clips_passed": 1,
                "clips_failed": 1,
                "cpu_video_frame_copies": 0,
                "bluetooth_sco_activated_unexpectedly": True,
                "violations": [],
            },
        }
        problems = check_video_audio_profiles(bad)
        self.assertTrue(any("Bluetooth SCO" in p for p in problems))
        self.assertTrue(any("1" in p for p in problems))


if __name__ == "__main__":
    unittest.main()
