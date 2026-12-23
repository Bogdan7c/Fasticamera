"""Тесты переноса сцен и серий RAW: подставной adb и подставной проверяющий бинарь, телефон не нужен.

Здесь — сценарии выбора, проверки и удаления на телефоне. Докачка, ход и скорость — в ``test_raw_series_pull_resume.py``.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
import raw_series_pull_config as config  # noqa: E402
from device_thermal_log import AdbResult  # noqa: E402
from raw_series_pull_fakes import LEGACY_ROOT, SCENES_ROOT, SERIAL, FakePhone  # noqa: E402
from raw_series_pull_manifest import expected_file_names  # noqa: E402

# Эталон сцены, написанный настоящим писателем (``crates/raw-series/tests/scene_fixture.rs``).
REAL_SCENE_FIXTURE = Path(__file__).resolve().parent.parent.parent / "crates/raw-series/tests/fixtures/v2_scene"


class FakeChecker:
    def __init__(self, exit_code: int = 0) -> None:
        self.exit_code = exit_code
        self.checked: list[str] = []

    def __call__(self, directory: Path) -> pull.CheckerVerdict:
        self.checked.append(directory.name)
        return pull.CheckerVerdict(self.exit_code, '{"problems": []}')


class PullTestCase(unittest.TestCase):
    """Общая обвязка: подставной телефон и проверяющий, временный каталог назначения, запуск ``pull``."""

    def setUp(self) -> None:
        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.destination = Path(self._temporary.name) / "dest"
        self.phone = FakePhone()
        self.checker = FakeChecker()
        self.output: list[str] = []

    def run_main(self, *extra: str, free_bytes: int = 10 * 1024**3) -> int:
        usage = mock.Mock(free=free_bytes)
        with mock.patch.object(pull.shutil, "disk_usage", return_value=usage):
            return pull.main(
                ["pull", "--dest", str(self.destination), "--transport", "adb", "--streams", "1", *extra],
                run_adb=self.phone,
                stream_adb=self.phone.stream,
                checker=self.checker,
                environment={"ANDROID_SERIAL": SERIAL},
                report=self.output.append,
            )

    def run_list(self, *extra: str) -> int:
        return pull.main(
            ["list", "--transport", "adb", *extra], run_adb=self.phone, environment={"ANDROID_SERIAL": SERIAL}, report=self.output.append
        )

    def row_of(self, record_id: str) -> str:
        """Строка итоговой таблицы про запись (последний вывод)."""
        lines = [line for line in self.output[-1].splitlines() if line.startswith(record_id)]
        self.assertEqual(len(lines), 1, self.output[-1])
        return lines[0]

    def assert_downloaded_bytes_equal_phone_originals(self, record_id: str, originals: dict[str, bytes]) -> None:
        """Каждый файл записи на ПК побайтно равен файлу телефона (и лишних нет)."""
        downloaded = {entry.name: entry.read_bytes() for entry in (self.destination / record_id).iterdir()}
        self.assertEqual(downloaded, originals)


class ReferenceFramesExpectedTest(unittest.TestCase):
    """Кадры-эталоны (FR124): манифест печатает индекс, байты обязаны лежать рядом до скачивания и удаления."""

    def test_the_reference_bytes_are_expected_exactly_when_their_index_is_sealed(self) -> None:
        sealed = {"name": "reference-video.frames.jsonl", "bytes": 10, "crc32c": "00000000"}
        gyro = {"name": "gyro.jsonl", "bytes": 10, "crc32c": "00000000"}
        self.assertEqual(
            expected_file_names({"files": [gyro, sealed]}),
            ["gyro.jsonl", "reference-video.frames.jsonl", "reference-video.frames.bin"],
        )
        self.assertEqual(expected_file_names({"files": [gyro]}), ["gyro.jsonl"])


class PullScenarioTest(PullTestCase):
    def test_valid_series_is_pulled_checked_and_deleted_on_phone(self) -> None:
        self.phone.add_series("s1")
        originals = self.phone.original_files("s1")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assert_downloaded_bytes_equal_phone_originals("s1", originals)
        self.assertEqual(self.checker.checked, ["s1"])
        self.assertEqual(len(self.phone.delete_calls()), 1)
        self.assertNotIn("s1", self.phone.records)
        self.assertFalse((self.destination / config.INCOMING_DIRECTORY_NAME).exists())
        table = self.output[-1]
        self.assertIn("s1", table)
        self.assertIn("2", table)  # пропусков из манифеста

    def test_checker_problems_keep_series_on_phone_and_exit_1(self) -> None:
        self.phone.add_series("s1")
        self.checker.exit_code = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("s1", self.phone.records)

    def test_checker_that_cannot_read_the_record_keeps_it_on_the_phone(self) -> None:
        self.phone.add_scene("scene-x", {"kind": "stopped"})
        self.checker.exit_code = 2
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("не читается", self.row_of("scene-x"))

    def test_extra_bytes_from_the_phone_are_caught_erased_and_skip_the_checker(self) -> None:
        self.phone.add_series("s1")
        self.phone.extra_bytes_on_frames = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(self.checker.checked, [])
        self.assertFalse((self.destination / "s1").exists())
        self.assertIn("принято 4097 Б, а на телефоне 4096 Б", self.row_of("s1"))
        self.assertFalse(list((self.destination / config.INCOMING_DIRECTORY_NAME / "s1").glob("frames.bin*")))

    def test_unfinished_series_skipped_without_flag(self) -> None:
        self.phone.add_series("s1", state="in_progress")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("--include-unfinished", self.output[-1])

    def test_unfinished_series_transferred_with_flag_but_never_deleted_on_phone(self) -> None:
        self.phone.add_series("s1", state="in_progress")
        originals = self.phone.original_files("s1")
        self.assertEqual(self.run_main("--include-unfinished"), pull.EXIT_OK)
        self.assert_downloaded_bytes_equal_phone_originals("s1", originals)
        self.assertEqual(self.phone.delete_calls(), [])  # даже если проверка согласна: оборванную не удаляем никогда
        self.assertIn("s1", self.phone.records)
        self.assertIn("не удаляется никогда", self.row_of("s1"))

    def test_not_enough_disk_space_stops_before_any_pull(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main(free_bytes=1024), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])

    def test_keep_on_phone_does_not_delete(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main("--keep-on-phone"), pull.EXIT_OK)
        self.assertTrue((self.destination / "s1").is_dir())
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("s1", self.phone.records)

    def test_already_transferred_series_is_not_pulled_again_but_deleted_when_valid(self) -> None:
        self.phone.add_series("s1")
        self.assertEqual(self.run_main("--keep-on-phone"), pull.EXIT_OK)
        self.phone.commands.clear()
        self.phone.stream_calls.clear()
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(len(self.phone.delete_calls()), 1)
        self.assertNotIn("s1", self.phone.records)

    def test_existing_destination_with_other_size_is_not_overwritten_nor_deleted(self) -> None:
        self.phone.add_series("s1")
        (self.destination / "s1").mkdir(parents=True)
        (self.destination / "s1" / "frames.bin").write_bytes(b"xx")
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual((self.destination / "s1" / "frames.bin").read_bytes(), b"xx")
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])

    def test_one_bad_series_does_not_block_deleting_the_good_one(self) -> None:
        self.phone.add_series("a-bad")
        self.phone.add_series("b-good")
        verdicts = {"a-bad": 1, "b-good": 0}
        self.checker = mock.Mock(side_effect=lambda d: pull.CheckerVerdict(verdicts[d.name], "{}"))
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(set(self.phone.records), {"a-bad"})

    def test_unsafe_record_name_never_reaches_rm(self) -> None:
        self.phone.records["bad name; x"] = mock.Mock(root=SCENES_ROOT, manifest_text="{}", files={})
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("недопустимое имя записи", self.output[-1])

    def test_no_device_exit_2_and_usage_error_64(self) -> None:
        no_device = lambda command: AdbResult(0, "List of devices attached\n", "")  # noqa: E731
        code = pull.main(["list", "--transport", "adb"], run_adb=no_device, environment={}, report=self.output.append)
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)
        self.assertEqual(pull.main(["bogus"], run_adb=no_device, environment={}), pull.EXIT_USAGE)

    def test_missing_checker_file_exit_2(self) -> None:
        self.phone.add_series("s1")
        code = pull.main(
            ["pull", "--dest", str(self.destination), "--transport", "adb", "--checker", "/nonexistent/raw-series-check"],
            run_adb=self.phone,
            environment={"ANDROID_SERIAL": SERIAL},
        )
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)
        self.assertEqual(self.phone.delete_calls(), [])

    def test_adb_failure_listing_records_is_a_clear_message_and_exit_1(self) -> None:
        self.phone.list_failure = AdbResult(1, "", "adb: device offline")
        error_output = mock.Mock()
        with mock.patch.object(sys, "stderr", error_output):
            self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        printed = "".join(call.args[0] for call in error_output.write.call_args_list)
        self.assertIn("device offline", printed)
        self.assertNotIn("Traceback", printed)

    def test_empty_phone_is_not_an_error(self) -> None:
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertIn("нет записей", self.output[-1])


class PullSelectionTest(PullTestCase):
    """Какие записи забираются: все закрытые, самая поздняя, перечисленные по имени."""

    def add_three_scenes_where_the_middle_name_is_the_latest(self) -> None:
        # Имена идут не по времени: «последняя по времени» не равна «последняя по алфавиту».
        self.phone.add_scene("a-old", {"kind": "stopped"}, started_millis=1_000)
        self.phone.add_scene("b-newest", {"kind": "stopped"}, started_millis=3_000)
        self.phone.add_scene("c-middle", {"kind": "stopped"}, started_millis=2_000)

    def test_last_takes_only_the_latest_by_start_time(self) -> None:
        self.add_three_scenes_where_the_middle_name_is_the_latest()
        self.assertEqual(self.run_main("--last"), pull.EXIT_OK)
        self.assertEqual(self.checker.checked, ["b-newest"])
        self.assertEqual(set(self.phone.records), {"a-old", "c-middle"})
        self.assertTrue((self.destination / "b-newest").is_dir())
        self.assertFalse((self.destination / "a-old").exists())

    def test_name_takes_only_the_named_records_one_or_several(self) -> None:
        self.add_three_scenes_where_the_middle_name_is_the_latest()
        self.assertEqual(self.run_main("--name", "a-old"), pull.EXIT_OK)
        self.assertEqual(self.checker.checked, ["a-old"])
        self.assertEqual(self.run_main("--name", "b-newest", "c-middle"), pull.EXIT_OK)
        self.assertEqual(self.checker.checked, ["a-old", "b-newest", "c-middle"])
        self.assertEqual(self.phone.records, {})

    def test_unknown_name_is_an_error_and_nothing_is_pulled(self) -> None:
        self.add_three_scenes_where_the_middle_name_is_the_latest()
        self.assertEqual(self.run_main("--name", "a-old", "no-such"), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])

    def test_last_together_with_name_is_a_usage_error(self) -> None:
        self.add_three_scenes_where_the_middle_name_is_the_latest()
        self.assertEqual(self.run_main("--last", "--name", "a-old"), pull.EXIT_USAGE)
        self.assertEqual(self.phone.pull_calls(), [])

    def test_without_choice_all_closed_are_taken_and_unfinished_stay(self) -> None:
        self.add_three_scenes_where_the_middle_name_is_the_latest()
        self.phone.add_scene("d-open", ending=None, started_millis=4_000)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(set(self.phone.records), {"d-open"})
        self.assertIn("--include-unfinished", self.row_of("d-open"))
        self.assertEqual(sorted(self.checker.checked), ["a-old", "b-newest", "c-middle"])

    def test_last_that_is_unfinished_is_not_pulled_without_flag(self) -> None:
        self.phone.add_scene("a-closed", {"kind": "stopped"}, started_millis=1_000)
        self.phone.add_scene("b-open", ending=None, started_millis=2_000)
        self.assertEqual(self.run_main("--last"), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(set(self.phone.records), {"a-closed", "b-open"})

    def test_scenes_and_old_series_are_both_found_and_pulled(self) -> None:
        self.phone.add_scene("scene-1", {"kind": "stopped"})
        self.phone.add_series("series-1")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(sorted(self.checker.checked), ["scene-1", "series-1"])
        self.assertEqual(self.phone.records, {})

    def test_same_name_in_both_directories_is_refused_without_touching_anything(self) -> None:
        def adb_with_the_same_name_in_both_roots(command: list[str]) -> AdbResult:
            self.assertEqual(command[3:6], ["shell", "ls", "-1"])  # дальше листинга дело не должно зайти
            return AdbResult(0, "same\n", "")

        phone = pull.PhoneRecords(adb_with_the_same_name_in_both_roots, SERIAL, config.DEFAULT_PACKAGE)
        with self.assertRaisesRegex(pull.PullError, "одно имя записи в двух каталогах телефона: same"):
            phone.list_locations()

    def test_package_selects_release_or_debug_directory_on_the_phone(self) -> None:
        self.phone.add_scene("scene-1", {"kind": "stopped"})
        self.run_main()
        release_listing = [c for c in self.phone.commands if c[3:6] == ["shell", "ls", "-1"]]
        self.assertEqual(
            [c[6] for c in release_listing],
            [SCENES_ROOT, LEGACY_ROOT],
        )
        self.phone.commands.clear()
        self.run_main("--package", "dev.fasticamera.debug")
        debug_listing = [c[6] for c in self.phone.commands if c[3:6] == ["shell", "ls", "-1"]]
        self.assertEqual(
            debug_listing,
            [
                "/sdcard/Android/data/dev.fasticamera.debug/files/raw-scenes",
                "/sdcard/Android/data/dev.fasticamera.debug/files/raw-series",
            ],
        )

    def test_default_destination_is_raw_scenes_in_captures_folder(self) -> None:
        self.assertEqual(config.DEFAULT_DESTINATION, Path.home() / "fasticamera-captures" / "raw-scenes")
        self.assertEqual(config.DEFAULT_PACKAGE, "dev.fasticamera")


SIZE_LIMIT = {"kind": "size_limit"}
RECORDER_LOST = {
    "kind": "recorder_lost",
    "stream": "main",
    "sequence": 42,
    "sensor_timestamp": 123456789,
    "reason": "queue_overflow",
}


class SceneScenarioTest(PullTestCase):
    """Сцены (версия 2) идут теми же путями, что серии: те же шаги переноса, свои причины конца и версии."""

    def test_scene_ended_by_size_limit_is_valid_transferred_and_deleted(self) -> None:
        self.phone.add_scene("scene-limit", SIZE_LIMIT)
        originals = self.phone.original_files("scene-limit")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assert_downloaded_bytes_equal_phone_originals("scene-limit", originals)
        self.assertEqual(self.checker.checked, ["scene-limit"])
        self.assertNotIn("scene-limit", self.phone.records)
        row = self.row_of("scene-limit")
        for expected in ("сцена", "7", "остановлена пределом объёма", config.NO_VALUE_MARK):
            self.assertIn(expected, row)
        self.assertNotIn("потери камеры", row)  # потерь камеры нет — не шумим

    def test_scene_lost_by_recorder_is_valid_and_deleted_and_names_the_reason(self) -> None:
        self.phone.add_scene("scene-lost", RECORDER_LOST, camera_lost_frames=5)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertTrue((self.destination / "scene-lost").is_dir())
        self.assertNotIn("scene-lost", self.phone.records)  # потеря рекордера — годная сцена, как сказано в формате
        row = self.row_of("scene-lost")
        for expected in ("рекордер потерял кадр", "основной поток", "кадр №42", "очередь записи переполнена", "потери камеры: 5"):
            self.assertIn(expected, row)

    def test_every_scene_ending_has_readable_text(self) -> None:
        endings = {
            "scene-stopped": ({"kind": "stopped"}, "остановлена"),
            "scene-space": ({"kind": "out_of_space"}, "кончилось место"),
            "scene-write": ({"kind": "write_failed", "message": "I/O error"}, "накопитель отказал при записи (I/O error)"),
            "scene-camera": (
                {"kind": "camera_interrupted", "cause": {"kind": "camera_disconnected"}},
                "камера перестала отдавать кадры (камеру забрало другое приложение",
            ),
            "scene-new": ({"kind": "from_the_future"}, "неизвестная причина конца (from_the_future)"),
        }
        for scene_id, (ending, _) in endings.items():
            self.phone.add_scene(scene_id, ending)
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        for scene_id, (_, expected_text) in endings.items():
            self.assertIn(expected_text, self.row_of(scene_id))

    def test_unfinished_scene_skipped_without_flag_and_transferred_with_it_but_kept_on_phone(self) -> None:
        self.phone.add_scene("scene-open")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("--include-unfinished", self.row_of("scene-open"))
        self.assertEqual(self.run_main("--include-unfinished"), pull.EXIT_OK)
        self.assertTrue((self.destination / "scene-open").is_dir())
        self.assertEqual(self.checker.checked, ["scene-open"])
        self.assertIn("scene-open", self.phone.records)  # оборванная сцена с телефона не удаляется никогда

    def test_scene_rejected_by_checker_stays_on_phone_and_exits_1(self) -> None:
        self.phone.add_scene("scene-bad", SIZE_LIMIT)
        self.checker.exit_code = 1
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertIn("scene-bad", self.phone.records)
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertTrue((self.destination / "scene-bad").is_dir())  # негодная лежит на ПК для разбора
        self.assertIn("негодная", self.row_of("scene-bad"))

    def test_unknown_version_is_neither_pulled_nor_deleted_even_with_unfinished_flag(self) -> None:
        self.phone.add_scene("scene-v3", SIZE_LIMIT, version=3)
        for extra in ((), ("--include-unfinished",)):
            self.assertEqual(self.run_main(*extra), pull.EXIT_PROBLEMS)
            self.assertIn("версия 3 не поддерживается этим сценарием", self.row_of("scene-v3"))
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(self.checker.checked, [])
        self.assertIn("scene-v3", self.phone.records)
        self.assertFalse((self.destination / "scene-v3").exists())

    def test_unknown_version_does_not_block_valid_neighbours(self) -> None:
        self.phone.add_scene("a-future", SIZE_LIMIT, version=3)
        self.phone.add_scene("b-scene", SIZE_LIMIT)
        self.phone.add_series("c-series")
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(set(self.phone.records), {"a-future"})  # сцена и серия перенесены и удалены, версия 3 осталась

    def test_list_shows_kind_state_size_length_frames_and_ending_and_changes_nothing(self) -> None:
        segments = [
            self.main_segment(run=0, first=10_000_000_000, last=12_000_000_000),
            self.main_segment(run=0, first=12_000_000_000, last=15_000_000_000),
            self.main_segment(run=1, first=100_000_000_000, last=101_000_000_000),
            {"segment": {"stream": "secondary", "number": 0}, "run": 0,
             "span": {"first_timestamp": 0, "last_timestamp": 900_000_000_000}},
        ]
        self.phone.add_series("a-series")
        self.phone.add_scene("b-limit", SIZE_LIMIT, segments=segments)
        self.phone.add_scene("c-lost", RECORDER_LOST, camera_lost_frames=5)
        self.phone.add_scene("d-open")
        self.phone.add_scene("e-future", SIZE_LIMIT, version=3)
        self.assertEqual(self.run_list(), pull.EXIT_PROBLEMS)  # неподдержанная версия — проблема, её нельзя молча терять
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertEqual(set(self.phone.records), {"a-series", "b-limit", "c-lost", "d-open", "e-future"})
        self.assertRegex(self.row_of("a-series"), r"серия\s+закрыта\s+\S+ МБ\s+—\s+3\s+2\s+completed")
        # Длина сцены: основной поток, непрерывные потоки по отдельности: (15-10) + (101-100) = 6 с; вторая камера и пауза не в счёт.
        self.assertRegex(self.row_of("b-limit"), r"сцена\s+закрыта\s+\S+ МБ\s+6 с\s+7\s+—\s+остановлена пределом объёма")
        self.assertIn("потери камеры: 5", self.row_of("c-lost"))
        self.assertRegex(self.row_of("d-open"), r"сцена\s+оборвана\s+\S+ МБ\s+\?\s+7\s+—\s+in_progress")
        self.assertRegex(self.row_of("e-future"), r"версия 3\s+\?\s+\S+ МБ\s+\?\s+\?\s+\?\s+версия 3 не поддерживается этим сценарием")

    @staticmethod
    def main_segment(run: int, first: int, last: int) -> dict:
        return {
            "segment": {"stream": "main", "number": run},
            "run": run,
            "span": {"first_timestamp": first, "last_timestamp": last},
        }

    def test_list_of_valid_scenes_exits_ok(self) -> None:
        self.phone.add_scene("scene-limit", SIZE_LIMIT)
        self.assertEqual(self.run_list(), pull.EXIT_OK)

    def test_list_of_empty_phone_says_so(self) -> None:
        self.assertEqual(self.run_list(), pull.EXIT_OK)
        self.assertIn("нет записей", self.output[-1])


class RealWriterFixtureTest(PullTestCase):
    """Манифест и файлы не придуманы тестом, а написаны Rust-писателем (эталон формата): имена полей и суммы сверены с ним."""

    def test_real_scene_is_pulled_byte_for_byte_with_every_file_and_deleted_after_a_good_check(self) -> None:
        self.phone.add_directory("real-scene", REAL_SCENE_FIXTURE)
        originals = self.phone.original_files("real-scene")
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assert_downloaded_bytes_equal_phone_originals("real-scene", originals)
        self.assertIn("main-0000.frames.bin", originals)  # в каталоге есть и сегменты, и датчики, и звук, и журнал
        self.assertRegex(self.row_of("real-scene"), r"сцена\s+37\s+—\s+остановлена; потери камеры: 1")
        self.assertNotIn("real-scene", self.phone.records)

    def test_scene_with_a_file_listed_in_the_manifest_but_missing_on_the_phone_is_not_touched(self) -> None:
        self.phone.add_directory("real-scene", REAL_SCENE_FIXTURE)
        del self.phone.records["real-scene"].files["gyro.jsonl"]
        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.phone.pull_calls(), [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("gyro.jsonl", self.row_of("real-scene"))

    def test_unfinished_real_manifest_stays_on_the_phone(self) -> None:
        """«Ещё пишется» решает состояние, даже если к тексту исхода добавлены потери камеры."""
        manifest = json.loads((REAL_SCENE_FIXTURE / "series.json").read_text(encoding="utf-8"))
        manifest["outcome"] = {"state": "in_progress"}
        self.phone.add_manifest("real-open", manifest, 4096)
        self.run_main()
        self.assertIn("real-open", self.phone.records)
        self.assertFalse((self.destination / "real-open").exists())


if __name__ == "__main__":
    unittest.main()
