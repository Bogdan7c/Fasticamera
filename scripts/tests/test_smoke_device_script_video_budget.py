"""Сквозные тесты ``device-smoke.sh`` для ``video-budget`` и параметров A/B видеопути (фейковый adb, телефон не нужен).

Прогон «успешный» не требует файла на телефоне: результат подсовывается проваленный без отчёта (быстрый выход), а
проверяется то, что ушло на «телефон» (`am start` с нужными ``-e``) и что напечатал скрипт (таймаут).
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))
sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_smoke_device_script import FAKE_ADB, FIXTURES, SERIAL, result_line  # noqa: E402

QUICK_FAIL = {"scenario": "video-budget", "status": "failed", "error": "нет отчёта: прогон прерван тестом"}


class VideoBudgetScriptTests(unittest.TestCase):
    def setUp(self) -> None:
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        work = Path(temp_dir.name)
        (work / "bin").mkdir()
        fake_adb = work / "bin" / "adb"
        fake_adb.write_text(FAKE_ADB, encoding="utf-8")
        fake_adb.chmod(0o755)
        self.fake_bin = work / "bin"
        self.adb_log = work / "adb.log"
        self.adb_log.write_text("", encoding="utf-8")
        self.apk = work / "app.apk"
        self.apk.write_bytes(b"")
        self.logcat = work / "logcat.txt"
        self.dump = work / "dump.xml"
        self.dump.write_text((FIXTURES / "dialog_aosp.xml").read_text(encoding="utf-8"), encoding="utf-8")

    def run_script(self, *arguments: str, scenario_result: dict | None = None) -> subprocess.CompletedProcess[str]:
        self.logcat.write_text(result_line(scenario_result or QUICK_FAIL), encoding="utf-8")
        environment = dict(os.environ)
        environment.update(
            PATH=f"{self.fake_bin}{os.pathsep}{environment['PATH']}",
            ANDROID_SERIAL=SERIAL,
            FASTICAMERA_APK_PATH=str(self.apk),
            FAKE_ADB_LOG=str(self.adb_log),
            FAKE_LOGCAT_FILE=str(self.logcat),
            FAKE_DUMP_FILE=str(self.dump),
            FAKE_FAILING_PM_COMMAND="",
        )
        return subprocess.run(
            ["bash", str(SCRIPTS_DIR / "device-smoke.sh"), "--no-build", "--variant", "release", *arguments],
            capture_output=True,
            text=True,
            env=environment,
            timeout=60,
        )

    def start_call(self) -> str:
        calls = self.adb_log.read_text(encoding="utf-8").splitlines()
        return next(call for call in calls if " am start" in call or "am start" in call)

    def assert_refused_before_the_phone(self, completed: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(completed.returncode, 64, completed.stderr)
        self.assertEqual(self.adb_log.read_text(encoding="utf-8"), "", "adb не должен вызываться")

    # ---- план ----

    def test_the_plan_goes_to_the_phone_in_single_quotes_and_the_timeout_is_its_duration_plus_the_margin(self) -> None:
        plan = '{"duration_ms":30000,"stabilization":"off"}'

        completed = self.run_script("--video-budget-plan", plan, "video-budget")

        self.assertIn(f"-e video_budget_plan '{plan}'", self.start_call())
        self.assertIn("до 120 с", completed.stdout + completed.stderr, "30 с записи + 90 с запаса")

    def test_without_a_plan_the_timeout_follows_the_default_minute(self) -> None:
        completed = self.run_script("video-budget")

        self.assertIn("до 150 с", completed.stdout + completed.stderr, "60 с записи по умолчанию + 90 с запаса")
        self.assertNotIn("video_budget_plan", self.start_call())

    def test_an_explicit_timeout_wins_over_the_plan(self) -> None:
        completed = self.run_script("--timeout", "999", "--video-budget-plan", '{"duration_ms":30000}', "video-budget")

        self.assertIn("до 999 с", completed.stdout + completed.stderr)

    def test_a_duration_that_is_not_a_whole_second_rounds_up(self) -> None:
        completed = self.run_script("--video-budget-plan", '{"duration_ms":2500}', "video-budget")

        self.assertIn("до 93 с", completed.stdout + completed.stderr, "ceil(2,5) = 3 с + 90 с")

    def test_the_pause_before_record_is_added_to_the_timeout(self) -> None:
        completed = self.run_script(
            "--video-budget-plan", '{"duration_ms":30000,"pre_record_ms":5000}', "video-budget"
        )

        self.assertIn("до 125 с", completed.stdout + completed.stderr, "30 с записи + 5 с паузы + 90 с запаса")
        self.assertIn('"pre_record_ms":5000', self.start_call(), "план уходит на телефон как есть")

    def test_the_header_describes_the_pre_record_pause(self) -> None:
        text = (SCRIPTS_DIR / "device-smoke.sh").read_text(encoding="utf-8")

        self.assertIn('"pre_record_ms":0', text, "поле плана описано в шапке")
        self.assertIn("пауза перед нажатием Record", text)

    def test_bad_plans_and_wrong_scenarios_are_refused_before_touching_the_phone(self) -> None:
        cases = {
            "одинарная кавычка": (("--video-budget-plan", '{"a":"it\'s"}', "video-budget"),),
            "не JSON": (("--video-budget-plan", "{oops", "video-budget"),),
            "не объект": (("--video-budget-plan", "[1,2]", "video-budget"),),
            "длительность строкой": (("--video-budget-plan", '{"duration_ms":"60000"}', "video-budget"),),
            "длительность отрицательная": (("--video-budget-plan", '{"duration_ms":-5}', "video-budget"),),
            "пауза строкой": (("--video-budget-plan", '{"pre_record_ms":"5000"}', "video-budget"),),
            "пауза отрицательная": (("--video-budget-plan", '{"pre_record_ms":-1}', "video-budget"),),
            "чужой сценарий": (("--video-budget-plan", '{"duration_ms":30000}', "video"),),
        }
        for label, (arguments,) in cases.items():
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")
                self.assert_refused_before_the_phone(self.run_script(*arguments))

    def test_keep_captures_is_allowed_for_video_budget_and_still_refused_for_others(self) -> None:
        allowed = self.run_script("--keep-captures", "video-budget")
        self.assertNotEqual(allowed.returncode, 64, allowed.stderr)

        self.adb_log.write_text("", encoding="utf-8")
        self.assert_refused_before_the_phone(self.run_script("--keep-captures", "lifecycle"))

    # ---- A/B видеопути ----

    def test_video_path_ab_and_late_latch_reach_the_phone(self) -> None:
        ab = '{"encoder_image_count":{"at_least":{"count":5}}}'

        self.run_script(
            "--video-path-ab", ab, "--late-latch", "before_camera_poll", "video-budget"
        )

        start = self.start_call()
        self.assertIn(f"-e video_path_ab '{ab}'", start)
        self.assertIn("-e late_latch before_camera_poll", start)

    def test_the_performance_hint_switch_reaches_the_phone_untouched(self) -> None:
        ab = '{"performance_hint":{"video_step":{"target_fraction":0.63}}}'

        self.run_script("--video-path-ab", ab, "video-budget")

        self.assertIn(f"-e video_path_ab '{ab}'", self.start_call())

    def test_without_the_flags_no_extras_are_sent(self) -> None:
        self.run_script("video-budget")

        start = self.start_call()
        for extra in ("video_path_ab", "late_latch"):
            self.assertNotIn(extra, start)

    def test_ab_flags_are_checked_up_front(self) -> None:
        cases = {
            "кавычка в video-path-ab": ("--video-path-ab", '{"a":"it\'s"}', "video-budget"),
            "video-path-ab для не видео": ("--video-path-ab", '{"encoder_image_count":{"at_least":{"count":5}}}', "lifecycle"),
            "late-latch не из набора": ("--late-latch", "always", "video-budget"),
            "late-latch для hello": ("--late-latch", "disabled", "hello"),
        }
        for label, arguments in cases.items():
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")
                self.assert_refused_before_the_phone(self.run_script(*arguments))

    # ---- рабочая частота видеокодера ----

    def test_the_encoder_operating_rate_reaches_the_phone_as_a_plain_number(self) -> None:
        for percent in ("100", "150", "400"):
            with self.subTest(percent):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--encoder-operating-rate-percent", percent, "video-budget")

                self.assertIn(f"-e encoder_operating_rate_percent {percent}", self.start_call())

    def test_the_encoder_operating_rate_is_not_sent_unless_asked(self) -> None:
        self.run_script("video-budget")

        self.assertNotIn("encoder_operating_rate", self.start_call())

    def test_an_operating_rate_outside_100_to_400_or_not_a_number_is_refused_before_the_phone(self) -> None:
        for value in ("99", "401", "0", "1000", "abc", "150.5", "-150", " "):
            with self.subTest(value):
                self.adb_log.write_text("", encoding="utf-8")
                completed = self.run_script("--encoder-operating-rate-percent", value, "video-budget")
                self.assert_refused_before_the_phone(completed)
                self.assertIn("--encoder-operating-rate-percent", completed.stderr)

    def test_the_operating_rate_is_refused_for_scenarios_without_a_video_encoder(self) -> None:
        self.assert_refused_before_the_phone(self.run_script("--encoder-operating-rate-percent", "150", "hello"))

    def test_the_script_range_is_the_same_as_the_rust_range(self) -> None:
        # Две копии границ (ранний отказ скрипта и настоящая проверка Rust) не должны разойтись.
        rust = (SCRIPTS_DIR.parent / "crates/android-shell/src/encoder_operating_rate.rs").read_text(encoding="utf-8")
        lowest = re.search(r"pub const MIN_OPERATING_RATE_PERCENT: u32 = (\d+);", rust)
        highest = re.search(r"pub const MAX_OPERATING_RATE_PERCENT: u32 = (\d+);", rust)
        self.assertIsNotNone(lowest)
        self.assertIsNotNone(highest)
        for inside in (int(lowest.group(1)), int(highest.group(1))):
            self.adb_log.write_text("", encoding="utf-8")
            self.run_script("--encoder-operating-rate-percent", str(inside), "video-budget")
            self.assertIn(f"-e encoder_operating_rate_percent {inside}", self.start_call())
        for outside in (int(lowest.group(1)) - 1, int(highest.group(1)) + 1):
            self.adb_log.write_text("", encoding="utf-8")
            self.assert_refused_before_the_phone(
                self.run_script("--encoder-operating-rate-percent", str(outside), "video-budget")
            )

    # ---- B-кадры и способ записи в муксер ----

    def test_the_encoder_switches_reach_the_phone_and_zero_b_frames_is_not_dropped(self) -> None:
        for b_frames in ("0", "1", "4"):
            with self.subTest(b_frames):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--encoder-max-b-frames", b_frames, "video-budget")

                # Ноль — явный запрет B-кадров, он обязан дойти до телефона (а не пропасть как «пустое»).
                self.assertIn(f"-e encoder_max_b_frames {b_frames}", self.start_call())
        for mode in ("inline", "decoupled"):
            with self.subTest(mode):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--encoder-muxer-write", mode, "video-budget")

                self.assertIn(f"-e encoder_muxer_write {mode}", self.start_call())

    def test_the_encoder_switches_are_not_sent_unless_asked(self) -> None:
        self.run_script("--encoder-operating-rate-percent", "150", "video-budget")

        start = self.start_call()
        self.assertNotIn("encoder_max_b_frames", start)
        self.assertNotIn("encoder_muxer_write", start)

    def test_the_three_encoder_switches_travel_together(self) -> None:
        self.run_script(
            "--encoder-operating-rate-percent", "200",
            "--encoder-max-b-frames", "0",
            "--encoder-muxer-write", "decoupled",
            "video-budget",
        )

        start = self.start_call()
        self.assertIn("-e encoder_operating_rate_percent 200", start)
        self.assertIn("-e encoder_max_b_frames 0", start)
        self.assertIn("-e encoder_muxer_write decoupled", start)

    # ---- «чёрный ящик» (план flight-recorder) ----

    def test_flight_recorder_switch_reaches_the_phone_only_when_asked(self) -> None:
        for mode in ("on", "off"):
            with self.subTest(mode):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--flight-recorder", mode, "video-budget")

                self.assertIn(f"-e flight_recorder {mode}", self.start_call())
        self.adb_log.write_text("", encoding="utf-8")

        self.run_script("video-budget")

        self.assertNotIn("flight_recorder", self.start_call(), "без флага журнал решают настройки")

    def test_bad_flight_recorder_values_are_refused_before_the_phone(self) -> None:
        for value in ("yes", " ", "ON"):
            with self.subTest(value):
                self.adb_log.write_text("", encoding="utf-8")
                self.assert_refused_before_the_phone(self.run_script("--flight-recorder", value, "video-budget"))

    def test_flight_recorder_layers_reach_the_phone_as_given(self) -> None:
        for value in (
            "all",
            "none",
            "processing_zoom",
            "speed_encoder",
            "processing_zoom,speed_encoder",
            "processing_zoom,other_layer",
            "denoise",
            "stabilization,denoise",
            "exposure",
            "white",
            "focus",
            "exposure,white,focus",
        ):
            with self.subTest(value):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--flight-recorder", "on", "--flight-recorder-layers", value, "video-budget")

                start = self.start_call()
                self.assertIn(f"-e flight_recorder_layers {value}", start)
                self.assertIn("-e flight_recorder on", start, "слои сами журнал не включают")

    def test_flight_recorder_grid_reaches_the_phone_as_given(self) -> None:
        for side in ("4", "8", "16", "32"):
            with self.subTest(side):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--flight-recorder-grid", side, "video-budget")

                self.assertIn(f"-e flight_recorder_grid {side}", self.start_call())

    def test_flight_recorder_warp_grid_reaches_the_phone_as_given(self) -> None:
        for detail in ("full", "summary_only"):
            with self.subTest(detail):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--flight-recorder-warp-grid", detail, "video-budget")

                start = self.start_call()
                self.assertIn(f"-e flight_recorder_warp_grid {detail}", start)
                self.assertNotIn("-e flight_recorder on", start, "подробность сетки сама журнал не включает")

    # ---- тумблер «RAW Scene» (sim-04) ----

    def test_raw_scene_reaches_the_phone_as_given_and_only_when_asked(self) -> None:
        for value in ("on", "off"):
            with self.subTest(value):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--raw-scene", value, "video-budget")

                start = self.start_call()
                self.assertIn(f"-e raw_scene {value}", start)
                self.assertIn("-e settings_memory none", start, "закреп идёт при памяти настроек none")
                self.assertNotIn("-e flight_recorder", start, "сцена сама журнал флагом не включает")
        self.adb_log.write_text("", encoding="utf-8")

        self.run_script("video-budget")

        self.assertNotIn("raw_scene", self.start_call(), "без флага extra нет вообще: решает настройка")

    def test_raw_scene_is_not_tied_to_the_video_budget_scenario(self) -> None:
        self.run_script("--raw-scene", "on", "hello")

        self.assertIn("-e raw_scene on", self.start_call())

    def test_bad_raw_scene_values_are_refused_before_the_phone(self) -> None:
        cases = {
            "слово не из набора": "yes",
            "с большой буквы": "On",
            "число": "1",
            "пустое значение": "",
            "с пробелом": "on ",
        }
        for label, value in cases.items():
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")

                completed = self.run_script("--raw-scene", value, "video-budget")

                self.assert_refused_before_the_phone(completed)
                self.assertIn("--raw-scene ждёт on или off", completed.stderr + completed.stdout)

    def test_the_header_describes_the_raw_scene_flag_and_the_script_still_parses(self) -> None:
        script = SCRIPTS_DIR / "device-smoke.sh"
        text = script.read_text(encoding="utf-8")

        self.assertIn("[--raw-scene on|off]", text, "флаг есть в строке использования")
        self.assertIn("# --raw-scene on|off —", text, "и описан в шапке")
        syntax = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True, timeout=30)
        self.assertEqual(syntax.returncode, 0, syntax.stderr)

    # ---- тумблер «Pause Preview» (FR106) ----

    def test_pause_preview_reaches_the_phone_as_given_and_only_when_asked(self) -> None:
        for value in ("on", "off"):
            with self.subTest(value):
                self.adb_log.write_text("", encoding="utf-8")

                self.run_script("--pause-preview", value, "video-budget")

                start = self.start_call()
                self.assertIn(f"-e pause_preview {value}", start)
                self.assertIn("-e settings_memory none", start, "закреп идёт при памяти настроек none")
                self.assertNotIn("raw_scene", start, "паузу превью с флагом сцены не путаем")
        self.adb_log.write_text("", encoding="utf-8")

        self.run_script("video-budget")

        self.assertNotIn("pause_preview", self.start_call(), "без флага extra нет вообще: решает настройка")

    def test_bad_pause_preview_values_are_refused_before_the_phone(self) -> None:
        for label, value in {"слово не из набора": "yes", "с большой буквы": "On", "пустое значение": "", "с пробелом": "on "}.items():
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")

                completed = self.run_script("--pause-preview", value, "video-budget")

                self.assert_refused_before_the_phone(completed)
                self.assertIn("--pause-preview ждёт on или off", completed.stderr + completed.stdout)

    def test_the_header_describes_the_pause_preview_flag(self) -> None:
        text = (SCRIPTS_DIR / "device-smoke.sh").read_text(encoding="utf-8")

        self.assertIn("[--pause-preview on|off]", text, "флаг есть в строке использования")
        self.assertIn("# --pause-preview on|off —", text, "и описан в шапке")

    def test_the_stabilization_layer_name_reaches_the_phone_as_given(self) -> None:
        self.adb_log.write_text("", encoding="utf-8")

        self.run_script("--flight-recorder", "on", "--flight-recorder-layers", "stabilization", "video-budget")

        self.assertIn("-e flight_recorder_layers stabilization", self.start_call())

    def test_without_layer_and_grid_flags_the_settings_decide(self) -> None:
        self.adb_log.write_text("", encoding="utf-8")

        self.run_script("--flight-recorder", "on", "video-budget")

        start = self.start_call()
        self.assertNotIn("flight_recorder_layers", start)
        self.assertNotIn("flight_recorder_grid", start)
        self.assertNotIn("flight_recorder_warp_grid", start)

    def test_bad_flight_recorder_layers_and_grid_are_refused_before_the_phone(self) -> None:
        cases = {
            "пустые слои": ("--flight-recorder-layers", ""),
            "слова нет в словаре": ("--flight-recorder-layers", "everything!"),
            "заглавные буквы": ("--flight-recorder-layers", "ALL"),
            "пустое имя в списке": ("--flight-recorder-layers", "processing_zoom,"),
            "сетка не число": ("--flight-recorder-grid", "big"),
            "сетка вне выбора": ("--flight-recorder-grid", "5"),
            "сетка выше предела 32": ("--flight-recorder-grid", "33"),
            "сетка 64": ("--flight-recorder-grid", "64"),
            "пустая сетка": ("--flight-recorder-grid", ""),
            "подробность сетки искажения не из набора": ("--flight-recorder-warp-grid", "all"),
            "подробность с большой буквы": ("--flight-recorder-warp-grid", "Full"),
            "пустая подробность": ("--flight-recorder-warp-grid", ""),
        }
        for name, (flag, value) in cases.items():
            with self.subTest(name):
                self.adb_log.write_text("", encoding="utf-8")
                self.assert_refused_before_the_phone(self.run_script(flag, value, "video-budget"))

    def test_bad_encoder_switch_values_are_refused_before_the_phone(self) -> None:
        cases = {
            "B-кадров больше предела": ("--encoder-max-b-frames", "5", "video-budget"),
            "B-кадров отрицательно": ("--encoder-max-b-frames", "-1", "video-budget"),
            "B-кадров не число": ("--encoder-max-b-frames", "abc", "video-budget"),
            "B-кадров пробел": ("--encoder-max-b-frames", " ", "video-budget"),
            "B-кадров дробное": ("--encoder-max-b-frames", "1.5", "video-budget"),
            "режим не из набора": ("--encoder-muxer-write", "threaded", "video-budget"),
            "режим с большой буквы": ("--encoder-muxer-write", "Inline", "video-budget"),
            "B-кадры для не видео": ("--encoder-max-b-frames", "0", "hello"),
            "режим записи для не видео": ("--encoder-muxer-write", "decoupled", "hello"),
        }
        for label, arguments in cases.items():
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")
                completed = self.run_script(*arguments)
                self.assert_refused_before_the_phone(completed)
                self.assertIn("--encoder-", completed.stderr)

    def test_the_script_b_frame_limit_is_the_same_as_the_rust_limit(self) -> None:
        rust = (SCRIPTS_DIR.parent / "crates/android-shell/src/encoder_experiment.rs").read_text(encoding="utf-8")
        limit = re.search(r"pub const MAX_B_FRAMES_LIMIT: u32 = (\d+);", rust)
        self.assertIsNotNone(limit)
        highest = int(limit.group(1))
        self.adb_log.write_text("", encoding="utf-8")
        self.run_script("--encoder-max-b-frames", str(highest), "video-budget")
        self.assertIn(f"-e encoder_max_b_frames {highest}", self.start_call())
        self.adb_log.write_text("", encoding="utf-8")
        self.assert_refused_before_the_phone(
            self.run_script("--encoder-max-b-frames", str(highest + 1), "video-budget")
        )

    def test_the_help_header_describes_every_new_flag(self) -> None:
        completed = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "device-smoke.sh"), "--help"], capture_output=True, text=True, timeout=30
        )

        for flag in (
            "--video-budget-plan",
            "--video-path-ab",
            "--late-latch",
            "--encoder-operating-rate-percent",
            "--encoder-max-b-frames",
            "--encoder-muxer-write",
            "FastiEncoderDrain",
            "VIDEO_BUDGET_ROW",
            "performance_hint",
            "target_fraction",
        ):
            self.assertIn(flag, completed.stderr, flag)


if __name__ == "__main__":
    unittest.main()
