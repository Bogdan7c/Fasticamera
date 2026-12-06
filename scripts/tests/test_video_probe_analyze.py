"""Тесты анализатора MP4 видеопробы 06a и проверки отчёта smoke_checks_video_probe."""

from __future__ import annotations

import unittest
from pathlib import Path
import sys

SCRIPTS_DIR = Path(__file__).resolve().parents[1]
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import smoke_checks_video_probe
import video_probe_analyze


class VideoProbeAnalyzeTests(unittest.TestCase):
    def test_valid_hlg10_and_aac_mp4_passes(self) -> None:
        streams = {
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "profile": "Main 10",
                    "pix_fmt": "yuv420p10le",
                    "color_transfer": "arib-std-b67",
                    "color_primaries": "bt2020",
                    "width": 3840,
                    "height": 2160,
                    "avg_frame_rate": "60/1",
                    "duration": "5.000",
                    "side_data_list": [{"rotation": -90}],
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "sample_rate": "48000",
                    "channels": 2,
                    "duration": "5.000",
                },
            ],
            "format": {"duration": "5.000"},
        }
        v_packets = [{"pts_time": f"{i * 0.016667:.6f}"} for i in range(10)]
        a_packets = [{"pts_time": f"{i * 0.021333:.6f}"} for i in range(10)]
        report, problems = video_probe_analyze.analyze_probe_data(
            streams, v_packets, a_packets, expect_format="hlg10", expect_audio=True, min_fps=55.0
        )
        self.assertEqual(problems, [])
        self.assertTrue(report["video"]["pts_monotonic"])
        self.assertEqual(report["video"]["rotation_degrees"], -90)
        self.assertEqual(report["audio"]["codec"], "aac")

    def test_wrong_transfer_and_non_monotonic_pts_are_flagged(self) -> None:
        streams = {
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "profile": "Main",
                    "color_transfer": "bt709",
                    "avg_frame_rate": "30/1",
                }
            ]
        }
        v_packets = [{"pts_time": "0.100"}, {"pts_time": "0.080"}]
        _, problems = video_probe_analyze.analyze_probe_data(
            streams, v_packets, [], expect_format="hlg10", expect_audio=True, min_fps=55.0
        )
        self.assertGreaterEqual(len(problems), 4)

    def test_clap_offset_estimator(self) -> None:
        audio = [(0.0, 10.0), (120.0, 2000.0), (200.0, 15.0)]
        video = [(0.0, 1.0), (100.0, 50.0), (200.0, 2.0)]
        self.assertEqual(video_probe_analyze.estimate_clap_offset_ms(audio, video), 20.0)

    def test_smoke_checks_video_probe(self) -> None:
        ok = {
            "status": "passed",
            "report": {
                "mode": "single",
                "outcome": {"outcome": "recorded"},
                "frames_submitted_to_surface": 120,
                "video_frames_encoded": 120,
                "audio": True,
                "audio_samples_encoded": 90,
            },
        }
        self.assertEqual(smoke_checks_video_probe.check_video_probe(ok), [])
        bad = {
            "status": "passed",
            "report": {
                "mode": "single",
                "outcome": {"outcome": "encoder_start_failed"},
                "frames_submitted_to_surface": 0,
                "video_frames_encoded": 0,
                "audio": False,
            },
        }
        self.assertGreater(len(smoke_checks_video_probe.check_video_probe(bad)), 0)

        unified_bad = {
            "status": "passed",
            "report": {
                "mode": "single",
                "chain_mode": "unified_video_isp",
                "unified_frames_rendered": 0,
                "outcome": {"outcome": "recorded"},
                "frames_submitted_to_surface": 120,
                "video_frames_encoded": 120,
                "audio": False,
            },
        }
        self.assertGreater(len(smoke_checks_video_probe.check_video_probe(unified_bad)), 0)
        unified_ok = {
            "status": "passed",
            "report": {
                "mode": "single",
                "chain_mode": "unified_video_isp",
                "video_denoise_profile": "video4k60",
                "unified_frames_rendered": 118,
                "outcome": {"outcome": "recorded"},
                "frames_submitted_to_surface": 120,
                "video_frames_encoded": 120,
                "audio": False,
                "format": "hlg10",
                "width": 3840,
                "height": 2160,
                "fps": 60,
            },
        }
        self.assertEqual(smoke_checks_video_probe.check_video_probe(unified_ok), [])
        notes = smoke_checks_video_probe.video_probe_notes(unified_ok)
        self.assertTrue(any("chain=unified_video_isp" in n and "unified=118" in n for n in notes), notes)


if __name__ == "__main__":
    unittest.main()
