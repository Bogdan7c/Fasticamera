"""Сквозные тесты device-smoke.sh новых сценариев с фейковым adb (телефон не нужен).

Фейковый adb пишет каждый вызов в журнал, на ``logcat`` отдаёт заготовленные строки, на
``uiautomator dump`` — заготовленный XML. Проверяем и результат (код выхода), и то, какие
команды ушли на «телефон» и в каком порядке.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))
from test_smoke_raw_stream import healthy_report  # noqa: E402  (общая фикстура здорового отчёта raw-stream)

FIXTURES = Path(__file__).resolve().parent / "fixtures" / "smoke"
SERIAL = "FAKE123"
PACKAGE = "dev.fasticamera.debug"

FAKE_ADB = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_ADB_LOG"
if [[ "${1:-}" == "-s" ]]; then shift 2; fi
case "${1:-}" in
    get-state) echo device ;;
    install) echo Success ;;
    logcat) cat "$FAKE_LOGCAT_FILE" ;;
    exec-out) cat "$FAKE_DUMP_FILE" ;;
    shell)
        case "${2:-}" in
            date) echo 1000.123456789 ;;
            pm)
                if [[ "${3:-}" == "$FAKE_FAILING_PM_COMMAND" ]]; then echo "pm: сбой" >&2; exit 1; fi ;;
        esac ;;
esac
exit 0
"""


def stage_line(scenario: str, stage: str, **extra: object) -> str:
    return f"1792957061.123  4242  4242 I Fasticamera: FASTICAMERA_STAGE {json.dumps({'scenario': scenario, 'stage': stage, **extra})}\n"


def result_line(payload: dict) -> str:
    return f"1792957062.000  4242  4242 I Fasticamera: FASTICAMERA_RESULT {json.dumps(payload)}\n"


PERMISSION_OK = {
    "scenario": "permission",
    "status": "passed",
    "report": {"answers": ["denied", "denied_permanently", "denied_permanently"]},
}
PERMISSION_STAGES = [
    stage_line("permission", "dialog_expected", attempt=1),
    stage_line("permission", "dialog_expected", attempt=2),
    stage_line("permission", "no_dialog_expected", attempt=3),
]
LIFECYCLE_OK = {
    "scenario": "lifecycle",
    "status": "passed",
    "report": {
        "events": ["paused", "surface_destroyed", "surface_created", "surface_changed", "resumed"],
        "live_global_refs_at_ready": 7,
        "live_global_refs_at_end": 7,
        "surface_release_timeouts": 0,
        "activity_recreated": False,
        "touch_samples_dropped": 0,
    },
}


class DeviceSmokeScenariosTest(unittest.TestCase):
    def setUp(self) -> None:
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        self.work_dir = Path(temp_dir.name)
        fake_bin = self.work_dir / "bin"
        fake_bin.mkdir()
        fake_adb = fake_bin / "adb"
        fake_adb.write_text(FAKE_ADB, encoding="utf-8")
        fake_adb.chmod(0o755)
        self.fake_bin = fake_bin
        self.adb_log = self.work_dir / "adb.log"
        self.adb_log.write_text("", encoding="utf-8")
        self.apk = self.work_dir / "app.apk"
        self.apk.write_bytes(b"")
        self.logcat_file = self.work_dir / "logcat.txt"
        self.dump_file = self.work_dir / "dump.xml"
        self.dump_file.write_text((FIXTURES / "dialog_aosp.xml").read_text(encoding="utf-8"), encoding="utf-8")

    def run_smoke(
        self,
        scenario: str,
        logcat_lines: list[str],
        failing_pm_command: str = "",
        extra_arguments: tuple[str, ...] = (),
    ) -> subprocess.CompletedProcess[str]:
        self.logcat_file.write_text("".join(logcat_lines), encoding="utf-8")
        environment = dict(os.environ)
        environment.update(
            PATH=f"{self.fake_bin}{os.pathsep}{environment['PATH']}",
            ANDROID_SERIAL=SERIAL,
            FASTICAMERA_APK_PATH=str(self.apk),
            FAKE_ADB_LOG=str(self.adb_log),
            FAKE_LOGCAT_FILE=str(self.logcat_file),
            FAKE_DUMP_FILE=str(self.dump_file),
            FAKE_FAILING_PM_COMMAND=failing_pm_command,
        )
        return subprocess.run(
            ["bash", str(SCRIPTS_DIR / "device-smoke.sh"), "--no-build", "--timeout", "20", *extra_arguments, scenario],
            capture_output=True, text=True, env=environment, timeout=60,
        )

    def adb_calls(self) -> list[str]:
        """Журнал вызовов adb без префикса ``-s <serial>``; заодно проверяет, что serial был везде."""
        calls = []
        for line in self.adb_log.read_text(encoding="utf-8").splitlines():
            self.assertTrue(line.startswith(f"-s {SERIAL} "), f"вызов adb без явного serial: {line}")
            calls.append(line[len(f"-s {SERIAL} "):])
        return calls

    def index_of(self, calls: list[str], fragment: str) -> int:
        for position, call in enumerate(calls):
            if fragment in call:
                return position
        self.fail(f"в журнале adb нет вызова с {fragment!r}: {calls}")

    # --- второй вариант приложения ---

    def test_other_variant_is_stopped_before_the_launch_and_the_logcat_mark(self) -> None:
        """Дефект 13a: живой debug-процесс повторял свою строку результата, и прогон release «прошёл» чужим
        итогом. Второй вариант обязан быть остановлен ДО отметки logcat и запуска сценария."""
        for variant, own_package, other_packages in (
            ("debug", "dev.fasticamera.debug", ["dev.fasticamera", "dev.fasticamera.rec"]),
            ("release", "dev.fasticamera", ["dev.fasticamera.debug", "dev.fasticamera.rec"]),
            ("rec", "dev.fasticamera.rec", ["dev.fasticamera.debug", "dev.fasticamera"]),
        ):
            with self.subTest(variant=variant):
                self.adb_log.write_text("", encoding="utf-8")
                completed = self.run_smoke(
                    "lifecycle", [result_line(LIFECYCLE_OK)], extra_arguments=("--variant", variant)
                )
                self.assertEqual(completed.returncode, 0, completed.stderr)
                calls = self.adb_calls()
                stops = [call for call in calls if "am force-stop" in call]
                self.assertEqual(
                    stops,
                    [f"shell am force-stop {package}" for package in other_packages],
                    "остановлены не все прочие пакеты (или остановлен свой)",
                )
                for package in other_packages:
                    stop = self.index_of(calls, f"shell am force-stop {package}")
                    self.assertLess(stop, self.index_of(calls, "shell date"), "остановка после отметки logcat")
                    self.assertLess(stop, self.index_of(calls, f"-n {own_package}/"), "остановка после запуска")

    # --- точка отсчёта logcat ---

    def test_logcat_starts_from_device_time_with_milliseconds(self) -> None:
        """С целыми секундами прогон, начатый в ту же секунду, что и конец прошлого, читал его
        строку результата (дефект сессии 03): отсчёт обязан быть с миллисекундами."""
        completed = self.run_smoke("lifecycle", [result_line(LIFECYCLE_OK)])
        self.assertEqual(completed.returncode, 0, completed.stderr)
        logcat = self.adb_calls()[self.index_of(self.adb_calls(), "logcat -v epoch")]
        self.assertIn("-T 1000.123 ", logcat)

    # --- permission ---

    def test_permission_resets_before_start_and_restores_after_success(self) -> None:
        completed = self.run_smoke("permission", [*PERMISSION_STAGES, result_line(PERMISSION_OK)])
        self.assertEqual(completed.returncode, 0, completed.stderr)
        calls = self.adb_calls()
        revoke = self.index_of(calls, f"shell pm revoke {PACKAGE} android.permission.CAMERA")
        clear_before = self.index_of(calls, f"shell pm clear-permission-flags {PACKAGE} android.permission.CAMERA user-set user-fixed")
        launch = self.index_of(calls, "am start -S -W")
        taps = [i for i, call in enumerate(calls) if call == "shell input tap 540 1560"]
        grant = self.index_of(calls, f"shell pm grant {PACKAGE} android.permission.CAMERA")
        self.assertLess(revoke, launch)
        self.assertLess(clear_before, launch)
        self.assertEqual(len(taps), 2, calls)  # два диалога, третий запрос без диалога
        self.assertTrue(all(launch < tap < grant for tap in taps), calls)
        self.assertEqual(calls[-1], f"shell pm clear-permission-flags {PACKAGE} android.permission.CAMERA user-set user-fixed")

    def test_permission_is_restored_when_scenario_fails(self) -> None:
        failed = {"scenario": "permission", "status": "failed", "error": "запрос не ушёл"}
        completed = self.run_smoke("permission", [result_line(failed)])
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn(f"shell pm grant {PACKAGE} android.permission.CAMERA", self.adb_calls())

    def test_permission_is_restored_when_no_result_arrives(self) -> None:
        completed = self.run_smoke("permission", [])
        self.assertEqual(completed.returncode, 3, completed.stderr)
        self.assertIn(f"shell pm grant {PACKAGE} android.permission.CAMERA", self.adb_calls())

    def test_restore_failure_is_printed_but_does_not_mask_exit_code(self) -> None:
        failed = {"scenario": "permission", "status": "failed", "error": "запрос не ушёл"}
        completed = self.run_smoke("permission", [result_line(failed)], failing_pm_command="grant")
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn("не удалось вернуть разрешение камеры", completed.stderr)

    def test_restore_failure_does_not_turn_success_into_failure(self) -> None:
        completed = self.run_smoke("permission", [*PERMISSION_STAGES, result_line(PERMISSION_OK)], failing_pm_command="grant")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("не удалось вернуть разрешение камеры", completed.stderr)

    def test_failed_reset_stops_before_launch_and_still_restores(self) -> None:
        completed = self.run_smoke("permission", [result_line(PERMISSION_OK)], failing_pm_command="revoke")
        self.assertEqual(completed.returncode, 4, completed.stderr)
        calls = self.adb_calls()
        self.assertFalse(any("am start" in call for call in calls), calls)
        self.assertIn(f"shell pm grant {PACKAGE} android.permission.CAMERA", calls)

    def test_missing_dialog_fails_scenario_with_hint(self) -> None:
        self.dump_file.write_text((FIXTURES / "no_button.xml").read_text(encoding="utf-8"), encoding="utf-8")
        completed = self.run_smoke("permission", [stage_line("permission", "dialog_expected", attempt=1)])
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn("кнопка отказа", completed.stderr)
        self.assertIn(f"shell pm grant {PACKAGE} android.permission.CAMERA", self.adb_calls())

    # --- lifecycle ---

    def test_lifecycle_sends_home_then_returns_app_and_touches_no_permissions(self) -> None:
        lines = [stage_line("lifecycle", "ready"), stage_line("lifecycle", "backgrounded"), result_line(LIFECYCLE_OK)]
        completed = self.run_smoke("lifecycle", lines)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        calls = self.adb_calls()
        launch = self.index_of(calls, "am start -S -W")
        home = self.index_of(calls, "shell input keyevent KEYCODE_HOME")
        back = self.index_of(calls, "shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER "
                                    f"-n {PACKAGE}/dev.fasticamera.MainActivity")
        self.assertLess(launch, home)
        self.assertLess(home, back)
        self.assertFalse(any(" pm " in f" {call} " for call in calls), calls)

    def test_lifecycle_leak_makes_script_fail(self) -> None:
        leaking = json.loads(json.dumps(LIFECYCLE_OK))
        leaking["report"]["live_global_refs_at_end"] = 9
        completed = self.run_smoke("lifecycle", [stage_line("lifecycle", "ready"), result_line(leaking)])
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn("утечка глобальных JNI-ссылок", completed.stderr)

    # --- сценарии без действий ---

    def test_motion_runs_without_extra_adb_actions(self) -> None:
        motion = {"scenario": "motion", "status": "passed", "report": {
            "gyro": {"samples": 1200, "rate_hz": 401.7}, "orientation": "portrait", "accelerometer_samples": 300}}
        completed = self.run_smoke("motion", [result_line(motion)])
        self.assertEqual(completed.returncode, 0, completed.stderr)
        calls = self.adb_calls()
        self.assertFalse(any("input" in call or " pm " in f" {call} " for call in calls), calls)

    def test_unknown_scenario_is_usage_error(self) -> None:
        completed = self.run_smoke("nope", [])
        self.assertEqual(completed.returncode, 64, completed.stderr)

    # --- raw-series (сборка REC, denoise 01) ---

    RAW_SERIES_PLAN = '{"camera_id":"2","manual":null,"target":{"frames":60},"regions":"full","settle_ms":300}'
    RAW_SERIES_RESULT = {
        "scenario": "raw-series",
        "status": "passed",
        "report": {
            "camera_id": "2",
            "manual": None,
            "refusal": None,
            "series": {
                "series_id": "20261129-183012_cam2",
                "directory": "/storage/emulated/0/Android/data/dev.fasticamera.rec/files/raw-series/20261129-183012_cam2",
                "outcome": "годна",
                "frames_written": 60,
                "frames_skipped": 0,
                "reader_pool_exhaustions": 0,
                "camera_lost_frames": {"counted": 0},
                "usable": True,
            },
        },
    }

    def test_raw_series_passes_the_plan_in_single_quotes_to_the_device_shell(self) -> None:
        completed = self.run_smoke(
            "raw-series",
            [result_line(self.RAW_SERIES_RESULT)],
            extra_arguments=("--variant", "rec", "--raw-series-plan", self.RAW_SERIES_PLAN),
        )
        self.assertEqual(completed.returncode, 0, completed.stderr + completed.stdout)
        start = self.adb_calls()[self.index_of(self.adb_calls(), "am start")]
        # Командная оболочка устройства обязана получить JSON одним словом: без кавычек она порвала бы его по запятым.
        self.assertIn(f"-e raw_series_plan '{self.RAW_SERIES_PLAN}'", start)
        self.assertIn("dev.fasticamera.rec/", start)
        self.assertIn("серия 20261129-183012_cam2: 60 кадров", completed.stdout + completed.stderr)

    def test_raw_series_failed_series_fails_the_script(self) -> None:
        broken = json.loads(json.dumps(self.RAW_SERIES_RESULT))
        broken["report"]["series"]["usable"] = False
        broken["report"]["series"]["outcome"] = "оборвана: смена камеры"
        completed = self.run_smoke(
            "raw-series",
            [result_line(broken)],
            extra_arguments=("--variant", "rec", "--raw-series-plan", self.RAW_SERIES_PLAN),
        )
        self.assertEqual(completed.returncode, 1, completed.stderr + completed.stdout)
        self.assertIn("оборвана: смена камеры", completed.stdout + completed.stderr)

    def test_raw_series_usage_errors_are_refused_before_touching_the_phone(self) -> None:
        cases = {
            "без плана": ("--variant", "rec"),
            "не rec": ("--raw-series-plan", self.RAW_SERIES_PLAN),
            "кавычка в плане": ("--variant", "rec", "--raw-series-plan", "{\"a\":\"it's\"}"),
        }
        for label, arguments in cases.items():
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")
                completed = self.run_smoke("raw-series", [], extra_arguments=arguments)
                self.assertEqual(completed.returncode, 64, completed.stderr)
                self.assertEqual(self.adb_log.read_text(encoding="utf-8"), "", "adb не должен вызываться")

    def test_plan_flag_is_refused_for_other_scenarios(self) -> None:
        completed = self.run_smoke("motion", [], extra_arguments=("--raw-series-plan", self.RAW_SERIES_PLAN))
        self.assertEqual(completed.returncode, 64, completed.stderr)

    def test_raw_series_default_timeout_is_long_enough_for_a_series(self) -> None:
        environment = dict(os.environ)
        environment.update(
            PATH=f"{self.fake_bin}{os.pathsep}{environment['PATH']}",
            ANDROID_SERIAL=SERIAL,
            FASTICAMERA_APK_PATH=str(self.apk),
            FAKE_ADB_LOG=str(self.adb_log),
            FAKE_LOGCAT_FILE=str(self.logcat_file),
            FAKE_DUMP_FILE=str(self.dump_file),
            FAKE_FAILING_PM_COMMAND="",
        )
        self.logcat_file.write_text(result_line(self.RAW_SERIES_RESULT), encoding="utf-8")
        completed = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "device-smoke.sh"), "--no-build", "--variant", "rec",
             "--raw-series-plan", self.RAW_SERIES_PLAN, "raw-series"],
            capture_output=True, text=True, env=environment, timeout=60,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr + completed.stdout)
        self.assertIn("до 180 с", completed.stdout + completed.stderr)

    # --- raw-stream: скриншоты и каталог артефактов ---

    RAW_STREAM_RESULT = healthy_report()

    def frozen_screen(self) -> None:
        """``adb exec-out`` отдаёт один и тот же кадр: картинка заведомо не меняется между двумя снимками."""
        import struct

        width, height = 8, 10
        pixels = bytes((90, 120, 60, 255)) * (width * height)
        self.dump_file.write_bytes(struct.pack("<IIII", width, height, 1, 0) + pixels)

    def test_raw_stream_takes_two_raw_screenshots_into_the_given_directory_and_judges_them(self) -> None:
        self.frozen_screen()
        artifacts = self.work_dir / "shots"
        completed = self.run_smoke(
            "raw-stream",
            [stage_line("raw-stream", "viewfinder_live"), result_line(self.RAW_STREAM_RESULT)],
            extra_arguments=("--artifacts-dir", str(artifacts)),
        )
        calls = self.adb_calls()
        screencaps = [call for call in calls if call == "exec-out screencap"]
        self.assertEqual(len(screencaps), 2, calls)
        self.assertEqual(
            sorted(path.name for path in artifacts.iterdir()),
            ["viewfinder_a.png", "viewfinder_a.screencap", "viewfinder_b.png", "viewfinder_b.screencap"],
        )
        # Отчёт Rust здоровый, провал даёт только пост-проверка скриншотов: кадр замер.
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn("не меняется", completed.stderr)
        self.assertIn(f"каталог артефактов (скриншоты): {artifacts}", completed.stderr)

    def test_raw_stream_without_artifacts_dir_makes_a_fresh_temp_directory_outside_the_repo(self) -> None:
        self.frozen_screen()
        completed = self.run_smoke(
            "raw-stream", [stage_line("raw-stream", "viewfinder_live"), result_line(self.RAW_STREAM_RESULT)]
        )
        marker = "каталог артефактов (скриншоты): "
        line = next((text for text in completed.stderr.splitlines() if marker in text), None)
        self.assertIsNotNone(line, completed.stderr)
        directory = Path(line.split(marker, 1)[1])
        self.addCleanup(lambda: __import__("shutil").rmtree(directory, ignore_errors=True))
        self.assertTrue((directory / "viewfinder_a.screencap").is_file())
        self.assertNotIn(str(SCRIPTS_DIR.parent), str(directory), "скриншоты не должны попадать в репозиторий")

    # --- video-probe: план видеопробы, маршрут через intent и таймаут по умолчанию ---

    VIDEO_PROBE_PLAN = '{"mode":"single","format":"hlg10","width":3840,"height":2160,"fps":60,"duration_ms":5000,"audio":true}'
    VIDEO_PROBE_RESULT = {
        "scenario": "video-probe",
        "status": "passed",
        "report": {
            "mode": "single",
            "format": "hlg10",
            "codec": "c2.qti.hevc.encoder.hdr",
            "audio": True,
            "frames_submitted_to_surface": 300,
            "video_frames_encoded": 300,
            "audio_samples_encoded": 230,
            "dropped_frames_total": 0,
            "drop_ratio": 0.0,
            "outcome": {"outcome": "recorded", "stats": {"encoded_video_frames": 300}},
        },
    }

    def test_video_probe_passes_plan_in_single_quotes_and_sets_long_timeout(self) -> None:
        environment = dict(os.environ)
        environment.update(
            PATH=f"{self.fake_bin}{os.pathsep}{environment['PATH']}",
            ANDROID_SERIAL=SERIAL,
            FASTICAMERA_APK_PATH=str(self.apk),
            FAKE_ADB_LOG=str(self.adb_log),
            FAKE_LOGCAT_FILE=str(self.logcat_file),
            FAKE_DUMP_FILE=str(self.dump_file),
            FAKE_FAILING_PM_COMMAND="",
        )
        self.logcat_file.write_text(result_line(self.VIDEO_PROBE_RESULT), encoding="utf-8")
        completed = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "device-smoke.sh"), "--no-build", "--variant", "release",
             "--video-probe-plan", self.VIDEO_PROBE_PLAN, "video-probe"],
            capture_output=True, text=True, env=environment, timeout=60,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr + completed.stdout)
        start = self.adb_calls()[self.index_of(self.adb_calls(), "am start")]
        self.assertIn(f"-e video_probe_plan '{self.VIDEO_PROBE_PLAN}'", start)
        self.assertIn("до 180 с", completed.stdout + completed.stderr)

    def test_video_probe_usage_errors_are_refused_before_touching_the_phone(self) -> None:
        cases = {
            "кавычка в плане": ("--variant", "release", "--video-probe-plan", "{\"a\":\"it's\"}"),
            "другой сценарий": ("--video-probe-plan", self.VIDEO_PROBE_PLAN),
        }
        for label, arguments in cases.items():
            scenario = "video-probe" if label == "кавычка в плане" else "motion"
            with self.subTest(label):
                self.adb_log.write_text("", encoding="utf-8")
                completed = self.run_smoke(scenario, [], extra_arguments=arguments)
                self.assertEqual(completed.returncode, 64, completed.stderr)
                self.assertEqual(self.adb_log.read_text(encoding="utf-8"), "", "adb не должен вызываться")

    def test_scenario_without_screenshots_makes_no_artifacts_directory(self) -> None:
        completed = self.run_smoke("lifecycle", [result_line(LIFECYCLE_OK)])
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertNotIn("каталог артефактов", completed.stderr)

    def test_capture_denoise_and_dng_mode_flags_reject_bad_values_and_other_scenarios(self) -> None:
        for arguments in (
            ("--dng-mode", "raw"),
            ("--denoise-mode", "bm3d"),
        ):
            self.adb_log.write_text("", encoding="utf-8")
            completed = self.run_smoke("capture", [], extra_arguments=arguments)
            self.assertEqual(completed.returncode, 64, completed.stderr)
            self.assertEqual(self.adb_log.read_text(encoding="utf-8"), "")
        for arguments in (
            ("--dng-mode", "cleaned"),
            ("--denoise-mode", "chroma_only"),
        ):
            self.adb_log.write_text("", encoding="utf-8")
            completed = self.run_smoke("viewfinder", [], extra_arguments=arguments)
            self.assertEqual(completed.returncode, 64, completed.stderr)
            self.assertEqual(self.adb_log.read_text(encoding="utf-8"), "")


if __name__ == "__main__":
    unittest.main()
