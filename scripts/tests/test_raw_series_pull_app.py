"""Забор сцен через приложение (``--transport app``): полный перенос, докачка, обрывы, молчание, ошибки, без adb.

Сервер — подставной, но по настоящему протоколу v1 на loopback (``raw_series_pull_fake_app``); сцена — настоящая
фикстура ``crates/raw-series/tests/fixtures/v2_scene``. Каждый тест проверяет результат: что лежит на ПК, что осталось
на «телефоне», какие ``Range`` просили и какой код выхода.
"""

from __future__ import annotations

import os
import signal
import sys
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
from raw_series_pull_app_control import ERROR_TEXT_BY_CODE, describe_error_reply  # noqa: E402
from raw_series_pull_app_harness import BIGGEST_FILE, SCENE_ID, AppPullTestCase, fast_timing, fixture_files  # noqa: E402
from raw_series_pull_app_http import Endpoint  # noqa: E402
from raw_series_pull_app_transport import (  # noqa: E402
    WAITING_FOR_RECORDING_MESSAGE,
    SharedInfoPoll,
    WaitingNotice,
    connection_lost_message,
)
from raw_series_pull_fake_app import FakeScene  # noqa: E402

STREAMS = 4


class FullPullTest(AppPullTestCase):
    def test_whole_scene_arrives_byte_for_byte_and_is_deleted_on_the_phone(self) -> None:
        originals = self.add_fixture_scene()
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.scenes, {})  # на «телефоне» удалена
        self.assertEqual(self.checker.checked, [SCENE_ID])
        self.assertFalse((self.destination / pull.INCOMING_DIRECTORY_NAME).exists())
        self.assertIn("да", self.row_of(SCENE_ID))

    def test_no_adb_process_is_ever_started_with_app_transport(self) -> None:
        self.add_fixture_scene()
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)  # run_adb в обвязке падает при любом вызове
        self.assertEqual(self.adb_processes(), [])

    def test_connections_are_reused_between_files_of_a_stream(self) -> None:
        self.add_fixture_scene()
        self.assertEqual(self.run_cli(self.pull_argv(streams=2)), pull.EXIT_OK)
        file_requests = [r for r in self.server.requests_of("GET") if "/files/" in r.path]
        self.assertEqual(len(file_requests), len(fixture_files()) + 1)  # + манифест (его читают дважды: список и план — нет, один раз)
        # опознание телефона, канал управления и два потока файлов; без повторного использования было бы по соединению на файл
        self.assertLessEqual(self.server.connections_accepted, 4)

    def test_list_shows_scenes_states_and_sizes_without_downloading(self) -> None:
        self.add_fixture_scene()
        self.server.scenes["20261220T000000Z"] = FakeScene("recording", {})
        code = self.run_cli(["list", "--transport", "app", "--host", self.host_argument])
        self.assertEqual(code, pull.EXIT_OK)
        self.assertIn("закрыта", self.row_of(SCENE_ID))
        self.assertIn("пишется", self.row_of("20261220T000000Z"))
        self.assertEqual(self.server.requests_of("DELETE"), [])
        self.assertFalse(self.destination.exists())

    def test_scene_being_recorded_is_skipped_not_an_error_and_never_deleted(self) -> None:
        self.add_fixture_scene()
        self.server.scenes["20261220T000000Z"] = FakeScene("recording", {})
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual([r.path for r in self.server.requests_of("DELETE")], [f"/v1/scenes/{SCENE_ID}"])
        self.assertIn("20261220T000000Z", self.server.scenes)
        self.assertFalse((self.destination / "20261220T000000Z").exists())
        self.assertIn("пишется", self.row_of("20261220T000000Z"))

    def test_checker_failure_keeps_the_phone_copy_and_tells_how_to_download_again(self) -> None:
        self.add_fixture_scene()
        self.checker.exit_code = 1
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_PROBLEMS)
        self.assertIn(SCENE_ID, self.server.scenes)
        self.assertEqual(self.server.requests_of("DELETE"), [])
        note = self.row_of(SCENE_ID)
        self.assertIn("Скачать заново", note)
        self.assertIn(str(self.destination / SCENE_ID), note)
        self.assertIn(f"--name {SCENE_ID}", note)


class DeleteRefusalTest(AppPullTestCase):
    def assert_transferred_but_not_deleted(self, code: int) -> None:
        self.assertEqual(code, pull.EXIT_PROBLEMS)
        self.assertEqual(self.downloaded(), fixture_files())  # на ПК целиком
        self.assertIn(SCENE_ID, self.server.scenes)  # на телефоне осталась
        row = self.row_of(SCENE_ID)
        self.assertIn("удалить на телефоне не удалось", row)

    def test_409_on_delete_is_reported_as_transferred_but_not_deleted(self) -> None:
        self.add_fixture_scene()
        self.server.delete_failure[SCENE_ID] = (409, "scene_recording")
        self.assert_transferred_but_not_deleted(self.run_cli(self.pull_argv()))
        self.assertIn("пишется прямо сейчас", self.row_of(SCENE_ID))

    def test_500_on_delete_is_reported_as_phone_storage_failure(self) -> None:
        self.add_fixture_scene()
        self.server.delete_failure[SCENE_ID] = (500, "storage_failure")
        self.assert_transferred_but_not_deleted(self.run_cli(self.pull_argv()))
        self.assertIn("сбой накопителя", self.row_of(SCENE_ID))

    def test_404_on_delete_is_reported_as_scene_already_absent(self) -> None:
        self.add_fixture_scene()
        self.server.delete_failure[SCENE_ID] = (404, "scene_absent")
        self.assert_transferred_but_not_deleted(self.run_cli(self.pull_argv()))
        self.assertIn("такой сцены на телефоне нет", self.row_of(SCENE_ID))

    def test_every_known_error_code_has_a_russian_text_and_unknown_ones_are_not_swallowed(self) -> None:
        for code, text in ERROR_TEXT_BY_CODE.items():
            error = describe_error_reply(409, f'{{"error":"{code}","message":""}}'.encode())
            self.assertEqual(str(error), text, code)
            self.assertEqual(error.code, code)
        unknown = describe_error_reply(418, '{"error":"teapot","message":"я чайник"}'.encode())
        self.assertIn("418", str(unknown))
        self.assertIn("teapot", str(unknown))
        self.assertIn("я чайник", str(unknown))
        not_json = describe_error_reply(502, b"<html>bad gateway</html>")
        self.assertIn("502", str(not_json))
        self.assertIn("bad gateway", str(not_json))


class DeleteLosesPhoneTest(AppPullTestCase):
    def test_phone_vanishing_at_delete_is_transferred_but_not_deleted_not_a_pc_disk_error(self) -> None:
        originals = self.add_fixture_scene()
        self.server.drop_on_delete = True  # на DELETE соединение обрывается и телефон пропадает
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_PROBLEMS)
        self.assertEqual(self.downloaded(), originals)
        row = self.row_of(SCENE_ID)
        self.assertIn("удалить на телефоне не удалось", row)
        self.assertNotIn("ошибка диска", row)
        self.assertIn(SCENE_ID, self.server.scenes)

    def test_idle_connection_closed_by_the_server_is_reopened_for_the_delete(self) -> None:
        originals = self.add_fixture_scene()
        self.server.close_after_json = True  # как закрытие простаивающего keep-alive: каждый JSON-ответ — последний на соединении
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual([r.path for r in self.server.requests_of("DELETE")], [f"/v1/scenes/{SCENE_ID}"])
        self.assertEqual(self.server.scenes, {})


class ResumeAfterDropTest(AppPullTestCase):
    DROP_AT = 10_000
    LOST_MESSAGE = connection_lost_message(fast_timing().reconnect_window_seconds)

    def test_drop_in_the_middle_of_a_file_is_continued_byte_for_byte_without_refetching_received(self) -> None:
        originals = self.add_fixture_scene()
        self.server.drop_plan[BIGGEST_FILE] = [self.DROP_AT]
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        # второй запрос — ровно с принятого места, принятое заново не качалось
        self.assertEqual(self.server.requested_ranges(BIGGEST_FILE), ["bytes=0-", f"bytes={self.DROP_AT}-"])
        self.assertEqual(self.server.scenes, {})
        self.assertNotIn(self.LOST_MESSAGE, self.output)  # вылечилось первой попыткой: человека не дёргаем

    def test_phone_that_returns_within_the_window_is_announced_once_and_the_transfer_goes_on(self) -> None:
        originals = self.add_fixture_scene()
        self.server.drop_plan[BIGGEST_FILE] = [self.DROP_AT]
        self.server.offline_after_drop = True
        self.server.online_after_refusals = 5  # пять попыток впустую, шестая удалась
        self.assertEqual(self.run_cli(self.pull_argv(streams=1)), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.online_after_refusals, 0)  # телефон и правда пропадал, а не ответил сразу
        self.assertEqual(self.output.count(self.LOST_MESSAGE), 1)

    def test_two_drops_in_a_row_continue_each_time_from_where_the_previous_one_stopped(self) -> None:
        originals = self.add_fixture_scene()
        self.server.drop_plan[BIGGEST_FILE] = [4_000, 7_000]
        self.assertEqual(self.run_cli(self.pull_argv(streams=1)), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.requested_ranges(BIGGEST_FILE), ["bytes=0-", "bytes=4000-", "bytes=11000-"])
        # между обрывами данные шли: второй обрыв — новый, со своим полным окном, а не продолжение первого
        self.assertNotIn(self.LOST_MESSAGE, self.output)

    def test_outage_longer_than_the_window_keeps_part_file_and_never_deletes(self) -> None:
        self.add_fixture_scene()
        self.server.drop_plan[BIGGEST_FILE] = [self.DROP_AT]
        self.server.offline_after_drop = True
        started = time.monotonic()
        self.assertEqual(self.run_cli(self.pull_argv(streams=1)), pull.EXIT_PROBLEMS)
        # Окно (0,4 с) ждёт только первый файл; остальные 40 падают сразу, а не по 0,4 с каждый (иначе ≥ 16 с)
        self.assertLess(time.monotonic() - started, 6.0)
        self.assertEqual(self.incoming_files()[BIGGEST_FILE + ".part"], self.DROP_AT)
        self.assertEqual(self.server.requests_of("DELETE"), [])
        self.assertIn(SCENE_ID, self.server.scenes)
        self.assertIn("скачанное сохранено, повторите", self.row_of(SCENE_ID))
        self.assertFalse((self.destination / SCENE_ID).exists())
        self.assertEqual(self.output.count(self.LOST_MESSAGE), 1)  # не по строке на каждый из сорока файлов

    def test_rerun_after_the_outage_continues_from_the_saved_part_file(self) -> None:
        originals = self.add_fixture_scene()
        self.server.drop_plan[BIGGEST_FILE] = [self.DROP_AT]
        self.server.offline_after_drop = True
        self.run_cli(self.pull_argv(streams=1))
        self.server.offline = False  # телефон вернулся
        self.server.offline_after_drop = False
        self.output.clear()
        self.assertEqual(self.run_cli(self.pull_argv(streams=1)), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.requested_ranges(BIGGEST_FILE)[-1], f"bytes={self.DROP_AT}-")
        self.assertEqual(self.server.scenes, {})

    def test_ctrl_c_during_a_frozen_file_exits_quickly_keeps_received_and_deletes_nothing(self) -> None:
        # ci-checks.sh запускает тесты фоном (``&``), а такой процесс наследует «SIGINT не замечать». Возвращаем
        # обработку, какая она у человека в терминале, иначе тест проверял бы способ запуска, а не забор.
        previous_handler = signal.signal(signal.SIGINT, signal.default_int_handler)
        self.addCleanup(signal.signal, signal.SIGINT, previous_handler)
        self.add_fixture_scene()
        self.server.hang_plan[BIGGEST_FILE] = [6_000]  # файл замирает на 6000 байтах: выйти можно только по Ctrl+C
        # Ctrl+C приходит в момент, когда файл замер: настоящий SIGINT, как с клавиатуры, без гонки с таймером
        self.server.hang_hook = lambda: os.kill(os.getpid(), signal.SIGINT)
        started = time.monotonic()
        code = self.run_cli(self.pull_argv(streams=1))
        self.assertEqual(code, pull.EXIT_INTERRUPTED)
        self.assertLess(time.monotonic() - started, 2.0)  # быстро, а не после окна и молчания
        self.assertEqual(self.server.requests_of("DELETE"), [])
        self.assertIn(SCENE_ID, self.server.scenes)
        self.assertLessEqual(self.incoming_files()[BIGGEST_FILE + ".part"], 6_000)


class ServerRefusalTest(AppPullTestCase):
    def test_file_the_phone_lost_after_listing_fails_the_record_at_once_with_the_server_text(self) -> None:
        self.add_fixture_scene()
        self.server.unavailable_files.add("config-white.json")
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_PROBLEMS)
        self.assertEqual(len(self.server.requested_ranges("config-white.json")), 1)  # отказ сервера не лечится повтором
        self.assertIn("такого файла в сцене на телефоне нет", self.row_of(SCENE_ID))
        self.assertEqual(self.server.requests_of("DELETE"), [])

    def test_too_many_connections_is_retried_and_the_file_still_arrives(self) -> None:
        originals = self.add_fixture_scene()
        self.server.busy_plan[BIGGEST_FILE] = 2
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.requested_ranges(BIGGEST_FILE), ["bytes=0-"] * 3)


class CorruptionTest(AppPullTestCase):
    def test_flipped_byte_in_a_sealed_small_file_is_caught_and_nothing_is_deleted(self) -> None:
        self.add_fixture_scene()
        small = "config-white.json"  # 45 байт, есть в ``files`` манифеста: печать (длина и CRC32C) сверяется после приёма
        damaged = bytearray(self.server.scenes[SCENE_ID].files[small])
        damaged[3] ^= 0x01
        self.server.scenes[SCENE_ID].files[small] = bytes(damaged)
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_PROBLEMS)
        self.assertEqual(self.server.requests_of("DELETE"), [])
        self.assertIn(SCENE_ID, self.server.scenes)
        self.assertIn("CRC32C не сошлась", self.row_of(SCENE_ID))
        self.assertNotIn(small + ".part", self.incoming_files())  # порча стёрта, чтобы не докачивать её
        self.assertFalse((self.destination / SCENE_ID).exists())


class WaitingForRecordingTest(AppPullTestCase):
    def test_recording_that_starts_mid_download_freezes_all_streams_and_they_announce_it_once(self) -> None:
        originals = self.add_fixture_scene()
        # Съёмка начинается сама, когда отдаются 3 тела сразу, и кончается, когда info трижды ответил «ждём»:
        # к этому моменту молчавшие потоки уже спросили. Общий опрос info отключён (кэш 0), чтобы спросил каждый поток.
        self.server.body_step_delay = 0.02
        self.server.freeze_when_bodies_in_flight = 3
        self.server.release_after_waiting_infos = 3
        code = self.run_cli(self.pull_argv(), self.services(info_cache_seconds=0.0))
        self.assertEqual(code, pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.scenes, {})
        self.assertGreaterEqual(self.server.frozen_bodies, 3)  # замерло несколько потоков, а не один
        self.assertGreaterEqual(self.server.waiting_infos_served, 3)
        self.assertEqual(self.output.count(WAITING_FOR_RECORDING_MESSAGE), 1)  # строка человеку — одна

    def test_manifest_read_during_a_recording_waits_for_it_too(self) -> None:
        originals = self.add_fixture_scene()
        self.server.start_recording()  # съёмка идёт уже при чтении манифеста: тело series.json замерло
        self.server.release_after_waiting_infos = 2  # первый «waiting» — опознание телефона, второй — вопрос молчащего чтения
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.output.count(WAITING_FOR_RECORDING_MESSAGE), 1)

    def test_silent_body_without_a_recording_is_a_drop_and_is_continued_from_the_received_place(self) -> None:
        originals = self.add_fixture_scene()
        self.server.hang_plan[BIGGEST_FILE] = [5_000]  # замолчал, а info говорит «ready»: это обрыв, а не съёмка
        self.assertEqual(self.run_cli(self.pull_argv()), pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.requested_ranges(BIGGEST_FILE), ["bytes=0-", "bytes=5000-"])
        self.assertNotIn(WAITING_FOR_RECORDING_MESSAGE, self.output)

    def test_silent_body_and_a_phone_that_stops_answering_info_is_an_outage_with_an_honest_error(self) -> None:
        self.add_fixture_scene()
        self.server.hang_plan[BIGGEST_FILE] = [5_000]
        self.server.offline_after_hang = True  # телефон пропадает в момент, когда файл замер
        self.assertEqual(self.run_cli(self.pull_argv(streams=1)), pull.EXIT_PROBLEMS)
        self.assertEqual(self.incoming_files()[BIGGEST_FILE + ".part"], 5_000)
        self.assertEqual(self.server.requests_of("DELETE"), [])
        self.assertIn("скачанное сохранено, повторите", self.row_of(SCENE_ID))


class WaitingNoticeTest(unittest.TestCase):
    def test_one_line_per_period_however_many_streams_wait_and_a_new_period_gives_a_new_line(self) -> None:
        lines: list[str] = []
        notice = WaitingNotice(lines.append, "жду")
        notice.waiting(0)
        notice.waiting(1)
        notice.resumed(0)
        notice.waiting(0)  # второй поток ещё ждёт: период тот же
        self.assertEqual(lines, ["жду"])
        notice.resumed(0)
        notice.resumed(1)
        notice.waiting(1)
        self.assertEqual(lines, ["жду", "жду"])


class SharedInfoPollTest(AppPullTestCase):
    def test_simultaneous_askers_share_one_info_request_and_a_later_ask_makes_a_new_one(self) -> None:
        poll = SharedInfoPoll(Endpoint("127.0.0.1", self.server.port), fast_timing(info_cache_seconds=0.3), time.monotonic)
        self.server.start_recording()
        answers: list[bool] = []
        barrier = threading.Barrier(6)

        def ask() -> None:
            barrier.wait()
            info = poll.ask()
            answers.append(info is not None and info.waiting_for_recording)

        threads = [threading.Thread(target=ask) for _ in range(6)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(answers, [True] * 6)  # все шестеро получили ответ
        self.assertEqual(len([r for r in self.server.requests_of("GET") if r.path == "/v1/info"]), 1)  # а сервер — один запрос
        time.sleep(0.4)  # кэш устарел
        self.server.finish_recording()
        info = poll.ask()
        self.assertIsNotNone(info)
        self.assertFalse(info.waiting_for_recording)  # type: ignore[union-attr]
        self.assertEqual(len([r for r in self.server.requests_of("GET") if r.path == "/v1/info"]), 2)


if __name__ == "__main__":
    unittest.main()
