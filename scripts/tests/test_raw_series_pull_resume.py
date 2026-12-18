"""Тесты докачки, суммы CRC32C, хода и скорости забора, настоящего потокового чтения adb.

Обрыв связи задаётся подставному телефону заранее; проверяется итог: байты на ПК равны байтам телефона, целые файлы
второй раз не запрашиваются, на телефоне ничего не удалено до годной проверки.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
import raw_series_pull_config as config  # noqa: E402
import raw_series_pull_download as download  # noqa: E402
from raw_series_pull_common import format_duration  # noqa: E402
from raw_series_pull_fakes import StreamCall  # noqa: E402
from raw_series_pull_manifest import file_seals  # noqa: E402
from test_raw_series_pull import REAL_SCENE_FIXTURE, PullTestCase  # noqa: E402

MIB = 1024**2


class ResumeAfterBrokenConnectionTest(PullTestCase):
    def incoming_of(self, record_id: str) -> Path:
        return self.destination / config.INCOMING_DIRECTORY_NAME / record_id

    def test_connection_lost_mid_file_then_rerun_continues_from_the_stop_point_without_duplicate_or_lost_bytes(self) -> None:
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=5000)
        originals = self.phone.original_files("scene-a")
        self.phone.drop_connection_after["frames.bin"] = 1700

        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        part = self.incoming_of("scene-a") / ("frames.bin" + config.PARTIAL_SUFFIX)
        self.assertEqual(part.read_bytes(), originals["frames.bin"][:1700])  # скачанное сохранено, и это ровно префикс
        self.assertFalse((self.destination / "scene-a").exists())
        self.assertEqual(self.checker.checked, [])  # недокачанное не проверяется
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertIn("докачает с этого места", self.row_of("scene-a"))

        self.phone.stream_calls.clear()
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.stream_calls[0], StreamCall("frames.bin", 1700))  # продолжили с байта 1700, не с нуля
        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)
        self.assertEqual(self.checker.checked, ["scene-a"])
        self.assertNotIn("scene-a", self.phone.records)
        self.assertFalse((self.destination / config.INCOMING_DIRECTORY_NAME).exists())
        self.assertIn("докачано с места остановки файлов: 1", self.row_of("scene-a"))

    def test_files_that_were_already_whole_are_not_requested_again_after_a_drop_on_the_last_file(self) -> None:
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=5000)
        originals = self.phone.original_files("scene-a")
        self.phone.drop_connection_after["series.json"] = 20  # файлы идут по алфавиту: series.json последний

        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        # Большие файлы первыми, и ошибка последнего не отменила остальные: все три запрошены.
        self.assertEqual({call.file_name for call in self.phone.stream_calls}, {"frames.bin", "frames.jsonl", "series.json"})

        self.phone.stream_calls.clear()
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.stream_calls, [StreamCall("series.json", 20)])  # только хвост последнего файла
        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)

    def test_ctrl_c_keeps_the_download_and_the_next_run_resumes(self) -> None:
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=5000)
        originals = self.phone.original_files("scene-a")
        self.phone.interrupt_with_ctrl_c_after["frames.bin"] = 2500

        self.assertEqual(self.run_main(), pull.EXIT_INTERRUPTED)
        part = self.incoming_of("scene-a") / ("frames.bin" + config.PARTIAL_SUFFIX)
        self.assertEqual(part.read_bytes(), originals["frames.bin"][:2500])
        self.assertEqual(self.phone.delete_calls(), [])

        self.phone.stream_calls.clear()
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertEqual(self.phone.stream_calls[0], StreamCall("frames.bin", 2500))
        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)

    def test_resume_of_a_real_scene_file_passes_the_manifest_crc_check(self) -> None:
        """На настоящих файлах: сумма из манифеста сходится только если стык после обрыва не потерял и не дублировал байт."""
        self.phone.add_directory("real-scene", REAL_SCENE_FIXTURE)
        originals = self.phone.original_files("real-scene")
        sealed_names = file_seals(json.loads(self.phone.records["real-scene"].manifest_text))
        self.assertIn("gyro.jsonl", sealed_names)  # файл с печатью в манифесте: сумма проверяется при докачке
        self.phone.drop_connection_after["gyro.jsonl"] = 100

        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.phone.stream_calls.clear()
        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertIn(StreamCall("gyro.jsonl", 100), self.phone.stream_calls)
        self.assert_downloaded_bytes_equal_phone_originals("real-scene", originals)

    def test_partial_with_a_wrong_prefix_fails_the_crc_is_erased_and_the_third_run_succeeds(self) -> None:
        self.phone.add_directory("real-scene", REAL_SCENE_FIXTURE)
        originals = self.phone.original_files("real-scene")
        incoming = self.incoming_of("real-scene")
        incoming.mkdir(parents=True)
        corrupt_prefix = bytes(byte ^ 0xFF for byte in originals["gravity.jsonl"][:50])
        (incoming / "gravity.jsonl.part").write_bytes(corrupt_prefix)

        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(self.checker.checked, [])
        self.assertEqual(self.phone.delete_calls(), [])
        self.assertFalse((incoming / "gravity.jsonl.part").exists())  # порча стёрта, а не докачана дальше
        self.assertIn("CRC32C не сошлась", self.row_of("real-scene"))

        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assert_downloaded_bytes_equal_phone_originals("real-scene", originals)

    def test_whole_file_with_the_right_size_but_a_wrong_sum_is_downloaded_again(self) -> None:
        self.phone.add_directory("real-scene", REAL_SCENE_FIXTURE)
        originals = self.phone.original_files("real-scene")
        incoming = self.incoming_of("real-scene")
        incoming.mkdir(parents=True)
        spoiled = bytearray(originals["config-app-settings.json"])
        spoiled[0] ^= 0xFF
        (incoming / "config-app-settings.json").write_bytes(bytes(spoiled))

        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertIn(StreamCall("config-app-settings.json", 0), self.phone.stream_calls)
        self.assert_downloaded_bytes_equal_phone_originals("real-scene", originals)

    def test_partial_longer_than_the_phone_file_is_discarded_and_downloaded_from_zero(self) -> None:
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=3000)
        originals = self.phone.original_files("scene-a")
        incoming = self.incoming_of("scene-a")
        incoming.mkdir(parents=True)
        (incoming / "frames.bin.part").write_bytes(b"\x01" * 9000)

        self.assertEqual(self.run_main(), pull.EXIT_OK)
        self.assertIn(StreamCall("frames.bin", 0), self.phone.stream_calls)
        self.assert_downloaded_bytes_equal_phone_originals("scene-a", originals)

    def test_an_unfinished_download_of_one_scene_does_not_block_another(self) -> None:
        self.phone.add_scene("a-broken", {"kind": "stopped"}, frames_size=5000)
        self.phone.add_scene("b-fine", {"kind": "stopped"}, frames_size=5000)
        self.phone.drop_connection_after["frames.bin"] = 1000  # сработает на первой сцене по алфавиту

        self.assertEqual(self.run_main(), pull.EXIT_PROBLEMS)
        self.assertEqual(set(self.phone.records), {"a-broken"})
        self.assertTrue((self.incoming_of("a-broken") / "frames.bin.part").exists())
        self.assertTrue((self.destination / "b-fine").is_dir())


class AlreadyDownloadedAccountingTest(unittest.TestCase):
    def test_whole_and_partial_files_count_once_and_never_more_than_the_phone_size(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            incoming = Path(directory)
            (incoming / "whole.bin").write_bytes(b"a" * 100)
            (incoming / "partial.bin.part").write_bytes(b"b" * 30)
            (incoming / "oversized.bin.part").write_bytes(b"c" * 900)
            sizes = {"whole.bin": 100, "partial.bin": 80, "oversized.bin": 50, "absent.bin": 70}
            self.assertEqual(pull.already_downloaded_bytes(incoming, sizes), 100 + 30 + 50)
            self.assertEqual(pull.already_downloaded_bytes(incoming / "missing", sizes), 0)


class Crc32cTest(unittest.TestCase):
    def test_standard_check_value(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "check.bin"
            path.write_bytes(b"123456789")
            self.assertEqual(download.crc32c_of_file(path), "e3069283")  # общепринятый контрольный вектор CRC-32C

    def test_matches_every_seal_written_by_the_real_rust_writer(self) -> None:
        manifest = json.loads((REAL_SCENE_FIXTURE / "series.json").read_text(encoding="utf-8"))
        seals = file_seals(manifest)
        self.assertGreater(len(seals), 10)
        for name, seal in seals.items():
            self.assertEqual(download.crc32c_of_file(REAL_SCENE_FIXTURE / name), seal.crc32c, name)


class TransferProgressTest(unittest.TestCase):
    """Ход: строка не чаще интервала, скорость считается по принятому в этом запуске, оставшееся время — по ней."""

    def make_progress(self, total_mib: int, times: list[float], lines: list[str]) -> download.TransferProgress:
        ticks = iter(times)
        return download.TransferProgress("scene-a", total_mib * MIB, lines.append, lambda: next(ticks), interval_seconds=5.0)

    def test_line_shows_done_total_percent_rate_and_remaining_time(self) -> None:
        lines: list[str] = []
        progress = self.make_progress(100, [0.0, 10.0], lines)  # старт в 0 с, кусок принят в 10 с
        progress.add_received(10 * MIB)
        self.assertEqual(lines, ["scene-a: 10.0 МБ из 100.0 МБ (10%), 1.0 МБ/с, осталось ~1 мин 30 с"])

    def test_line_is_printed_no_more_often_than_the_interval(self) -> None:
        lines: list[str] = []
        progress = self.make_progress(100, [0.0, 1.0, 2.0, 4.9, 5.0, 6.0, 9.9], lines)
        for _ in range(6):
            progress.add_received(MIB)
        self.assertEqual(len(lines), 1)  # только на 5.0 с

    def test_resumed_bytes_count_as_done_but_not_as_speed(self) -> None:
        lines: list[str] = []
        progress = self.make_progress(100, [0.0, 10.0], lines)
        progress.credit_existing(50 * MIB)
        progress.add_received(10 * MIB)
        self.assertEqual(lines, ["scene-a: 60.0 МБ из 100.0 МБ (60%), 1.0 МБ/с, осталось ~40 с"])

    def test_summary_gives_received_bytes_time_and_average_speed(self) -> None:
        lines: list[str] = []
        progress = self.make_progress(100, [0.0, 2.0, 20.0], lines)
        progress.add_received(40 * MIB)  # на 2 с (до интервала строки нет)
        self.assertEqual(progress.summary_line(), "scene-a: принято 40.0 МБ за 20 с, средняя скорость 2.0 МБ/с")

    def test_duration_text(self) -> None:
        self.assertEqual(
            [format_duration(seconds) for seconds in (0, 45, 185, 3725)], ["0 с", "45 с", "3 мин 05 с", "1 ч 02 мин"]
        )


class ProgressInTheWholeRunTest(PullTestCase):
    def test_run_prints_progress_lines_and_the_final_average_speed(self) -> None:
        self.phone.add_scene("scene-a", {"kind": "stopped"}, frames_size=50_000)
        ticks = iter(range(0, 10_000, 3))  # каждое обращение к часам — на 3 с позже: интервал в 5 с проходит каждые два куска
        with mock.patch.object(pull.shutil, "disk_usage", return_value=mock.Mock(free=10 * 1024**3)):
            code = pull.main(
                ["pull", "--dest", str(self.destination), "--transport", "adb", "--streams", "1"],
                run_adb=self.phone,
                stream_adb=self.phone.stream,
                checker=self.checker,
                environment={"ANDROID_SERIAL": "FAKE-SERIAL"},
                report=self.output.append,
                clock=lambda: float(next(ticks)),
            )
        self.assertEqual(code, pull.EXIT_OK)
        progress_lines = [line for line in self.output if line.startswith("scene-a: ") and "из" in line]
        self.assertGreaterEqual(len(progress_lines), 3)
        self.assertLess(len(progress_lines), 50)  # не по строке на каждый из ~50 кусков
        for line in progress_lines:
            self.assertRegex(line, r"\d+\.\d (МБ|ГБ) из \d+\.\d (МБ|ГБ) \(\d+%\), \d+\.\d МБ/с, осталось ~")
        summaries = [line for line in self.output if "средняя скорость" in line]
        self.assertEqual(len(summaries), 2)  # по записи и общая в конце


class RealStreamerTest(unittest.TestCase):
    """Настоящий потоковый читатель (``stream_adb_subprocess``) на обычных процессах: adb для него — просто команда."""

    def test_streams_all_bytes_in_order_across_many_chunks(self) -> None:
        payload_size = 3 * config.STREAM_CHUNK_BYTES + 12345
        script = f"import sys; sys.stdout.buffer.write(bytes(i % 251 for i in range({payload_size})))"
        received = bytearray()
        result = download.stream_adb_subprocess([sys.executable, "-c", script], received.extend)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(bytes(received), bytes(i % 251 for i in range(payload_size)))

    def test_nonzero_exit_and_stderr_are_reported(self) -> None:
        script = "import sys; sys.stdout.buffer.write(b'abc'); sys.stderr.write('device offline'); sys.exit(3)"
        received = bytearray()
        result = download.stream_adb_subprocess([sys.executable, "-c", script], received.extend)
        self.assertEqual((result.returncode, bytes(received)), (3, b"abc"))
        self.assertIn("device offline", result.stderr)

    def test_silent_stream_is_cut_after_the_stall_timeout_keeping_what_arrived(self) -> None:
        script = "import sys, time; sys.stdout.buffer.write(b'head'); sys.stdout.flush(); time.sleep(30)"
        received = bytearray()
        result = download.stream_adb_subprocess([sys.executable, "-c", script], received.extend, stall_timeout_seconds=0.5)
        self.assertEqual(result.returncode, download.EXIT_STALLED)
        self.assertEqual(bytes(received), b"head")

    def test_missing_adb_binary_is_a_result_not_a_traceback(self) -> None:
        result = download.stream_adb_subprocess(["/nonexistent/adb"], lambda chunk: None)
        self.assertEqual(result.returncode, download.EXIT_ADB_NOT_STARTED)
        self.assertIn("не удалось запустить adb", result.stderr)

    def test_tail_command_offset_semantics_continue_exactly_at_the_next_byte(self) -> None:
        """Команда после ``adb exec-out`` выполняется здесь же: ``tail -c +N`` считает с единицы, и стык не сдвигается."""
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "file.bin"
            content = bytes(range(256)) * 4
            path.write_bytes(content)
            for offset in (0, 1, 255, 1000, len(content) - 1):
                command = download.build_tail_command("SERIAL", str(path), offset)
                self.assertEqual(command[:4], ["adb", "-s", "SERIAL", "exec-out"])
                completed = subprocess.run(command[4:], capture_output=True, check=True)
                self.assertEqual(completed.stdout, content[offset:], f"смещение {offset}")


if __name__ == "__main__":
    unittest.main()
