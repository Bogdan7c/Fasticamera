"""Большой файл по частям: сборка из разных потоков, докачка по карте, переход к способам «подряд», отказы.

Сквозные тесты идут через ``main`` и подставной сервер по настоящему HTTP (``raw_series_pull_app_harness``) и проверяют,
что лежит на ПК и какие отрезки просили у «телефона».
"""

from __future__ import annotations

import os
import signal
import sys
import tempfile
import time
import unittest
from contextlib import contextmanager
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
from device_thermal_log import AdbResult  # noqa: E402
from raw_series_pull_app_harness import BIGGEST_FILE, SCENE_ID, AppPullTestCase  # noqa: E402
from raw_series_pull_common import PullError  # noqa: E402
from raw_series_pull_download import FetchKind, ResumableFileDownloader, TransferProgress  # noqa: E402
from raw_series_pull_parallel import FileJob, fetch_files_in_parallel  # noqa: E402
from raw_series_pull_pieces import (  # noqa: E402
    PIECES_DATA_SUFFIX,
    PiecedFile,
    collapse_to_prefix,
    received_in_pieces,
)

NAME = "main-0000.frames.bin"
CONTENT = bytes(range(250)) * 4  # 1000 байт без повторов внутри части: перепутанные местами части видны сразу
PIECE = 300  # части 300, 300, 300 и короткая 100


def receive(pieced: PiecedFile, index: int, byte_count: int | None = None) -> None:
    """Принять часть целиком или её начало длиной ``byte_count`` из ``CONTENT``."""
    piece = next(piece for piece in pieced.pending() if piece.index == index)
    length = piece.length if byte_count is None else byte_count
    with pieced.writer(piece) as write_chunk:
        write_chunk(CONTENT[piece.offset : piece.offset + length])


class PiecedFileTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)

    def open(self, piece_bytes: int = PIECE, size: int = len(CONTENT)) -> PiecedFile:
        return PiecedFile.open(self.directory, NAME, size, piece_bytes)

    def test_pieces_written_in_any_order_make_the_exact_file(self) -> None:
        pieced = self.open()
        for index in (3, 0, 2, 1):
            receive(pieced, index)
        self.assertEqual(pieced.pending(), [])
        self.assertEqual(pieced.received_bytes, len(CONTENT))
        self.assertEqual(pieced.data_path.read_bytes(), CONTENT)

    def test_reopening_asks_only_for_what_was_not_received_including_the_rest_of_a_half_done_piece(self) -> None:
        pieced = self.open()
        receive(pieced, 2)
        receive(pieced, 0, byte_count=120)
        reopened = self.open(piece_bytes=77)  # размер части в настройках сменился — верим карте на диске
        self.assertEqual(reopened.received_bytes, 420)
        self.assertEqual([(p.offset, p.length) for p in reopened.pending()], [(120, 180), (300, 300), (900, 100)])
        for piece in reopened.pending():
            receive(reopened, piece.index)
        self.assertEqual(reopened.data_path.read_bytes(), CONTENT)

    def test_plain_partial_download_becomes_the_received_beginning(self) -> None:
        (self.directory / (NAME + pull.PARTIAL_SUFFIX)).write_bytes(CONTENT[:650])
        pieced = self.open()
        self.assertEqual([(p.offset, p.length) for p in pieced.pending()], [(650, 250), (900, 100)])
        for piece in pieced.pending():
            receive(pieced, piece.index)
        self.assertEqual(pieced.data_path.read_bytes(), CONTENT)
        self.assertFalse((self.directory / (NAME + pull.PARTIAL_SUFFIX)).exists())

    def test_damaged_foreign_or_lying_map_means_a_fresh_start_not_trust(self) -> None:
        map_path = self.directory / (NAME + ".pieces-map.part")
        damages = {
            "оборвана": '{"version": 1, "size": 10',
            "от файла другой длины": '{"version": 1, "size": 999, "piece_bytes": 300, "received": [300, 300, 300, 99]}',
            "часть длиннее себя": '{"version": 1, "size": 1000, "piece_bytes": 300, "received": [300, 300, 300, 300]}',
            "не хватает частей": '{"version": 1, "size": 1000, "piece_bytes": 300, "received": [300]}',
            "чужая версия": '{"version": 2, "size": 1000, "piece_bytes": 300, "received": [300, 300, 300, 100]}',
        }
        for label, text in damages.items():
            with self.subTest(label):
                receive(self.open(), 1)
                map_path.write_text(text, encoding="utf-8")
                self.assertEqual(received_in_pieces(self.directory, NAME, len(CONTENT)), 0)
                self.assertEqual(sum(piece.length for piece in self.open().pending()), len(CONTENT))

    def test_map_without_the_data_file_is_not_trusted(self) -> None:
        pieced = self.open()
        receive(pieced, 0)
        pieced.data_path.unlink()
        self.assertEqual(received_in_pieces(self.directory, NAME, len(CONTENT)), 0)
        self.assertEqual(self.open().received_bytes, 0)

    def test_extra_bytes_are_refused_and_do_not_spill_into_the_next_piece(self) -> None:
        pieced = self.open()
        receive(pieced, 1)
        with self.assertRaises(PullError), pieced.writer(pieced.pending()[0]) as write_chunk:
            write_chunk(b"\xff" * (PIECE + 1))
        self.assertEqual(pieced.data_path.read_bytes()[300:600], CONTENT[300:600])
        self.assertEqual(pieced.received_bytes, PIECE)

    def test_collapse_keeps_the_beginning_up_to_the_first_hole_as_a_plain_partial(self) -> None:
        pieced = self.open()
        receive(pieced, 0)
        receive(pieced, 1, byte_count=50)
        receive(pieced, 3)  # за дырой: способу «подряд» это не пригодится
        collapse_to_prefix(self.directory, NAME, len(CONTENT))
        self.assertEqual([entry.name for entry in self.directory.iterdir()], [NAME + pull.PARTIAL_SUFFIX])
        self.assertEqual((self.directory / (NAME + pull.PARTIAL_SUFFIX)).read_bytes(), CONTENT[:350])

    def test_space_accounting_counts_received_bytes_not_the_sparse_length(self) -> None:
        pieced = self.open()
        receive(pieced, 2)
        self.assertEqual(pieced.data_path.stat().st_size, len(CONTENT))  # длина полная, принято 300
        self.assertEqual(pull.already_downloaded_bytes(self.directory, {NAME: len(CONTENT), "other.bin": 5}), PIECE)


class StubRangedTransport:
    """Способ доставки с отрезками без сети: отдаёт байты из памяти, а «пропавший телефон» отказывает каждому запросу."""

    label = "подставной"

    def __init__(self, content: bytes, piece_bytes: int, phone_is_lost: bool = False) -> None:
        self.piece_bytes = piece_bytes
        self.requests: list[tuple[int, int | None]] = []  # (смещение, длина); ``None`` — до конца файла
        self._content = content
        self._phone_is_lost = phone_is_lost

    def _serve(self, offset: int, length: int | None, sink) -> AdbResult:
        self.requests.append((offset, length))
        if self._phone_is_lost:
            return AdbResult(124, "", "телефон пропал")
        sink(self._content[offset:] if length is None else self._content[offset : offset + length])
        return AdbResult(0, "", "")

    @contextmanager
    def lease_range_streamer(self):
        yield lambda _path, offset, length, sink: self._serve(offset, length, sink)

    @contextmanager
    def lease_streamer(self):
        yield lambda _path, offset, sink: self._serve(offset, None, sink)

    def cancel(self) -> None:
        pass


class SchedulingTest(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.job = FileJob(f"/phone/{NAME}", NAME, len(CONTENT), None)

    def downloader(self, transport: StubRangedTransport) -> ResumableFileDownloader:
        progress = TransferProgress("сцена", len(CONTENT), lambda _line: None, lambda: 0.0)
        return ResumableFileDownloader(transport, self.directory, progress)

    def test_after_a_lost_phone_the_remaining_pieces_are_not_tried_one_by_one(self) -> None:
        transport = StubRangedTransport(CONTENT, piece_bytes=10, phone_is_lost=True)  # сто частей
        with self.assertRaisesRegex(PullError, "телефон пропал"):
            fetch_files_in_parallel(self.downloader(transport), [self.job], 1, transport)
        self.assertEqual(transport.requests, [(0, 10)])

    def test_file_not_larger_than_a_piece_is_fetched_whole(self) -> None:
        transport = StubRangedTransport(CONTENT, piece_bytes=len(CONTENT))
        fetch_files_in_parallel(self.downloader(transport), [self.job], 4, transport)
        self.assertEqual(transport.requests, [(0, None)])
        self.assertEqual((self.directory / NAME).read_bytes(), CONTENT)

    def test_everything_received_but_not_checked_before_the_stop_is_finished_without_the_phone(self) -> None:
        pieced = PiecedFile.open(self.directory, NAME, len(CONTENT), PIECE)
        for piece in pieced.pending():
            receive(pieced, piece.index)
        transport = StubRangedTransport(CONTENT, PIECE, phone_is_lost=True)
        [result] = fetch_files_in_parallel(self.downloader(transport), [self.job], 4, transport)
        self.assertEqual((result.kind, result.resumed_from_bytes), (FetchKind.RESUMED, len(CONTENT)))
        self.assertEqual([entry.name for entry in self.directory.iterdir()], [NAME])

    def test_download_started_in_pieces_is_finished_by_a_way_that_reads_only_in_order(self) -> None:
        pieced = PiecedFile.open(self.directory, NAME, len(CONTENT), PIECE)
        receive(pieced, 0)
        receive(pieced, 3)  # последняя часть принята, середина — дыра: длина файла полная, а файл негодный
        in_order = StubRangedTransport(CONTENT, PIECE)
        self.downloader(in_order).fetch(self.job.remote_path, NAME, len(CONTENT), None)
        self.assertEqual(in_order.requests, [(PIECE, None)])  # докачал с первой дыры
        self.assertEqual([entry.name for entry in self.directory.iterdir()], [NAME])
        self.assertEqual((self.directory / NAME).read_bytes(), CONTENT)


class PiecesOverTheNetworkTest(AppPullTestCase):
    """``gyro.jsonl`` фикстуры режется на мелкие части; остальные файлы меньше части и идут целиком."""

    def setUp(self) -> None:
        super().setUp()
        self.originals = self.add_fixture_scene()
        self.big = self.originals[BIGGEST_FILE]
        self.piece_bytes = len(self.big) // 5  # пять частей и короткий остаток

    def run_pull(self, *extra: str, streams: int = 4) -> int:
        return self.run_cli(self.pull_argv(*extra, streams=streams), self.services(piece_bytes=self.piece_bytes))

    def press_ctrl_c_once_on_disk(self, data_path: Path, byte_count: int) -> None:
        """Ctrl+C посреди первой части, когда её первые ``byte_count`` байт уже лежат в файле данных.

        Сервер зовёт это, едва отправив байты, а поток приёма читает их из сети чуть позже. Нажми Ctrl+C сразу, и
        под нагрузкой прерывание обгоняет приём: тест проверял бы скорость машины, а не сохранение принятого. Пока
        байты не приняты, на их месте в файле дыра из нулей; ``gyro.jsonl`` — текст, нулей в нём нет.
        """
        expected = self.big[:byte_count]
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            if data_path.is_file():
                with data_path.open("rb") as data_file:
                    if data_file.read(byte_count) == expected:
                        break
            time.sleep(0.005)
        os.kill(os.getpid(), signal.SIGINT)  # не дождались — всё равно жмём: проверка ниже покажет, сколько принято

    def asked_bytes(self) -> int:
        """Сколько байтов большого файла просили у «телефона» (по заголовкам ``Range``)."""
        total = 0
        for header in self.server.requested_ranges(BIGGEST_FILE):
            first, _, last = header.removeprefix("bytes=").partition("-")
            total += (int(last) + 1 if last else len(self.big)) - int(first)
        return total

    def test_scene_arrives_byte_for_byte_with_several_streams_inside_one_file(self) -> None:
        self.server.body_step_delay = 0.01  # тела длятся достаточно, чтобы потоки встретились в одном файле
        self.assertEqual(self.run_pull(), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), self.originals)  # и ни одного лишнего файла вроде карты
        self.assertEqual(self.server.scenes, {})
        self.assertEqual(self.asked_bytes(), len(self.big))  # каждый байт просили ровно один раз
        self.assertGreater(self.server.peak_bodies_of_one_file, 1)

    def test_drop_inside_a_piece_asks_only_for_the_rest_of_that_piece(self) -> None:
        self.server.drop_plan[BIGGEST_FILE] = [1000]
        self.assertEqual(self.run_pull(streams=1), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), self.originals)
        self.assertIn(f"bytes=1000-{self.piece_bytes - 1}", self.server.requested_ranges(BIGGEST_FILE))

    def test_phone_lost_mid_file_then_rerun_asks_only_for_missing_bytes(self) -> None:
        self.server.drop_plan[BIGGEST_FILE] = [self.piece_bytes, 1000]  # первая часть целиком, вторая — до 1000 байт
        self.server.offline_after_drop = True
        self.assertEqual(self.run_pull("--name", SCENE_ID, streams=1), pull.EXIT_PROBLEMS)
        self.assertIn(SCENE_ID, self.server.scenes)  # недокачанное на «телефоне» не тронуто
        received = received_in_pieces(
            self.destination / pull.INCOMING_DIRECTORY_NAME / SCENE_ID, BIGGEST_FILE, len(self.big)
        )
        self.assertEqual(received, self.piece_bytes + 1000)
        self.server.offline = False
        self.server.requests.clear()
        self.assertEqual(self.run_pull(streams=3), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), self.originals)
        self.assertEqual(self.asked_bytes(), len(self.big) - received)

    def test_corrupted_byte_in_a_pieced_sealed_file_is_caught_and_the_rerun_downloads_it_again(self) -> None:
        damaged = bytearray(self.big)
        damaged[self.piece_bytes + 7] ^= 1
        self.server.scenes[SCENE_ID].files[BIGGEST_FILE] = bytes(damaged)
        self.assertEqual(self.run_pull(), pull.EXIT_PROBLEMS)
        self.assertIn("CRC32C", self.row_of(SCENE_ID))
        self.assertIn(SCENE_ID, self.server.scenes)
        self.server.scenes[SCENE_ID].files[BIGGEST_FILE] = self.big
        self.assertEqual(self.run_pull(), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), self.originals)

    def test_server_that_ignores_the_end_of_the_range_is_refused_not_trusted(self) -> None:
        self.server.ignores_range_end = True
        self.assertEqual(self.run_pull(), pull.EXIT_PROBLEMS)
        self.assertIn("приложение отдаёт", self.row_of(SCENE_ID))  # отказ по заголовку, до приёма лишних байтов
        self.assertIn(SCENE_ID, self.server.scenes)
        incoming = self.destination / pull.INCOMING_DIRECTORY_NAME / SCENE_ID
        self.assertEqual(received_in_pieces(incoming, BIGGEST_FILE, len(self.big)), 0)

    def test_recording_freezes_the_pieces_and_they_continue_by_themselves(self) -> None:
        self.server.freeze_when_bodies_in_flight = 2
        self.server.release_after_waiting_infos = 1
        self.assertEqual(self.run_pull(), pull.EXIT_OK)
        self.assertGreater(self.server.frozen_bodies, 0)
        self.assertEqual(self.downloaded(), self.originals)
        self.assertEqual(self.asked_bytes(), len(self.big))  # ожидание съёмки — не обрыв, ничего не перезапрошено

    def test_ctrl_c_keeps_received_pieces_and_the_rerun_continues(self) -> None:
        # ci-checks.sh запускает тесты фоном, такой процесс наследует «SIGINT не замечать»: ставим обработку как в терминале
        previous_handler = signal.signal(signal.SIGINT, signal.default_int_handler)
        self.addCleanup(signal.signal, signal.SIGINT, previous_handler)
        self.server.hang_plan[BIGGEST_FILE] = [1000]
        incoming = self.destination / pull.INCOMING_DIRECTORY_NAME / SCENE_ID
        self.server.hang_hook = lambda: self.press_ctrl_c_once_on_disk(incoming / (BIGGEST_FILE + PIECES_DATA_SUFFIX), 1000)
        self.assertEqual(self.run_pull(streams=1), pull.EXIT_INTERRUPTED)
        self.assertEqual(received_in_pieces(incoming, BIGGEST_FILE, len(self.big)), 1000)
        self.server.requests.clear()
        self.assertEqual(self.run_pull(), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), self.originals)
        self.assertEqual(self.asked_bytes(), len(self.big) - 1000)


if __name__ == "__main__":
    unittest.main()
