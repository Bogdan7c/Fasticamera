"""Тесты ПК-стороны сценария ``video-budget``: частота файла по меткам пакетов, проверка отчёта, пост-проверка файла,
строка ``VIDEO_BUDGET_ROW`` и уборка. Каждая проверка имеет проходящую и проваливающуюся фикстуру."""

from __future__ import annotations

import copy
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import smoke_checks_video_budget as budget
import smoke_checks_video_clips as clips
import smoke_checks_video_ui
from smoke_video_cadence import PauseAllowance, measure_cadence, video_timestamps
from video_ui_fixtures import PACKAGE, FakeDevice, good_probe, plan, row_text

VIDEO_URI = "content://media/external_primary/video/media/101"
STILL_URI = "content://media/external_primary/images/media/201"


def even_stamps(fps: float, seconds: float, start: float = 0.0) -> list[float]:
    """Ровный ряд меток показа: ``fps`` кадров в секунду, ``seconds`` секунд."""
    return [start + index / fps for index in range(int(fps * seconds) + 1)]


def budget_report(**overrides) -> dict:
    """Исправный отчёт ``video-budget`` (минута 4K60, потерь нет, бюджет соблюдён)."""
    report = {
        "kind": "video_budget",
        "plan": {"resolution": "4k", "fps": 60, "acceptance": "measure_only", "duration_ms": 60000, "actions": []},
        "applied": {"suppression_confirmed": True, "late_latch": "disabled"},
        "clip": {"uri": VIDEO_URI, "expect": plan("video_budget_record")},
        "recording": {"recorded_ms": 60000, "window_ms": 59900},
        "losses": {"frames_lost": 0},
        "timing": {
            "window_number": 4,
            "loop_cpu": {"iteration": {"samples": 3000, "p50_ms": 4.0, "p95_ms": 6.0}},
            "video_step_cpu": {"step": {"samples": 3600, "p50_ms": 2.0, "p95_ms": 3.0}, "steps_submitted": 3600},
            "video_step_gpu": {"step_total": {"samples": 3600, "p50_ms": 4.5, "p95_ms": 6.5}},
            "display_frame_gpu": {"frame_total": {"samples": 3000, "p50_ms": 1.5, "p95_ms": 2.0}},
            "switches": {"encoder_image_count": "surface_minimum"},
        },
        "derived": {"recorded_s": 60.0, "loops_per_s": 50.0, "video_steps_per_s": 60.0, "sensor_fps": 59.99},
        "budget": {"target_fps": 60, "budget_ms": 11.67, "gpu_per_frame_p95_upper_bound_ms": 8.5, "over_budget": False},
        "heat": {"start": {"status": "None", "headroom": 0.5}, "end": {"status": "Light", "headroom": 0.7}},
        "recorded_uris": [VIDEO_URI],
        "still_uris": [],
        "steps": [{"name": "video_budget_record", "passed": True, "duration_ms": 63000, "detail": "запись 60000 мс"}],
        "violations": [],
    }
    report.update(overrides)
    return report


def budget_result(**overrides) -> dict:
    return {"scenario": "video-budget", "status": "passed", "report": budget_report(**overrides)}


# ---- Частота и ровность кадров ------------------------------------------------------------------------------------


class CadenceTests(unittest.TestCase):
    def test_an_even_stream_has_the_planned_frequency_and_no_missing_frames(self) -> None:
        cadence = measure_cadence(even_stamps(60, 10), 60)

        self.assertEqual(cadence.frames, 601)
        self.assertAlmostEqual(cadence.fps, 60.0, places=6)
        self.assertAlmostEqual(cadence.ratio, 1.0, places=6)
        self.assertEqual(cadence.missing_frames, 0)
        self.assertEqual(cadence.gap_histogram["1"], 600)
        self.assertEqual(sum(cadence.gap_histogram.values()), 600)

    def test_frequency_is_frames_minus_one_over_the_time_between_first_and_last(self) -> None:
        stamps = [10.0, 10.5, 11.0, 11.5, 12.0]  # 5 кадров за 2 с => 2 к/с

        cadence = measure_cadence(stamps, 2)

        self.assertAlmostEqual(cadence.fps, 2.0, places=9)

    def test_one_lost_frame_is_a_two_period_gap_and_one_missing_frame(self) -> None:
        stamps = even_stamps(60, 2)
        del stamps[60]  # выбросили один кадр посередине

        cadence = measure_cadence(stamps, 60)

        self.assertEqual(cadence.missing_frames, 1)
        self.assertEqual(cadence.gap_histogram["2"], 1)
        self.assertAlmostEqual(cadence.longest_gap_periods, 2.0, places=6)
        self.assertAlmostEqual(cadence.longest_gap_ms, 1000 / 30, places=3)
        self.assertLess(cadence.ratio, 1.0)

    def test_one_long_stall_counts_every_frame_it_swallowed(self) -> None:
        stamps = even_stamps(60, 2)
        stamps = stamps[:60] + stamps[72:]  # 12 кадров подряд пропало

        cadence = measure_cadence(stamps, 60)

        self.assertEqual(cadence.missing_frames, 12)
        self.assertEqual(cadence.gap_histogram["5+"], 1)
        self.assertAlmostEqual(cadence.longest_gap_periods, 13.0, places=6)

    def test_several_gaps_are_summed_and_binned_by_their_size(self) -> None:
        stamps = even_stamps(60, 4)
        for index in (200, 150, 100):  # удаляем по одному кадру (с конца, чтобы индексы не плыли)
            del stamps[index]
        del stamps[50:52]  # и два подряд

        cadence = measure_cadence(stamps, 60)

        self.assertEqual(cadence.missing_frames, 5)
        self.assertEqual(cadence.gap_histogram["2"], 3)
        self.assertEqual(cadence.gap_histogram["3"], 1)

    def test_timestamps_in_decode_order_are_sorted_before_use(self) -> None:
        shuffled = list(reversed(even_stamps(30, 1)))

        cadence = measure_cadence(shuffled, 30)

        self.assertEqual(cadence.missing_frames, 0)
        self.assertAlmostEqual(cadence.fps, 30.0, places=6)

    def test_video_timestamps_sorts_packets_of_the_video_stream_and_ignores_audio_and_unstamped(self) -> None:
        probe = {
            "streams": [{"index": 0, "codec_type": "video"}, {"index": 1, "codec_type": "audio"}],
            "packets": [
                {"stream_index": 0, "pts_time": "0.100"},
                {"stream_index": 1, "pts_time": "0.005"},
                {"stream_index": 0, "pts_time": "0.000"},
                {"stream_index": 0},
                {"stream_index": 0, "pts_time": "N/A"},
                {"stream_index": 0, "pts_time": "0.050"},
            ],
        }

        self.assertEqual(video_timestamps(probe), [0.0, 0.05, 0.1])
        self.assertEqual(video_timestamps({"streams": [{"index": 1, "codec_type": "audio"}], "packets": []}), [])

    def test_fewer_than_two_frames_gives_no_frequency_instead_of_a_division_by_zero(self) -> None:
        for stamps in ([], [1.0]):
            cadence = measure_cadence(stamps, 60)
            self.assertIsNone(cadence.fps)
            self.assertIsNone(cadence.ratio)
            self.assertEqual(cadence.frames, len(stamps))
        two = measure_cadence([0.0, 1 / 60], 60)
        self.assertAlmostEqual(two.fps, 60.0, places=6)

    def test_duplicated_stamps_land_in_the_collision_bin_and_do_not_hide_losses(self) -> None:
        stamps = even_stamps(60, 1)
        stamps.insert(10, stamps[10])

        cadence = measure_cadence(stamps, 60)

        self.assertEqual(cadence.gap_histogram["<0.5"], 1)
        self.assertEqual(cadence.missing_frames, 0)

    def test_a_planned_pause_gap_is_excluded_from_time_and_missing_frames_but_reported(self) -> None:
        stamps = even_stamps(60, 2)
        stamps = stamps[:60] + [value + 0.5 for value in stamps[60:]]  # пауза записи 0,5 с

        with_pause = measure_cadence(stamps, 60, PauseAllowance(action_seconds=0.6))
        without = measure_cadence(stamps, 60)

        self.assertEqual(with_pause.missing_frames, 0)
        self.assertAlmostEqual(with_pause.fps, 60.0, places=3)
        self.assertAlmostEqual(with_pause.pause_gap_ms, 500 + 1000 / 60, places=2)
        self.assertGreater(without.missing_frames, 25, "без плана паузы тот же файл — потеря кадров")
        self.assertIsNone(without.pause_gap_ms)

    def test_a_stall_much_longer_than_the_pause_action_is_still_a_defect(self) -> None:
        stamps = even_stamps(60, 4)
        stamps = stamps[:60] + [value + 2.5 for value in stamps[60:]]

        cadence = measure_cadence(stamps, 60, PauseAllowance(action_seconds=0.6))

        self.assertIsNone(cadence.pause_gap_ms)
        self.assertGreater(cadence.missing_frames, 100)

    def test_the_json_for_the_table_drops_empty_bins(self) -> None:
        stamps = even_stamps(60, 1)
        del stamps[30]

        data = measure_cadence(stamps, 60).as_json()

        self.assertEqual(data["gap_histogram"], {"1": 58, "2": 1})
        self.assertEqual(data["missing_frames"], 1)
        self.assertEqual(data["target_fps"], 60)


# ---- Отчёт сценария ----------------------------------------------------------------------------------------------


class ReportCheckTests(unittest.TestCase):
    def test_clean_report_passes(self) -> None:
        self.assertEqual(budget.check_video_budget(budget_result()), [])

    def test_wrong_kind_missing_clip_and_failed_steps_are_named(self) -> None:
        wrong = budget_result()
        wrong["report"]["kind"] = "video"
        self.assertTrue(any("kind" in item for item in budget.check_video_budget(wrong)))

        no_clip = budget_result()
        del no_clip["report"]["clip"]
        self.assertTrue(any("нет clip" in item for item in budget.check_video_budget(no_clip)))

        failed_step = budget_result()
        failed_step["report"]["steps"][0]["passed"] = False
        self.assertTrue(any("video_budget_record" in item for item in budget.check_video_budget(failed_step)))

        mute = budget_result()
        mute["report"]["steps"][0]["detail"] = " "
        self.assertTrue(any("пустой detail" in item for item in budget.check_video_budget(mute)))

    def test_violations_and_a_foreign_journal_are_problems(self) -> None:
        violated = budget_result()
        violated["report"]["violations"] = ["потеряно кадров за запись: 3"]
        self.assertTrue(any("потеряно кадров" in item for item in budget.check_video_budget(violated)))

        foreign = budget_result()
        foreign["report"]["recorded_uris"] = [VIDEO_URI, "content://media/external_primary/video/media/9"]
        self.assertTrue(any("recorded_uris" in item for item in budget.check_video_budget(foreign)))

    def test_missing_sections_are_named_instead_of_judged_blind(self) -> None:
        bare = budget_result()
        del bare["report"]["timing"]
        self.assertTrue(any("раздела timing" in item for item in budget.check_video_budget(bare)))

    def test_a_failed_scenario_reports_only_its_status(self) -> None:
        failed = {"scenario": "video-budget", "status": "failed", "error": "путь не взведён"}
        self.assertTrue(budget.check_video_budget(failed))

    def test_the_summary_note_carries_the_losses_and_the_budget(self) -> None:
        notes = budget.video_budget_notes(budget_result())
        self.assertEqual(len(notes), 1)
        self.assertIn("потеряно кадров 0", notes[0])
        self.assertIn("8.5", notes[0])
        self.assertIn("11.67", notes[0])


# ---- Приёмка по частоте ------------------------------------------------------------------------------------------


class AcceptanceTests(unittest.TestCase):
    def test_enforce_requires_99_percent_of_the_plan_and_no_missing_frames(self) -> None:
        good = measure_cadence(even_stamps(60, 5), 60)
        slow = measure_cadence(even_stamps(58, 5), 60)  # 96,7 %
        holed = measure_cadence([s for i, s in enumerate(even_stamps(60, 5)) if i != 100], 60)

        self.assertEqual(budget.cadence_problems(good, "enforce"), [])
        self.assertTrue(any("частота файла" in item for item in budget.cadence_problems(slow, "enforce")))
        holed_problems = budget.cadence_problems(holed, "enforce")
        self.assertTrue(any("пропало кадров: 1" in item for item in holed_problems), holed_problems)

    def test_measure_only_prints_but_does_not_fail_on_frequency_or_missing_frames(self) -> None:
        slow = measure_cadence(even_stamps(40, 5), 60)

        self.assertEqual(budget.cadence_problems(slow, "measure_only"), [])

    def test_a_file_without_frames_fails_in_both_modes(self) -> None:
        for acceptance in ("measure_only", "enforce"):
            empty = measure_cadence([], 60)
            self.assertEqual(len(budget.cadence_problems(empty, acceptance)), 1, acceptance)

    def test_the_dual_cam_ceiling_lowers_the_target_frequency(self) -> None:
        self.assertEqual(budget._target_fps({"fps": 60, "max_fps": 30}), 30)
        self.assertEqual(budget._target_fps({"fps": 60, "max_fps": None}), 60)
        self.assertEqual(budget._target_fps({"fps": 24, "max_fps": 30}), 24)


# ---- Файл: ролик и частота ---------------------------------------------------------------------------------------


def probe_with_stamps(expect: dict, stamps: list[float]) -> dict:
    probe = good_probe(expect)
    if len(stamps) >= 2:
        # Как у настоящего ffprobe: средняя частота контейнера — по тем же меткам.
        average = (len(stamps) - 1) / (max(stamps) - min(stamps))
        probe["streams"][0]["avg_frame_rate"] = f"{round(average * 1000)}/1000"
    probe["packets"] = [{"stream_index": 0, "pts_time": f"{value:.6f}", "dts_time": f"{value - 0.1:.6f}"} for value in stamps]
    probe["packets"].append({"stream_index": 1, "pts_time": "0.000", "dts_time": "0.000"})
    return probe


def device_for(result: dict, stamps: list[float]) -> FakeDevice:
    """Телефон-подделка с одним роликом ``clip_0.mp4`` и заданными метками кадров."""
    device = FakeDevice.__new__(FakeDevice)
    device.rows = {VIDEO_URI: row_text(VIDEO_URI, name="VID_1.mp4", mime="video/mp4")}
    for uri in result["report"]["still_uris"]:
        device.rows[uri] = row_text(uri, name="IMG_1.jpg", mime="image/jpeg")
    device.probes = {"clip_0.mp4": probe_with_stamps(result["report"]["clip"]["expect"], stamps)}
    device.decode_stderr = {}
    device.read_failures = set()
    device.delete_failures = set()
    device.deleted = []
    device.tool_calls = []
    return device


def post_check_for(device: FakeDevice):
    return budget.video_budget_post_check(
        "SERIAL",
        package=PACKAGE,
        run_adb=device.adb,
        run_adb_bytes=device.adb_bytes,
        run_tool=device.tool,
        has_ffprobe=True,
        has_ffmpeg=True,
        make_temp_dir=lambda: tempfile.mkdtemp(prefix="budget-test-"),
    )


class FilePostCheckTests(unittest.TestCase):
    def result_with(self, acceptance: str, **plan_overrides) -> dict:
        result = budget_result()
        result["report"]["plan"]["acceptance"] = acceptance
        result["report"]["plan"].update(plan_overrides)
        return result

    def test_an_even_file_passes_enforce_and_leaves_the_analysis_for_the_row(self) -> None:
        result = self.result_with("enforce")

        outcome = post_check_for(device_for(result, even_stamps(60, 3)))(result)

        self.assertEqual(outcome.problems, [])
        self.assertAlmostEqual(result["file_analysis"]["cadence"].fps, 60.0, places=3)
        self.assertTrue(any("файл 181 кадров" in note for note in outcome.notes), outcome.notes)

    def test_a_slow_file_fails_enforce_but_only_prints_in_measure_only(self) -> None:
        slow_stamps = even_stamps(45, 3)
        enforced = self.result_with("enforce")
        measured = self.result_with("measure_only")

        enforce_outcome = post_check_for(device_for(enforced, slow_stamps))(enforced)
        measure_outcome = post_check_for(device_for(measured, slow_stamps))(measured)

        self.assertTrue(any("частота файла" in item for item in enforce_outcome.problems), enforce_outcome.problems)
        self.assertEqual(measure_outcome.problems, [], "measure_only не проваливается на просадке частоты (в отличие от video)")
        self.assertTrue(any("45.00 к/с" in note for note in measure_outcome.notes), measure_outcome.notes)

    def test_the_same_slow_file_fails_the_video_scenarios_average_check_which_is_why_the_policy_is_split(self) -> None:
        slow_probe = good_probe(plan("video_budget_record"))
        slow_probe["streams"][0]["avg_frame_rate"] = "45/1"
        parsed, _ = clips.parse_plan(plan("video_budget_record"))

        by_plan = clips.probe_problems(slow_probe, parsed, "x")
        by_caller = clips.probe_problems(slow_probe, parsed, "x", fps_policy=clips.FpsPolicy.JUDGED_BY_CALLER)

        self.assertTrue(any("средняя частота" in item for item in by_plan), by_plan)
        self.assertFalse(any("частота" in item for item in by_caller), by_caller)

    def test_a_file_with_one_missing_frame_fails_enforce_with_the_gap_named(self) -> None:
        stamps = even_stamps(60, 3)
        del stamps[90]
        result = self.result_with("enforce")

        outcome = post_check_for(device_for(result, stamps))(result)

        self.assertTrue(any("пропало кадров: 1" in item for item in outcome.problems), outcome.problems)

    def test_a_planned_pause_does_not_fail_enforce(self) -> None:
        stamps = even_stamps(60, 4)
        stamps = stamps[:120] + [value + 0.5 for value in stamps[120:]]
        result = self.result_with("enforce", actions=["pause_resume"])
        result["report"]["recording"]["actions"] = [{"action": "pause_resume", "took_ms": 700, "started_at_ms": 2000}]

        outcome = post_check_for(device_for(result, stamps))(result)

        self.assertEqual(outcome.problems, [])
        self.assertTrue(any("пауза записи" in note for note in outcome.notes), outcome.notes)

    def test_a_corrupt_file_fails_in_both_modes(self) -> None:
        for acceptance in ("measure_only", "enforce"):
            result = self.result_with(acceptance)
            device = device_for(result, even_stamps(60, 3))
            device.decode_stderr["clip_0.mp4"] = "Invalid data found when processing input"

            outcome = post_check_for(device)(result)

            self.assertTrue(any("ffmpeg decode" in item for item in outcome.problems), (acceptance, outcome.problems))

    def test_a_wrong_media_store_row_and_a_failed_download_are_problems(self) -> None:
        result = self.result_with("measure_only")
        device = device_for(result, even_stamps(60, 3))
        device.rows[VIDEO_URI] = row_text(VIDEO_URI, name="VID_1.mp4", mime="video/mp4", pending=1)
        self.assertTrue(any("is_pending" in item for item in post_check_for(device)(result).problems))

        result = self.result_with("measure_only")
        device = device_for(result, even_stamps(60, 3))
        device.read_failures.add(VIDEO_URI)
        outcome = post_check_for(device)(result)
        self.assertTrue(any("content read" in item for item in outcome.problems), outcome.problems)
        self.assertIn("content read", result["file_analysis"]["error"])

    def test_missing_ffprobe_is_a_problem_not_a_silent_pass(self) -> None:
        result = self.result_with("measure_only")
        check = budget.video_budget_post_check("S", package=PACKAGE, has_ffprobe=False, has_ffmpeg=True)

        self.assertTrue(any("ffprobe" in item for item in check(result).problems))

    def test_photos_from_the_recording_are_checked_like_in_the_video_scenario(self) -> None:
        result = self.result_with("measure_only")
        result["report"]["still_uris"] = [STILL_URI]
        device = device_for(result, even_stamps(60, 3))
        device.rows[STILL_URI] = row_text(STILL_URI, name="IMG_1.jpg", mime="image/jpeg", pending=1)

        outcome = post_check_for(device)(result)

        self.assertTrue(any("фото" in item and "is_pending" in item for item in outcome.problems), outcome.problems)


# ---- Строка таблицы и уборка -------------------------------------------------------------------------------------


class RowTests(unittest.TestCase):
    def analysed(self, result: dict, stamps: list[float]) -> dict:
        device = device_for(result, stamps)
        post_check_for(device)(result)
        return result

    def test_the_row_carries_plan_file_losses_cpu_gpu_rates_and_heat(self) -> None:
        stamps = even_stamps(60, 3)
        del stamps[50]
        result = self.analysed(budget_result(), stamps)
        result["report"]["losses"] = {
            "frames_lost": 6,
            "camera_lost_frames": 3,
            "encoder_busy_frames": 1,
            "queue_overflow_frames": 2,
            "frames_composed": 3_600,
            "queue_overflow_outside_recording_frames": 9,
        }

        row = budget.build_row(result)

        self.assertEqual(row["plan"]["resolution"], "4k")
        self.assertEqual(row["file"]["missing_frames"], 1)
        self.assertEqual(row["file"]["frames"], 180)
        self.assertEqual(row["losses"]["frames_lost"], 6)
        self.assertEqual(
            row["losses"]["by_cause"], {"camera_lost_frames": 3, "queue_overflow_frames": 2, "encoder_busy_frames": 1}
        )
        # Служебные счётчики не смешиваются с причинами потерь (вне записи кадр файла не теряет).
        self.assertEqual(
            row["losses"]["service"], {"frames_composed": 3_600, "queue_overflow_outside_recording_frames": 9}
        )
        self.assertTrue(row["losses"]["loss_sum_matches"], "6 = 3 + 2 + 1")
        self.assertEqual(row["cpu_gpu_ms"]["video_step_gpu_p95"], 6.5)
        self.assertEqual(row["cpu_gpu_ms"]["video_step_cpu_p50"], 2.0)
        self.assertEqual(row["cpu_gpu_ms"]["loop_iteration_p95"], 6.0)
        self.assertEqual(row["cpu_gpu_ms"]["gpu_per_frame_p95_upper_bound"], 8.5)
        self.assertEqual(row["rates"]["loops_per_s"], 50.0)
        self.assertEqual(row["rates"]["video_steps_per_s"], 60.0)
        self.assertEqual(row["heat"]["end"]["status"], "Light")
        self.assertEqual(row["applied"]["switches"], {"encoder_image_count": "surface_minimum"})
        self.assertEqual(row["status"], "passed")

    def test_the_row_carries_the_pre_record_pause_of_the_plan(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        result["report"]["plan"]["pre_record_ms"] = 2500

        row = budget.build_row(result)

        self.assertEqual(row["plan"]["pre_record_ms"], 2500)

    def test_a_loss_total_that_is_not_the_sum_of_its_separate_causes_is_flagged_in_the_row(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        # Рендер насчитал 5 потерь, а раздельных причин на 4: один кадр посчитан не там (или причина не названа).
        result["report"]["losses"] = {"frames_lost": 5, "camera_lost_frames": 3, "queue_overflow_frames": 1}

        row = budget.build_row(result)

        self.assertFalse(row["losses"]["loss_sum_matches"])
        self.assertEqual(row["losses"]["by_cause"], {"camera_lost_frames": 3, "queue_overflow_frames": 1})

    def test_faults_and_unrelated_numbers_are_not_loss_causes(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        result["report"]["losses"] = {"frames_lost": 0, "faults": 2, "stop_tail_timeouts": 2, "encoders_lost": 0}

        row = budget.build_row(result)

        self.assertNotIn("by_cause", row["losses"])
        self.assertTrue(row["losses"]["loss_sum_matches"])

    def test_the_row_carries_the_recording_sensor_rate_apart_from_the_whole_session_rate(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        result["report"]["derived"] = {"recorded_s": 60.0, "sensor_fps": 60.0, "session_fps": 41.5}

        row = budget.build_row(result)

        self.assertEqual(row["rates"]["sensor_fps"], 60.0)
        self.assertEqual(row["rates"]["session_fps"], 41.5)

    def test_repeated_frames_are_one_group_in_the_row_and_not_a_service_counter(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        repeated = {"hidden_frame_fillers": 4, "front_doubled_frames": 300, "held_transition_frames": 0, "total": 304}
        result["report"]["losses"] = {"frames_lost": 0, "repeated_frames": repeated, "frames_composed": 900}

        row = budget.build_row(result)

        self.assertEqual(row["losses"]["repeated_frames"], repeated)
        self.assertEqual(row["losses"]["service"], {"frames_composed": 900})

    def test_a_front_duplicate_given_to_a_live_frame_is_a_repeat_group_member_and_never_a_loss_cause(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        repeated = {"front_doubled_frames": 300, "front_duplicates_given_to_live_frames": 4, "total": 304}
        # Устаревшее поле в потерях (до P2d дубль, столкнувшийся с живым кадром, считался потерей): причиной не служит.
        result["report"]["losses"] = {"frames_lost": 0, "front_duplicate_collided": 4, "repeated_frames": repeated}

        row = budget.build_row(result)

        self.assertEqual(row["losses"]["repeated_frames"]["front_duplicates_given_to_live_frames"], 4)
        self.assertNotIn("by_cause", row["losses"])
        self.assertTrue(row["losses"]["loss_sum_matches"], "потерь 0 и причин нет: сумма сходится")

    def test_the_row_shows_how_the_thread_was_woken_and_the_screen_ticks_it_skipped(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 3))
        timing = result["report"]["timing"]
        timing["loop_cpu"]["wake_reasons"] = {"frame_arrivals": 3600, "gpu_completions": 3590, "timers": 12}
        timing["display_frame_cpu"] = {
            "ticks_skipped_previous_present_pending": 7,
            "submit_to_present": {"samples": 50, "p95_ms": 9.5},
            "queue_present": {"samples": 50, "p95_ms": 0.4},
        }
        timing["switches"] = {"display_present": "after_gpu_done", "gpu_wake": "event"}

        row = budget.build_row(result)

        self.assertEqual(row["wakes"]["wake_reasons"]["gpu_completions"], 3590)
        self.assertEqual(row["wakes"]["ticks_skipped_previous_present_pending"], 7)
        self.assertEqual(row["cpu_gpu_ms"]["display_submit_to_present_p95"], 9.5)
        self.assertEqual(row["cpu_gpu_ms"]["display_queue_present_p95"], 0.4)
        self.assertEqual(row["applied"]["switches"], {"display_present": "after_gpu_done", "gpu_wake": "event"})

    def test_the_row_shows_the_encoder_operating_rate_the_run_was_made_with(self) -> None:
        raised = self.analysed(budget_result(), even_stamps(60, 3))
        raised["report"]["applied"]["encoder_operating_rate_percent"] = 150
        default = self.analysed(budget_result(), even_stamps(60, 3))
        default["report"]["applied"]["encoder_operating_rate_percent"] = 100

        self.assertEqual(budget.build_row(raised)["applied"]["encoder_operating_rate_percent"], 150)
        self.assertEqual(budget.build_row(default)["applied"]["encoder_operating_rate_percent"], 100)

    def test_the_row_shows_the_encoder_switches_and_keeps_zero_b_frames_apart_from_not_set(self) -> None:
        requested = self.analysed(budget_result(), even_stamps(60, 3))
        requested["report"]["applied"]["encoder_max_b_frames"] = 0
        requested["report"]["applied"]["encoder_muxer_write"] = "decoupled"
        default = self.analysed(budget_result(), even_stamps(60, 3))
        default["report"]["applied"]["encoder_muxer_write"] = "inline"

        applied_requested = budget.build_row(requested)["applied"]
        applied_default = budget.build_row(default)["applied"]

        # Ноль — явный запрет и в строке остаётся; «не задано» — поля нет.
        self.assertEqual(applied_requested["encoder_max_b_frames"], 0)
        self.assertEqual(applied_requested["encoder_muxer_write"], "decoupled")
        self.assertNotIn("encoder_max_b_frames", applied_default)
        self.assertEqual(applied_default["encoder_muxer_write"], "inline")

    def test_the_formatted_line_is_one_line_with_the_prefix_and_parsable_json(self) -> None:
        result = self.analysed(budget_result(), even_stamps(60, 2))

        line = budget.format_row(result)

        self.assertTrue(line.startswith("VIDEO_BUDGET_ROW {"), line)
        self.assertNotIn("\n", line)
        self.assertEqual(json.loads(line.split(" ", 1)[1])["file"]["target_fps"], 60)

    def test_a_failed_run_still_gets_a_row_with_the_reason_and_without_a_file_when_none_was_analysed(self) -> None:
        failed = budget_result()
        failed["status"] = "failed"
        failed["error"] = "потеряно кадров за запись: 3"
        failed["report"]["violations"] = ["потеряно кадров за запись: 3"]

        row = budget.build_row(failed)

        self.assertEqual(row["status"], "failed")
        self.assertEqual(row["file"], {"error": "файл не анализировался"})
        self.assertEqual(row["violations"], ["потеряно кадров за запись: 3"])
        self.assertIn("потеряно кадров", row["error"])


class CleanupTests(unittest.TestCase):
    def cleanup_for(self, device: FakeDevice, keep: bool = False):
        return budget.video_budget_cleanup(
            "SERIAL",
            keep=keep,
            package=PACKAGE,
            run_adb=device.adb,
            run_adb_bytes=device.adb_bytes,
            run_tool=device.tool,
            has_ffprobe=True,
            has_ffmpeg=True,
            make_temp_dir=lambda: tempfile.mkdtemp(prefix="budget-test-"),
        )

    def test_cleanup_deletes_our_files_and_prints_the_row_last(self) -> None:
        result = budget_result()
        result["report"]["still_uris"] = [STILL_URI]
        device = device_for(result, even_stamps(60, 2))
        post_check_for(device)(result)

        outcome = self.cleanup_for(device)(result)

        self.assertEqual(outcome.problems, [])
        self.assertCountEqual(device.deleted, [VIDEO_URI, STILL_URI])
        self.assertTrue(outcome.notes[-1].startswith("VIDEO_BUDGET_ROW "), outcome.notes)
        self.assertEqual(len([note for note in outcome.notes if note.startswith("VIDEO_BUDGET_ROW")]), 1)

    def test_keep_captures_leaves_the_files_but_still_prints_the_row(self) -> None:
        result = budget_result()
        device = device_for(result, even_stamps(60, 2))
        post_check_for(device)(result)

        outcome = self.cleanup_for(device, keep=True)(result)

        self.assertEqual(device.deleted, [])
        self.assertTrue(outcome.notes[-1].startswith("VIDEO_BUDGET_ROW "))

    def test_a_failed_run_whose_file_was_not_analysed_gets_its_frequency_from_the_cleanup(self) -> None:
        stamps = even_stamps(60, 2)
        del stamps[40]
        result = budget_result()
        result["status"] = "failed"
        result["error"] = "потеряно кадров за запись: 1"
        device = device_for(result, stamps)

        outcome = self.cleanup_for(device)(result)

        row = json.loads(outcome.notes[-1].split(" ", 1)[1])
        self.assertEqual(row["file"]["missing_frames"], 1)
        self.assertEqual(outcome.problems, [], "разбор файла для строки не меняет вердикта")
        self.assertEqual(device.deleted, [VIDEO_URI])

    def test_a_download_failure_in_the_cleanup_goes_to_the_row_not_to_the_verdict(self) -> None:
        result = budget_result()
        result["status"] = "failed"
        device = device_for(result, even_stamps(60, 2))
        device.read_failures.add(VIDEO_URI)

        outcome = self.cleanup_for(device)(result)

        row = json.loads(outcome.notes[-1].split(" ", 1)[1])
        self.assertIn("content read", row["file"]["error"])
        self.assertEqual(outcome.problems, [])

    def test_a_result_without_a_report_prints_nothing_and_deletes_nothing(self) -> None:
        device = device_for(budget_result(), even_stamps(60, 2))

        outcome = self.cleanup_for(device)({"scenario": "video-budget", "status": "failed", "error": "x"})

        self.assertEqual((outcome.problems, outcome.notes), ([], []))
        self.assertEqual(device.deleted, [])

    def test_cleanup_refuses_a_foreign_file(self) -> None:
        result = budget_result()
        device = device_for(result, even_stamps(60, 2))
        device.rows[VIDEO_URI] = row_text(VIDEO_URI, name="VID_1.mp4", mime="video/mp4", owner="com.other.app")

        outcome = self.cleanup_for(device)(result)

        self.assertTrue(any("чужой файл" in item for item in outcome.problems), outcome.problems)
        self.assertEqual(device.deleted, [])


class BigFileLimitsTests(unittest.TestCase):
    """Минутный файл 4K60 весит сотни МБ: потолки скачивания и разбора длиннее, чем для роликов сценария ``video``."""

    def test_the_download_and_tool_ceilings_are_far_above_the_short_clip_ceilings(self) -> None:
        from smoke_driver import ADB_COMMAND_TIMEOUT_SECONDS

        self.assertGreaterEqual(budget.BIG_FILE_TIMEOUT_SECONDS, 10 * ADB_COMMAND_TIMEOUT_SECONDS)
        self.assertGreater(budget.BIG_FILE_TIMEOUT_SECONDS, smoke_checks_video_ui.TOOL_TIMEOUT_SECONDS)

    def test_a_hung_tool_is_reported_as_code_124_with_the_reason_instead_of_crashing_the_check(self) -> None:
        from unittest import mock

        hung = subprocess.TimeoutExpired(["ffprobe"], budget.BIG_FILE_TIMEOUT_SECONDS)
        with mock.patch.object(subprocess, "run", side_effect=hung) as run:
            result = budget.run_big_file_tool(["ffprobe", "x.mp4"])
        self.assertEqual(result.returncode, 124)
        self.assertIn("завис", result.stderr)
        self.assertEqual(run.call_args.kwargs["timeout"], budget.BIG_FILE_TIMEOUT_SECONDS)

    def test_a_hung_download_becomes_a_driver_error_the_post_check_turns_into_a_problem(self) -> None:
        from unittest import mock

        from smoke_driver import DriverError

        hung = subprocess.TimeoutExpired(["adb"], budget.BIG_FILE_TIMEOUT_SECONDS)
        with mock.patch.object(subprocess, "run", side_effect=hung):
            with self.assertRaises(DriverError):
                budget.run_big_file_adb_bytes(["adb", "exec-out", "content", "read"])

            result = budget_result()
            device = device_for(result, even_stamps(60, 2))
            device.adb_bytes = budget.run_big_file_adb_bytes
            outcome = post_check_for(device)(result)
        self.assertTrue(any("скачивание зависло" in item for item in outcome.problems), outcome.problems)


class RegistrationTests(unittest.TestCase):
    def test_smoke_wait_knows_the_scenario_its_checks_notes_post_check_and_cleanup(self) -> None:
        import smoke_wait

        self.assertIn("video-budget", smoke_wait.CHECKS)
        self.assertIn("video-budget", smoke_wait.NOTES)
        self.assertIsNotNone(smoke_wait.capture_post_check_for("video-budget", "S", PACKAGE))
        self.assertIsNotNone(smoke_wait.cleanup_for("video-budget", "S", False, PACKAGE))
        self.assertIsNone(smoke_wait.cleanup_for("lifecycle", "S", False, PACKAGE))

    def test_the_video_scenario_is_untouched_by_the_new_checks(self) -> None:
        self.assertIs(smoke_checks_video_ui.check_clip_file, clips.check_clip_file)


if __name__ == "__main__":
    unittest.main()
