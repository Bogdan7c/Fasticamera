"""Тесты ПК-проверок RAW-сцены в ``video-budget``: строка ``RAW_SCENE_ROW``, проверки полей и приёмка, уборка сцены.

Телефон не нужен: adb заменён функцией, которая запоминает вызовы.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import smoke_checks_raw_scene as raw_scene  # noqa: E402
import smoke_checks_video_budget as video_budget  # noqa: E402
from raw_scene_fixtures import (  # noqa: E402
    SCENE_NAME,
    SCENES_DIRECTORY,
    lock_cost,
    mutated,
    passed_result,
    recorder_cost,
    sample_report,
)
from smoke_driver import AdbResult, DriverError  # noqa: E402


class FakeAdb:
    """Запоминает команды; ответ задаётся кодом возврата."""

    def __init__(self, returncode: int = 0, stderr: str = "") -> None:
        self.calls: list[list[str]] = []
        self.returncode = returncode
        self.stderr = stderr

    def __call__(self, command: list[str]) -> AdbResult:
        self.calls.append(command)
        return AdbResult(self.returncode, "", self.stderr)


class RowTests(unittest.TestCase):
    def test_a_healthy_report_passes_and_the_row_carries_the_scene_and_all_numbers(self) -> None:
        result = passed_result()

        problems = raw_scene.check_raw_scene(result)
        row = raw_scene.build_row(result)

        self.assertEqual(problems, [])
        self.assertEqual(row["scene_name"], SCENE_NAME)
        self.assertEqual(row["scene_directory"], f"{SCENES_DIRECTORY}/{SCENE_NAME}")
        self.assertIs(row["scene_closed"], True)
        self.assertEqual(row["outcome"], "stopped")
        self.assertEqual((row["frames_main"], row["frames_secondary"]), (600, 0))
        self.assertEqual(row["warm_up_end_frame"], {"stream": "main", "sequence": 120, "index": 120})
        self.assertEqual(row["useful_ms"], 7990.5)
        self.assertEqual(row["memory_reset_owners"], ["denoise_history"])
        self.assertIs(row["white_kept"], True)
        self.assertEqual(row["losses"]["recorder_lost_frames"], 0)
        self.assertEqual(row["cost"]["full_result"]["copies"], 600)
        self.assertEqual(row["cost"]["orientation_rate_hz"], 50.0)
        self.assertEqual([sensor["kind"] for sensor in row["cost"]["sensors"]], ["gravity", "gyroscope"])
        self.assertEqual(row["cost"]["unavailable"], [], "всё измерено: недоступного нет")
        self.assertEqual(row["skipped"], ["video_path_timing_window", "three_a_window"])
        self.assertEqual(row["thermal"]["end"], {"status": "light", "headroom": 0.3})

    def test_the_row_carries_the_recorder_cost_with_storage_split_from_the_rest_of_the_writer(self) -> None:
        cost = raw_scene.build_row(passed_result())["cost"]
        recorder = cost["recorder"]

        # Каждая фаза и поле, которые отдаёт сценарий, доходят до строки: белый список ключей не теряет новое молча.
        for name in raw_scene.STAGE_PHASES:
            self.assertIn(name, recorder["main"], name)
        for name in raw_scene.WRITER_PHASES:
            self.assertIn(name, recorder["writer"], name)
        self.assertEqual(recorder["writer"]["frame_bytes_to_storage"]["p50_ms"], 13.0)
        self.assertEqual(recorder["writer"]["frame_other_work"]["p95_ms"], 3.0)
        self.assertEqual(recorder["main"]["write_blob"]["max_ms"], 3.0)
        self.assertNotIn("secondary", recorder, "второго потока не было — ключа нет")
        self.assertEqual((recorder["stop_ms"], recorder["finish_ms"]), (12.5, 480.0))
        self.assertEqual(set(recorder["counters"]), set(raw_scene.RECORDER_COUNTER_FIELDS))
        by_name = {sensor["name"]: sensor for sensor in recorder["sensors"]}
        self.assertEqual(by_name["sensor-1"]["subscription_non_finite"], 2)
        self.assertEqual(by_name["sensor-1"]["samples_recorded"], 2001)
        self.assertEqual(by_name["late"], {"name": "late", "kind": "light", "state": "not_read"}, "«не читали» без нулей")
        self.assertNotIn("subscription_non_finite", by_name["sensor-0"], "нет подписки — нет и ключа")

    def test_the_row_carries_the_callback_copy_time_pool_exhaustions_and_both_hub_locks(self) -> None:
        result = mutated(findings__reader_pool_exhaustions=7, cost__hub_locks_secondary=lock_cost())

        cost = raw_scene.build_row(result)["cost"]

        self.assertEqual(cost["full_result"]["callback_thread_ms_avg"], 0.05)
        self.assertEqual(cost["full_result"]["callback_thread_ms_max_since_process_start"], 0.4)
        self.assertEqual(cost["reader_pool_exhaustions"], 7)
        self.assertEqual(cost["hub_locks"]["camera_wait"]["samples"], 600)
        self.assertEqual(cost["hub_locks_secondary"]["consumers_hold"]["samples"], 600)

    def test_a_run_without_the_closing_report_names_what_is_missing_instead_of_zeros(self) -> None:
        result = mutated(
            cost__recorder=None,
            cost__not_captured=[
                {"section": "recorder_phase_timings", "why": "not_captured", "detail": "нет итога"},
                {"section": "recorder_counters", "why": "not_captured", "detail": "нет итога"},
            ],
        )

        cost = raw_scene.build_row(result)["cost"]

        self.assertNotIn("recorder", cost, "итога нет — цены нет, нулей тоже")
        self.assertEqual(cost["unavailable"], ["recorder_phase_timings", "recorder_counters"])

    def test_a_two_stream_scene_with_every_sensor_keeps_its_cost_inside_the_row_limit(self) -> None:
        result = mutated(cost__recorder=recorder_cost(sensor_count=6, secondary=True), cost__hub_locks_secondary=lock_cost())

        line = raw_scene.format_row(result)
        row = raw_scene.parse_row(line)

        self.assertLess(len(line.encode("utf-8")), raw_scene.MAX_ROW_BYTES)
        self.assertNotIn("row_truncated", row, "цена не выброшена целиком")
        self.assertIn("secondary", row["cost"]["recorder"])
        self.assertEqual(len(row["cost"]["recorder"]["sensors"]), 7)

    def test_the_printed_row_round_trips_and_fits_the_limit(self) -> None:
        line = raw_scene.format_row(passed_result())

        parsed = raw_scene.parse_row(line)

        self.assertTrue(line.startswith("RAW_SCENE_ROW {"))
        self.assertLess(len(line.encode("utf-8")), raw_scene.MAX_ROW_BYTES)
        self.assertEqual(parsed, raw_scene.build_row(passed_result()))
        self.assertEqual(raw_scene.row_problems(parsed), [])

    def test_an_oversized_row_drops_the_bulky_sections_and_says_so(self) -> None:
        result = passed_result()
        result["report"]["plan"]["huge"] = "x" * 40_000

        row = json.loads(raw_scene.format_row(result).partition(" ")[2])

        self.assertNotIn("plan", row)
        self.assertIn("row_truncated", row)
        self.assertEqual(row["scene_name"], SCENE_NAME, "имя сцены остаётся: по нему идёт уборка")

    def test_parse_row_rejects_foreign_and_broken_lines(self) -> None:
        for line in ("VIDEO_BUDGET_ROW {}", "RAW_SCENE_ROW {oops", "RAW_SCENE_ROW [1]", "RAW_SCENE_ROW"):
            with self.assertRaises(ValueError, msg=line):
                raw_scene.parse_row(line)

    def test_a_missing_field_is_named(self) -> None:
        cases = {
            "frames_main": mutated(findings__main__frames=None),
            "warm_up_reached": mutated(findings__warm_up=None),
            "losses": mutated(findings__losses=None),
            "memory_recorded": mutated(findings__memory=None),
        }
        for key, result in cases.items():
            with self.subTest(key=key):
                problems = raw_scene.check_raw_scene(result)

                self.assertTrue(any(key in problem for problem in problems), (key, problems))

    def test_a_wrong_type_is_named(self) -> None:
        problems = raw_scene.check_raw_scene(mutated(findings__main__frames="600"))

        self.assertTrue(any("frames_main" in problem and "ожидалось" in problem for problem in problems), problems)

    def test_an_unclosed_scene_is_a_problem_with_the_reason(self) -> None:
        result = mutated(scene__closed=False, scene__not_closed_reason="сцена не закрыта: манифест без итога", findings=None)

        problems = raw_scene.check_raw_scene(result)

        self.assertTrue(any("scene_closed=false" in problem and "манифест без итога" in problem for problem in problems), problems)

    def test_violations_of_the_scenario_are_problems_in_both_modes(self) -> None:
        for acceptance in ("measure_only", "enforce"):
            result = mutated(acceptance, violations=["шаг raw_scene_record не пройден: стоп"])

            problems = raw_scene.check_raw_scene(result)

            self.assertTrue(any("шаг raw_scene_record не пройден" in problem for problem in problems), (acceptance, problems))

    def test_a_recorder_loss_is_a_problem_only_in_enforce(self) -> None:
        lossy = {"camera_lost_frames": 0, "recorder_lost_frames": 3, "discarded_on_stream_change": 0, "frames_without_full_result": 0, "pauses": 0, "stream_changes": 0}

        measure = raw_scene.check_raw_scene(mutated("measure_only", findings__losses=lossy))
        enforce = raw_scene.check_raw_scene(mutated("enforce", findings__losses=lossy))

        self.assertEqual(measure, [], "в measure_only потеря — число в строке, не нарушение")
        self.assertTrue(any("рекордер потерял" in problem and "3" in problem for problem in enforce), enforce)

    def test_enforce_also_catches_an_unplanned_ending_and_a_missing_useful_part(self) -> None:
        unplanned = raw_scene.check_raw_scene(mutated("enforce", findings__ending={"kind": "out_of_space"}))
        short = raw_scene.check_raw_scene(
            mutated("enforce", findings__warm_up={"planned_ms": 2000.0, "reached": False})
        )

        self.assertTrue(any("не по плану" in problem and "out_of_space" in problem for problem in unplanned), unplanned)
        self.assertTrue(any("разгон не кончился" in problem for problem in short), short)
        measure = raw_scene.check_raw_scene(mutated("measure_only", findings__ending={"kind": "out_of_space"}))
        self.assertEqual(measure, [])

    def test_the_row_carries_the_inputs_section_for_the_pc_port(self) -> None:
        row = raw_scene.build_row(passed_result())

        self.assertEqual(row["inputs"]["journal_schema"], 3)
        self.assertEqual(row["inputs"]["main_stream_frames"], 600)
        self.assertEqual(row["inputs"]["settings_snapshot"], "matches_journal_state")
        self.assertNotIn("inputs_error", row, "ошибки чтения входов нет: ключа в строке нет")

    def test_enforce_names_every_defect_of_the_inputs_the_port_would_get(self) -> None:
        def problems_with(**changes: object) -> list[str]:
            return raw_scene.check_raw_scene(mutated("enforce", **changes))

        wrong_schema = problems_with(inputs__journal_schema=2)
        gaps = problems_with(inputs__missing_ordinals=4)
        no_versions = problems_with(inputs__versions_present=False)
        bad_snapshot = problems_with(inputs__settings_snapshot="rejected")
        empty = problems_with(inputs__input_lines=0)
        no_section = problems_with(inputs=None)
        unreadable = problems_with(inputs=None, inputs_error="нет манифеста")

        self.assertTrue(any("схема журнала 2" in problem for problem in wrong_schema), wrong_schema)
        self.assertTrue(any("дыры" in problem and "4" in problem for problem in gaps), gaps)
        self.assertTrue(any("versions" in problem for problem in no_versions), no_versions)
        self.assertTrue(any("снимок настроек" in problem and "rejected" in problem for problem in bad_snapshot), bad_snapshot)
        self.assertTrue(any("нет записей" in problem for problem in empty), empty)
        self.assertTrue(any("нет раздела inputs" in problem for problem in no_section), no_section)
        self.assertTrue(any("не открыл закрытую сцену" in problem and "нет манифеста" in problem for problem in unreadable), unreadable)

    def test_input_defects_are_only_numbers_in_measure_only(self) -> None:
        defective = mutated("measure_only", inputs__journal_schema=2, inputs__missing_ordinals=4)

        self.assertEqual(raw_scene.check_raw_scene(defective), [])

    def test_a_malformed_inputs_section_is_a_problem_in_both_modes(self) -> None:
        for acceptance in ("measure_only", "enforce"):
            problems = raw_scene.check_raw_scene(mutated(acceptance, inputs__missing_ordinals="много"))
            self.assertTrue(any("inputs.missing_ordinals" in problem for problem in problems), problems)

    def test_the_size_limit_ending_is_planned(self) -> None:
        self.assertEqual(raw_scene.check_raw_scene(mutated("enforce", findings__ending={"kind": "size_limit"})), [])

    def test_a_failed_scenario_without_a_report_or_with_a_video_report_is_refused_by_kind(self) -> None:
        failed = {"scenario": "video-budget", "status": "failed", "error": "нет отчёта"}
        video_kind = passed_result()
        video_kind["report"]["kind"] = "video_budget"

        self.assertTrue(raw_scene.check_raw_scene(failed))
        self.assertTrue(any("kind" in problem for problem in raw_scene.check_raw_scene(video_kind)))

    def test_a_step_that_did_not_pass_or_explain_itself_is_a_problem(self) -> None:
        silent = mutated(steps=[{"name": "raw_scene_record", "passed": True, "duration_ms": 1, "detail": " "}])
        failed = mutated(steps=[{"name": "raw_scene_record", "passed": False, "duration_ms": 1, "detail": "x"}])

        self.assertTrue(any("пустой detail" in problem for problem in raw_scene.check_raw_scene(silent)))
        self.assertTrue(any("не пройден" in problem for problem in raw_scene.check_raw_scene(failed)))

    def test_the_video_budget_entry_points_route_a_scene_report_to_the_scene_checks(self) -> None:
        healthy = passed_result()
        broken = mutated(findings__main__frames="600")

        self.assertEqual(video_budget.check_video_budget(healthy), [])
        self.assertTrue(video_budget.check_video_budget(broken))
        self.assertTrue(video_budget.video_budget_notes(healthy)[0].startswith("video-budget (RAW-сцена)"))
        post = video_budget.video_budget_post_check("FAKE", package="dev.fasticamera")
        self.assertEqual(post(healthy).problems, [], "у сцены нет файла: ffprobe не нужен и не требуется")


class CleanupTests(unittest.TestCase):
    def run_cleanup(self, result: dict, keep: bool = False, adb: FakeAdb | None = None):
        adb = adb or FakeAdb()
        outcome = raw_scene.raw_scene_cleanup("FAKE123", keep, adb)(result)
        return outcome, adb

    def test_exactly_the_named_directory_is_deleted_and_the_row_is_printed_after(self) -> None:
        result = passed_result()

        outcome, adb = self.run_cleanup(result)

        self.assertEqual(adb.calls, [["adb", "-s", "FAKE123", "shell", "rm", "-rf", f"{SCENES_DIRECTORY}/{SCENE_NAME}"]])
        self.assertEqual(outcome.problems, [])
        self.assertTrue(outcome.notes[-1].startswith("RAW_SCENE_ROW "))
        self.assertEqual(raw_scene.parse_row(outcome.notes[-1])["scene_cleanup"], "deleted")

    def test_keep_captures_deletes_nothing_and_says_where_the_scene_is(self) -> None:
        outcome, adb = self.run_cleanup(passed_result(), keep=True)

        self.assertEqual(adb.calls, [])
        self.assertTrue(any(SCENE_NAME in note and "--keep-captures" in note for note in outcome.notes), outcome.notes)
        self.assertTrue(outcome.notes[-1].startswith("RAW_SCENE_ROW "), "строка печатается и без удаления")

    def test_an_unclosed_scene_is_never_deleted(self) -> None:
        result = mutated(scene__closed=False, scene__not_closed_reason="идёт", findings=None)

        outcome, adb = self.run_cleanup(result)

        self.assertEqual(adb.calls, [])
        self.assertEqual(outcome.problems, [], "брошенная сцена — повод для разбора, не авария очистки")
        self.assertTrue(any("не закрыта" in note for note in outcome.notes), outcome.notes)

    def test_without_a_name_nothing_is_deleted(self) -> None:
        result = mutated(scene__name=None)

        outcome, adb = self.run_cleanup(result)

        self.assertEqual(adb.calls, [])
        self.assertTrue(any("нет имени" in note for note in outcome.notes), outcome.notes)

    def test_unsafe_names_are_rejected_and_reported_as_problems(self) -> None:
        for name in ("..", "a..b", "x/y", "/etc", "../raw-scenes", "name with space", "-rf", ""):
            with self.subTest(name=name):
                result = mutated(scene__name=name, scene__directory=f"{SCENES_DIRECTORY}/{name}")

                outcome, adb = self.run_cleanup(result)

                self.assertEqual(adb.calls, [], name)
                if name:
                    self.assertTrue(outcome.problems, f"небезопасное имя {name!r} должно быть названо проблемой")

    def test_a_directory_that_is_not_the_named_scene_under_raw_scenes_is_refused(self) -> None:
        for directory in (
            f"{SCENES_DIRECTORY}/other",
            f"/sdcard/Download/{SCENE_NAME}",
            f"{SCENES_DIRECTORY}/../{SCENE_NAME}",
            f"relative/raw-scenes/{SCENE_NAME}",
            f"{SCENES_DIRECTORY}/{SCENE_NAME}; rm -rf /",
        ):
            with self.subTest(directory=directory):
                outcome, adb = self.run_cleanup(mutated(scene__directory=directory))

                self.assertEqual(adb.calls, [], directory)
                self.assertTrue(outcome.problems, directory)

    def test_a_failing_rm_is_a_problem_not_a_silent_pass(self) -> None:
        outcome, adb = self.run_cleanup(passed_result(), adb=FakeAdb(returncode=1, stderr="Permission denied"))

        self.assertEqual(len(adb.calls), 1)
        self.assertTrue(any("не удался" in problem and "Permission denied" in problem for problem in outcome.problems), outcome.problems)

    def test_an_adb_driver_error_is_a_problem(self) -> None:
        def broken(_command: list[str]) -> AdbResult:
            raise DriverError("adb завис")

        outcome = raw_scene.raw_scene_cleanup("FAKE123", False, broken)(passed_result())

        self.assertTrue(any("adb завис" in problem for problem in outcome.problems), outcome.problems)

    def test_a_video_report_is_not_touched_by_the_scene_cleanup(self) -> None:
        outcome, adb = self.run_cleanup({"report": {"kind": "video_budget"}})

        self.assertEqual((outcome.problems, outcome.notes, adb.calls), ([], [], []))

    def test_the_video_budget_cleanup_routes_a_scene_report_to_the_scene_cleanup(self) -> None:
        adb = FakeAdb()

        outcome = video_budget.video_budget_cleanup("FAKE123", keep=False, package="dev.fasticamera", run_adb=adb)(passed_result())

        self.assertEqual(adb.calls, [["adb", "-s", "FAKE123", "shell", "rm", "-rf", f"{SCENES_DIRECTORY}/{SCENE_NAME}"]])
        self.assertTrue(outcome.notes[-1].startswith("RAW_SCENE_ROW "))


if __name__ == "__main__":
    unittest.main()
