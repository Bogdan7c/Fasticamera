"""Тесты проверок ролика `video` (`smoke_checks_video_clips.py`): план против ffprobe-JSON, по паре на каждую проверку,
плюс реальные `ffprobe`/`ffmpeg` на синтезированных файлах (пропускаются, если инструментов нет)."""

from __future__ import annotations

import copy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import smoke_checks_video_clips as clips
from video_ui_fixtures import clip_plans, good_probe, plan


def problems_for(expect: dict, mutate=None) -> list[str]:
    probe = good_probe(expect)
    if mutate is not None:
        mutate(probe)
    parsed, plan_problems = clips.parse_plan(expect)
    assert parsed is not None, plan_problems
    return clips.probe_problems(probe, parsed, "clip")


def video_of(probe: dict) -> dict:
    return next(s for s in probe["streams"] if s["codec_type"] == "video")


def audio_of(probe: dict) -> dict:
    return next(s for s in probe["streams"] if s["codec_type"] == "audio")


class ProbeAgainstPlanTests(unittest.TestCase):
    def test_every_planned_clip_passes_its_own_good_probe(self) -> None:
        for expect in clip_plans():
            self.assertEqual(problems_for(expect), [], expect["step"])

    def test_container_brand(self) -> None:
        mov = clip_plans()[1]
        self.assertTrue(any("'qt'" in p for p in problems_for(mov, lambda pr: pr["format"]["tags"].update(major_brand="isom"))))
        mp4 = clip_plans()[0]
        self.assertTrue(any("не должен" in p for p in problems_for(mp4, lambda pr: pr["format"]["tags"].update(major_brand="qt  "))))
        self.assertTrue(any("major_brand" in p for p in problems_for(mp4, lambda pr: pr["format"].pop("tags"))))

    def test_video_codec_and_pix_fmt(self) -> None:
        sdr = clip_plans()[0]
        self.assertTrue(any("видеокодек" in p for p in problems_for(sdr, lambda pr: video_of(pr).update(codec_name="h264"))))
        self.assertTrue(any("pix_fmt" in p for p in problems_for(sdr, lambda pr: video_of(pr).update(pix_fmt="yuv420p10le"))))
        log = clip_plans()[1]
        self.assertTrue(any("pix_fmt" in p for p in problems_for(log, lambda pr: video_of(pr).update(pix_fmt="yuv420p"))))

    def test_transfer_expectations(self) -> None:
        hlg = plan("hdr", pix_fmt="yuv420p10le", transfer="hlg")
        self.assertEqual(problems_for(hlg), [])
        self.assertTrue(any("HLG" in p for p in problems_for(hlg, lambda pr: video_of(pr).pop("color_transfer"))))
        pq = plan("hdr", pix_fmt="yuv420p10le", transfer="pq")
        self.assertEqual(problems_for(pq), [])
        self.assertTrue(any("PQ" in p for p in problems_for(pq, lambda pr: video_of(pr).update(color_transfer="arib-std-b67"))))
        log = clip_plans()[1]
        self.assertTrue(any("HDR-характеристику" in p for p in problems_for(log, lambda pr: video_of(pr).update(color_transfer="smpte2084"))))
        sdr = clip_plans()[0]
        self.assertTrue(any("HDR-характеристику" in p for p in problems_for(sdr, lambda pr: video_of(pr).update(color_transfer="arib-std-b67"))))
        self.assertEqual(problems_for(sdr, lambda pr: video_of(pr).update(color_transfer="bt709")), [])

    def test_resolution(self) -> None:
        sdr = clip_plans()[0]
        self.assertTrue(any("размер" in p for p in problems_for(sdr, lambda pr: video_of(pr).update(width=1920, height=1080))))

    def test_average_fps_tolerance_and_dual_cam_ceiling(self) -> None:
        sdr = clip_plans()[0]
        self.assertEqual(problems_for(sdr, lambda pr: video_of(pr).update(avg_frame_rate="5994/100")), [])
        self.assertTrue(any("вне плана" in p for p in problems_for(sdr, lambda pr: video_of(pr).update(avg_frame_rate="30/1"))))
        self.assertTrue(any("avg_frame_rate" in p for p in problems_for(sdr, lambda pr: video_of(pr).update(avg_frame_rate="0/0"))))
        dual = clip_plans()[3]
        self.assertEqual(problems_for(dual), [])
        over_ceiling = problems_for(dual, lambda pr: video_of(pr).update(avg_frame_rate="60/1"))
        self.assertTrue(any("потолка" in p for p in over_ceiling), over_ceiling)

    def test_duration_must_be_positive(self) -> None:
        sdr = clip_plans()[0]
        def zero(pr: dict) -> None:
            video_of(pr)["duration"] = "0.000000"
            pr["format"]["duration"] = "0"
        self.assertTrue(any("длительность" in p for p in problems_for(sdr, zero)))

    def test_audio_stream_and_codec(self) -> None:
        sdr = clip_plans()[0]
        self.assertTrue(any("нет аудиодорожки" in p for p in problems_for(sdr, lambda pr: pr["streams"].remove(audio_of(pr)))))
        self.assertTrue(any("аудиокодек" in p for p in problems_for(sdr, lambda pr: audio_of(pr).update(codec_name="pcm_s24le"))))
        log = clip_plans()[1]
        self.assertTrue(any("аудиокодек" in p for p in problems_for(log, lambda pr: audio_of(pr).update(codec_name="pcm_s16le"))))

    def test_timestamps_must_be_monotonic(self) -> None:
        sdr = clip_plans()[0]
        def repeat_dts(pr: dict) -> None:
            pr["packets"][2]["dts_time"] = pr["packets"][1]["dts_time"]
        self.assertTrue(any("dts" in p for p in problems_for(sdr, repeat_dts)))
        def repeat_pts(pr: dict) -> None:
            pr["packets"][2]["pts_time"] = pr["packets"][1]["pts_time"]
        self.assertTrue(any("повторяющееся pts" in p for p in problems_for(sdr, repeat_pts)))
        self.assertTrue(any("ни одного пакета" in p for p in problems_for(sdr, lambda pr: pr.update(packets=[]))))

    def test_no_video_stream(self) -> None:
        sdr = clip_plans()[0]
        self.assertTrue(any("нет видеодорожки" in p for p in problems_for(sdr, lambda pr: pr["streams"].remove(video_of(pr)))))


class PlanParsingTests(unittest.TestCase):
    def test_complete_plan_parses(self) -> None:
        parsed, problems = clips.parse_plan(clip_plans()[3])
        self.assertEqual(problems, [])
        self.assertEqual((parsed.fps, parsed.max_fps, parsed.extension), (30, 30, ".mp4"))

    def test_malformed_plans_are_named_not_defaulted(self) -> None:
        for key, bad in (("container", "avi"), ("video_codec", "vp9"), ("transfer", "dolby"), ("fps", 0), ("width", "3840"), ("max_fps", -1)):
            broken = copy.deepcopy(clip_plans()[0])
            broken[key] = bad
            parsed, problems = clips.parse_plan(broken)
            self.assertIsNone(parsed, key)
            self.assertTrue(any(f"expect.{key}" in p for p in problems), (key, problems))
        self.assertIsNone(clips.parse_plan(None)[0])


@unittest.skipUnless(shutil.which("ffmpeg") and shutil.which("ffprobe"), "нужны ffmpeg и ffprobe")
class RealToolsTests(unittest.TestCase):
    """Те же проверки на настоящих файлах, синтезированных `ffmpeg`: инструменты ведут себя так, как мы предполагаем."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.folder = Path(tempfile.mkdtemp(prefix="fasticamera-clips-test-"))
        cls.good = cls.folder / "good.mov"
        run = lambda args: subprocess.run(["ffmpeg", "-v", "error", "-y", *args], check=True, capture_output=True)
        run(
            [
                "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", "1.5", "-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-x265-params", "bframes=3",
                "-tag:v", "hvc1", "-c:a", "pcm_s24le", "-f", "mov", str(cls.good),
            ]
        )
        cls.duplicate_pts = cls.folder / "dup.ts"
        run(
            [
                "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30", "-t", "1",
                "-vf", "setpts='if(eq(N,10),9,N)/30/TB'", "-fps_mode", "passthrough", "-c:v", "libx264", "-f", "mpegts",
                str(cls.duplicate_pts),
            ]
        )

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.folder, ignore_errors=True)

    def run_tool(self, cmd: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(cmd, capture_output=True, text=True, check=False)

    def test_log_wav_mov_matches_its_plan_and_decodes_cleanly(self) -> None:
        expect = plan("real", container="mov", pix_fmt="yuv420p10le", transfer="no_hdr_tag", audio_codec="pcm_s24le", width=320, height=240, fps=30)
        parsed, _ = clips.parse_plan(expect)
        problems, notes = clips.check_clip_file(self.good, parsed, self.run_tool)
        self.assertEqual(problems, [])
        self.assertEqual(len(notes), 1)

    def test_the_same_file_fails_a_plan_that_expects_aac_in_mp4(self) -> None:
        expect = plan("real", pix_fmt="yuv420p10le", width=320, height=240, fps=30)
        parsed, _ = clips.parse_plan(expect)
        problems, _ = clips.check_clip_file(self.good, parsed, self.run_tool)
        self.assertTrue(any("не должен" in p for p in problems), problems)
        self.assertTrue(any("аудиокодек" in p for p in problems), problems)

    def test_a_repeated_timestamp_is_caught_by_the_exact_packet_check_not_by_the_frame_grid(self) -> None:
        # Повтор метки ловит точная проверка пакетов ffprobe (pts не повторяется, dts строго растёт),
        # а не сетка кадра декодера: та сливала законные близкие сэмплы (дубль фронталки) в ложную тревогу.
        probe, failure = clips.run_probe(self.duplicate_pts, self.run_tool)
        self.assertIsNone(failure)
        streams = [item for item in probe.get("streams") or [] if isinstance(item, dict)]
        packets = [item for item in probe.get("packets") or [] if isinstance(item, dict)]
        problems = clips.timestamp_problems(packets, streams, "dup")
        self.assertTrue(any("pts" in p or "dts" in p for p in problems), problems)
        self.assertEqual(clips.decode_problems(self.good, self.run_tool, "good"), [])

    def test_two_samples_closer_than_a_frame_period_decode_cleanly(self) -> None:
        # Законный случай с телефона (переворот камеры): сэмплы в 2 мс при 30 к/с. В микросекундной шкале
        # декодирование чистое; на сетке 1/fps ffmpeg писал «non monotonically increasing dts».
        close = self.folder / "close.mov"
        subprocess.run(
            [
                "ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30", "-t", "1",
                "-vf", "setpts='if(eq(N,10),(9+0.06)/30/TB,N/30/TB)'", "-fps_mode", "passthrough",
                "-video_track_timescale", "1000000", "-c:v", "libx264", "-f", "mov", str(close),
            ],
            check=True,
            capture_output=True,
        )
        self.assertEqual(clips.decode_problems(close, self.run_tool, "close"), [])


if __name__ == "__main__":
    unittest.main()
