"""Юнит-тесты проверок и уборки smoke-сценария `video`: у каждой проверки есть проходящая и проваливающаяся фикстура."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import smoke_checks_video_ui
from video_ui_fixtures import STILL_URIS, VIDEO_URIS, FakeDevice, PACKAGE, fresh, row_text


def problems_of(result: dict) -> list[str]:
    return smoke_checks_video_ui.check_video_ui(result)


class ReportCheckTests(unittest.TestCase):
    def test_clean_report_passes(self) -> None:
        self.assertEqual(problems_of(fresh()), [])

    def test_a_step_that_did_not_pass_or_did_not_explain_itself_fails(self) -> None:
        failed = fresh()
        failed["report"]["steps"][2]["passed"] = False
        self.assertTrue(any("record_sdr_pause_still_zoom" in p for p in problems_of(failed)))

        mute = fresh()
        mute["report"]["steps"][4]["detail"] = "  "
        self.assertTrue(any("пустой detail" in p for p in problems_of(mute)))

        # Счётчик 7/7 без записей шагов больше не убеждает.
        counters_only = fresh()
        del counters_only["report"]["steps"]
        self.assertTrue(any(p.startswith("steps:") for p in problems_of(counters_only)))

        short = fresh()
        short["report"]["steps_total"] = 6
        short["report"]["steps_passed"] = 6
        self.assertTrue(any("ожидалось 7/7" in p for p in problems_of(short)))

    def test_ui_budget_and_overlay_counters(self) -> None:
        slow = fresh()
        slow["report"]["ui_gpu_time_p95_ms"] = 9.0
        self.assertTrue(any("ui_gpu_time_p95_ms" in p for p in problems_of(slow)))
        refused = fresh()
        refused["report"]["input_refusals"] = 2
        self.assertTrue(any("input_refusals" in p for p in problems_of(refused)))
        silent = fresh()
        silent["report"]["overlay_frames_drawn"] = 0
        self.assertTrue(any("overlay_frames_drawn" in p for p in problems_of(silent)))

    def test_vvl_warnings_fail_a_debug_run(self) -> None:
        errors = fresh()
        errors["report"]["validation"]["errors"] = 1
        self.assertTrue(any("validation.errors" in p for p in problems_of(errors)))
        warnings = fresh()
        warnings["report"]["validation"]["warnings"] = 3
        self.assertTrue(any("validation.warnings" in p for p in problems_of(warnings)))
        lying = fresh()
        lying["report"]["validation_outcome"] = "not_applicable"
        self.assertTrue(any("ожидалось 'clean'" in p for p in problems_of(lying)))

    def test_release_run_states_vvl_not_applicable_explicitly(self) -> None:
        release = fresh()
        release["report"]["validation"] = {"mode": "disabled", "errors": 0, "warnings": 0}
        release["report"]["validation_outcome"] = "not_applicable"
        self.assertEqual(problems_of(release), [])
        notes = smoke_checks_video_ui.video_ui_notes(release)
        self.assertTrue(any("VVL не применимо" in note for note in notes), notes)

        silent = fresh()
        silent["report"]["validation"] = {"mode": "disabled", "errors": 0, "warnings": 0}
        silent["report"]["validation_outcome"] = "clean"
        self.assertTrue(any("ожидалось 'not_applicable'" in p for p in problems_of(silent)))

        missing = fresh()
        del missing["report"]["validation_outcome"]
        self.assertTrue(any("validation_outcome" in p for p in problems_of(missing)))

        debug_notes = smoke_checks_video_ui.video_ui_notes(fresh())
        self.assertTrue(any("VVL clean" in note for note in debug_notes), debug_notes)

    def test_clips_and_stills_are_required(self) -> None:
        few = fresh()
        few["report"]["recorded_uris"] = few["report"]["recorded_uris"][:2]
        self.assertTrue(any("recorded_uris" in p for p in problems_of(few)))

        no_plan = fresh()
        del no_plan["report"]["clips"]
        self.assertTrue(any(p.startswith("clips:") for p in problems_of(no_plan)))

        mismatched = fresh()
        mismatched["report"]["clips"][1]["uri"] = VIDEO_URIS[0]
        self.assertTrue(any("не совпадает с recorded_uris" in p for p in problems_of(mismatched)))

        broken_plan = fresh()
        broken_plan["report"]["clips"][0]["expect"]["audio_codec"] = "mp3"
        self.assertTrue(any("expect.audio_codec" in p for p in problems_of(broken_plan)))

        no_stills = fresh()
        no_stills["report"]["still_uris"] = []
        self.assertTrue(any("фото из записи" in p for p in problems_of(no_stills)))

    def test_scenario_violations_are_surfaced(self) -> None:
        violated = fresh()
        violated["report"]["violations"] = ["шаг dual_cam_pip_record провален"]
        self.assertTrue(any("нарушения сценария" in p for p in problems_of(violated)))


class PostCheckTests(unittest.TestCase):
    def run_post_check(self, device: FakeDevice, result: dict, **overrides):
        options = dict(
            package=PACKAGE,
            run_adb=device.adb,
            run_adb_bytes=device.adb_bytes,
            run_tool=device.tool,
            has_ffprobe=True,
            has_ffmpeg=True,
        )
        options.update(overrides)
        return smoke_checks_video_ui.video_ui_post_check("SERIAL", **options)(result)

    def test_valid_files_pass_and_are_fully_decoded_without_the_vfr_mode(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        outcome = self.run_post_check(device, result)
        self.assertEqual(outcome.problems, [])
        self.assertTrue(any("проверено роликов 4, фото 1" in note for note in outcome.notes))
        decodes = [cmd for cmd in device.tool_calls if cmd[0] == "ffmpeg"]
        self.assertEqual(len(decodes), 5, "четыре ролика и одно фото")
        for cmd in decodes[:4]:
            self.assertIn("passthrough", cmd)
            self.assertNotIn("vfr", cmd)

    def test_missing_ffprobe_or_ffmpeg_is_a_violation_not_a_note(self) -> None:
        result = fresh()
        no_probe = self.run_post_check(FakeDevice(result), result, has_ffprobe=False)
        self.assertTrue(any("ffprobe" in p and "обязательны" in p for p in no_probe.problems))
        no_mpeg = self.run_post_check(FakeDevice(result), result, has_ffmpeg=False)
        self.assertTrue(any("ffmpeg" in p for p in no_mpeg.problems))

    def test_ffmpeg_decode_errors_fail_the_clip(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        device.decode_stderr["clip_2.mp4"] = "[hevc] Error while decoding frame"
        outcome = self.run_post_check(device, result)
        self.assertTrue(any("ffmpeg decode" in p and "front_flip_record_60" in p for p in outcome.problems), outcome.problems)

    def test_each_plan_mismatch_in_the_real_file_is_caught_per_clip(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        device.probes["clip_1.mov"]["streams"][1]["codec_name"] = "aac"
        outcome = self.run_post_check(device, result)
        self.assertTrue(any("record_log_wav_mov" in p and "аудиокодек" in p for p in outcome.problems), outcome.problems)

    def test_mediastore_rows_are_enforced(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        device.rows[VIDEO_URIS[0]] = row_text(VIDEO_URIS[0], name="VID_1.mp4", mime="video/mp4", pending=1)
        pending = self.run_post_check(device, result)
        self.assertTrue(any("is_pending=1" in p for p in pending.problems))

        device = FakeDevice(result)
        device.rows[VIDEO_URIS[0]] = row_text(VIDEO_URIS[0], name="VID_1.mp4", mime="video/mp4", relative_path="Movies/")
        misplaced = self.run_post_check(device, result)
        self.assertTrue(any("relative_path" in p for p in misplaced.problems))

        device = FakeDevice(result)
        device.rows[VIDEO_URIS[1]] = row_text(VIDEO_URIS[1], name="VID_2.mov", mime="video/mp4")
        wrong_mime = self.run_post_check(device, result)
        self.assertTrue(any("MIME" in p for p in wrong_mime.problems))

        device = FakeDevice(result)
        device.rows[VIDEO_URIS[1]] = row_text(VIDEO_URIS[1], name="VID_2.mp4", mime="video/quicktime")
        wrong_extension = self.run_post_check(device, result)
        self.assertTrue(any("расширение" in p for p in wrong_extension.problems))

        device = FakeDevice(result)
        del device.rows[VIDEO_URIS[2]]
        gone = self.run_post_check(device, result)
        self.assertTrue(any("нет строки" in p for p in gone.problems))

    def test_unreadable_file_and_unsafe_uri_are_violations(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        device.read_failures.add(VIDEO_URIS[3])
        unreadable = self.run_post_check(device, result)
        self.assertTrue(any("content read" in p for p in unreadable.problems))

        unsafe = fresh()
        unsafe["report"]["clips"][0]["uri"] = "content://media/external/file/7"
        unsafe["report"]["recorded_uris"][0] = "content://media/external/file/7"
        outcome = self.run_post_check(FakeDevice(fresh()), unsafe)
        self.assertTrue(any("небезопасный URI" in p for p in outcome.problems))

    def test_a_still_must_exist_in_mediastore_and_decode(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        device.decode_stderr["still_0"] = "Invalid data found when processing input"
        broken = self.run_post_check(device, result)
        self.assertTrue(any("фото" in p and "ffmpeg decode" in p for p in broken.problems), broken.problems)

        device = FakeDevice(result)
        device.rows[STILL_URIS[0]] = row_text(STILL_URIS[0], name="IMG_1.jpg", mime="image/png")
        wrong = self.run_post_check(device, result)
        self.assertTrue(any("MIME" in p for p in wrong.problems))

    def test_report_without_clips_cannot_pass(self) -> None:
        result = fresh()
        result["report"]["clips"] = []
        outcome = self.run_post_check(FakeDevice(fresh()), result)
        self.assertTrue(any("нет clips" in p for p in outcome.problems))


class CleanupTests(unittest.TestCase):
    def cleanup(self, device: FakeDevice, result: dict, keep: bool = False):
        return smoke_checks_video_ui.video_ui_cleanup("SERIAL", keep=keep, package=PACKAGE, run_adb=device.adb)(result)

    def test_deletes_only_owned_dcim_camera_files(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        outcome = self.cleanup(device, result)
        self.assertEqual(outcome.problems, [])
        self.assertEqual(sorted(device.deleted), sorted([*VIDEO_URIS, *STILL_URIS]))
        self.assertIn("удалено тестовых файлов 5 из 5", outcome.notes[0])

    def test_a_failed_delete_and_a_foreign_file_are_reported_not_swallowed(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        device.delete_failures.add(VIDEO_URIS[0])
        device.rows[VIDEO_URIS[1]] = row_text(VIDEO_URIS[1], name="X.mp4", mime="video/mp4", owner="com.other.app")
        outcome = self.cleanup(device, result)
        self.assertTrue(any("content delete" in p and VIDEO_URIS[0] in p for p in outcome.problems), outcome.problems)
        self.assertTrue(any("чужой файл" in p for p in outcome.problems), outcome.problems)
        self.assertNotIn(VIDEO_URIS[1], device.deleted)

    def test_keep_flag_leaves_files_and_lists_them(self) -> None:
        result = fresh()
        device = FakeDevice(result)
        outcome = self.cleanup(device, result, keep=True)
        self.assertEqual(device.deleted, [])
        self.assertTrue(any(VIDEO_URIS[0] in note for note in outcome.notes))


if __name__ == "__main__":
    unittest.main()
