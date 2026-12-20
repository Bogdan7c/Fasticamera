"""Поиск телефона с раздачей и выбор способа (``auto``/``app``/``adb``): адрес, запомненный адрес, перебор подсети.

Сеть настоящая, но локальная: подсеть ``127.0.0.0/29`` (интерфейс не loopback по имени, чтобы пройти фильтр), на
``127.0.0.1`` слушает подставной сервер приложения, остальные адреса отвечают отказом. Файрвол и Wi-Fi не нужны.
"""

from __future__ import annotations

import itertools
import json
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import raw_series_pull as pull  # noqa: E402  (пути к scripts/ и scripts/tests добавлены строками выше)
from device_thermal_log import AdbResult  # noqa: E402
from raw_series_pull_app_discovery import (  # noqa: E402
    FoundPhone,
    NotFound,
    PhoneConflictError,
    PhoneFinder,
    candidate_hosts,
    parse_host_argument,
    parse_local_subnets,
)
from raw_series_pull_app_harness import AppPullTestCase, interfaces_json  # noqa: E402
from raw_series_pull_app_http import Endpoint  # noqa: E402
from raw_series_pull_fake_app import FakeAppServer  # noqa: E402
from raw_series_pull_fakes import SERIAL, FakePhone  # noqa: E402

# Подсеть из 6 адресов; свой адрес ПК — .5, сервер приложения — на .1.
LOOPBACK_SUBNET = interfaces_json(("wlan-test", "127.0.0.5", 29))

# Вывод ``ip -j -4 addr`` настоящего ПК: проводной интерфейс, туннель, контейнеры, мосты, крупные и публичные сети.
REALISTIC_IP_OUTPUT = interfaces_json(
    ("lo", "127.0.0.1", 8),
    ("eno1", "192.168.50.2", 24),
    ("tailscale0", "100.64.12.34", 32),
    ("docker0", "172.17.0.1", 16),
    ("veth1a2b3c", "172.18.0.1", 16),
    ("br-0123456789ab", "172.19.0.1", 16),
    ("wlan0", "10.0.0.7", 22),
    ("eth9", "192.168.0.10", 16),  # крупнее /22
    ("eth8", "93.184.216.34", 24),  # публичный адрес
    ("eth7", "169.254.3.4", 24),  # link-local
)


class SubnetSelectionTest(unittest.TestCase):
    def test_only_home_like_private_subnets_not_larger_than_a_slash_22_are_scanned(self) -> None:
        subnets = parse_local_subnets(REALISTIC_IP_OUTPUT, shortest_prefix=22)
        self.assertEqual([(s.interface, str(s.network)) for s in subnets], [("eno1", "192.168.50.0/24"), ("wlan0", "10.0.0.0/22")])

    def test_candidates_exclude_the_pc_itself_and_network_and_broadcast_addresses(self) -> None:
        hosts = candidate_hosts(parse_local_subnets(interfaces_json(("eno1", "192.168.50.2", 24)), 22))
        self.assertEqual(len(hosts), 253)  # 254 хоста минус сам ПК
        self.assertNotIn("192.168.50.2", hosts)
        self.assertNotIn("192.168.50.0", hosts)
        self.assertNotIn("192.168.50.255", hosts)

    def test_host_argument_accepts_address_with_and_without_port_and_rejects_garbage(self) -> None:
        self.assertEqual(parse_host_argument("192.168.1.9", 47110), Endpoint("192.168.1.9", 47110))
        self.assertEqual(parse_host_argument("phone.local:5000", 47110), Endpoint("phone.local", 5000))
        for bad in ("", ":47110", "192.168.1.9:port", "192.168.1.9:0", "192.168.1.9:70000"):
            with self.assertRaises(ValueError, msg=bad):
                parse_host_argument(bad, 47110)


class FinderTest(AppPullTestCase):
    def finder(self, package: str = "dev.fasticamera", **settings) -> PhoneFinder:
        return PhoneFinder(package, self.services(run_ip=lambda: LOOPBACK_SUBNET, **settings), self.output.append)

    def remembered(self) -> dict:
        return json.loads(self.remembered_file.read_text(encoding="utf-8"))

    def test_scan_finds_the_phone_by_info_and_remembers_the_address(self) -> None:
        found = self.finder().find(None)
        self.assertEqual(found, FoundPhone(Endpoint("127.0.0.1", self.server.port), found.info))  # type: ignore[union-attr]
        self.assertEqual(self.remembered(), {"host": "127.0.0.1", "port": self.server.port})

    def test_remembered_address_is_used_without_scanning(self) -> None:
        self.remembered_file.write_text(json.dumps({"host": "127.0.0.1", "port": self.server.port}), encoding="utf-8")

        def must_not_scan() -> str:
            raise AssertionError("перебор подсети не нужен: запомненный адрес жив")

        finder = PhoneFinder("dev.fasticamera", self.services(run_ip=must_not_scan), self.output.append)
        self.assertIsInstance(finder.find(None), FoundPhone)

    def test_stale_remembered_address_falls_back_to_the_scan_and_is_replaced(self) -> None:
        dead_port = self.server.port + 1 if self.server.port < 65535 else self.server.port - 1
        self.remembered_file.write_text(json.dumps({"host": "127.0.0.9", "port": dead_port}), encoding="utf-8")
        found = self.finder().find(None)
        self.assertIsInstance(found, FoundPhone)
        self.assertEqual(self.remembered(), {"host": "127.0.0.1", "port": self.server.port})
        self.assertTrue(any("запомненный адрес" in line and "127.0.0.9" in line for line in self.output), self.output)

    def test_explicit_host_wins_over_everything_and_is_remembered(self) -> None:
        found = self.finder().find(Endpoint("127.0.0.1", self.server.port))
        self.assertIsInstance(found, FoundPhone)
        self.assertEqual(self.remembered()["port"], self.server.port)

    def test_nobody_on_the_network_is_not_found_with_a_reason_naming_the_subnet(self) -> None:
        self.server.stop()
        outcome = self.finder().find(None)
        self.assertIsInstance(outcome, NotFound)
        self.assertIn("127.0.0.0/29", outcome.reason)  # type: ignore[union-attr]
        self.assertFalse(self.remembered_file.exists())

    def test_explicit_host_that_does_not_answer_is_not_found_not_an_exception(self) -> None:
        outcome = self.finder().find(Endpoint("127.0.0.1", 1))
        self.assertIsInstance(outcome, NotFound)
        self.assertIn("127.0.0.1:1", outcome.reason)  # type: ignore[union-attr]

    def test_foreign_package_is_a_clear_error_not_a_silent_choice(self) -> None:
        self.server.package = "dev.fasticamera.debug"
        with self.assertRaises(PhoneConflictError) as caught:
            self.finder("dev.fasticamera").find(None)
        text = str(caught.exception)
        self.assertIn("dev.fasticamera.debug", text)
        self.assertIn("--package", text)

    def test_other_protocol_version_is_a_clear_error(self) -> None:
        self.server.protocol = 2
        with self.assertRaises(PhoneConflictError) as caught:
            self.finder().find(None)
        self.assertIn("протокол", str(caught.exception))

    def test_another_service_on_the_port_is_ignored_not_mistaken_for_the_phone(self) -> None:
        self.server.service = "something-else"
        self.assertIsInstance(self.finder().find(None), NotFound)

    def test_two_phones_in_the_network_are_an_error_naming_both(self) -> None:
        second = FakeAppServer(bind_host="127.0.0.2", bind_port=self.server.port, device="Second Phone")
        self.addCleanup(second.stop)
        with self.assertRaises(PhoneConflictError) as caught:
            self.finder().find(None)
        text = str(caught.exception)
        self.assertIn("127.0.0.1", text)
        self.assertIn("127.0.0.2", text)
        self.assertIn("--host", text)

    def test_search_cut_short_by_the_budget_says_how_many_addresses_were_checked(self) -> None:
        self.server.stop()
        ticks = itertools.count()
        services = self.services(run_ip=lambda: LOOPBACK_SUBNET, batch_size=2)
        services.clock = lambda: next(ticks) * 0.4  # каждое обращение к часам «тратит» 0,4 с бюджета
        outcome = PhoneFinder("dev.fasticamera", services, self.output.append).find(None)
        self.assertIsInstance(outcome, NotFound)
        self.assertIn("проверено только 4 адресов из 5", outcome.reason)  # type: ignore[union-attr]
        self.assertIn("--host", outcome.reason)  # type: ignore[union-attr]

    def test_exhausted_search_budget_stops_the_scan_and_reports_nothing_found(self) -> None:
        finder = self.finder(total_seconds=0.0)  # бюджет кончился до первой пачки: ни одного подключения
        outcome = finder.find(None)
        self.assertIsInstance(outcome, NotFound)
        self.assertFalse(self.remembered_file.exists())  # телефон был рядом, но бюджет не позволил его увидеть


class TransportChoiceTest(AppPullTestCase):
    def test_auto_uses_the_app_when_it_shares_and_never_touches_adb(self) -> None:
        originals = self.add_fixture_scene()
        argv = self.pull_argv(transport="auto", with_host=False)
        code = self.run_cli(argv, self.services(run_ip=lambda: LOOPBACK_SUBNET))
        self.assertEqual(code, pull.EXIT_OK)
        self.assertEqual(self.downloaded(), originals)
        self.assertEqual(self.server.scenes, {})
        self.assertEqual(self.adb_processes(), [])
        self.assertTrue(any("через приложение" in line for line in self.output), self.output)

    def test_auto_without_the_app_goes_the_old_way_with_one_line_saying_why(self) -> None:
        self.server.stop()
        phone = FakePhone()
        phone.add_scene("scene-old", {"kind": "stopped"})
        originals = phone.original_files("scene-old")
        usage = mock.Mock(free=10 * 1024**3)
        with mock.patch.object(pull.shutil, "disk_usage", return_value=usage):
            code = pull.main(
                self.pull_argv(transport="auto", with_host=False, streams=1),
                run_adb=phone,
                stream_adb=phone.stream,
                checker=self.checker,
                environment={"ANDROID_SERIAL": SERIAL},
                report=self.output.append,
                app_services=self.services(run_ip=lambda: LOOPBACK_SUBNET),
            )
        self.assertEqual(code, pull.EXIT_OK)
        self.assertEqual({e.name: e.read_bytes() for e in (self.destination / "scene-old").iterdir()}, originals)
        why = [line for line in self.output if "приложение не раздаёт сцены" in line]
        self.assertEqual(len(why), 1, self.output)
        self.assertIn("прежним путём", why[0])
        self.assertNotIn("scene-old", phone.records)  # перенос и удаление шли через adb-телефон
        self.assertTrue(phone.stream_calls)

    def test_app_transport_with_no_phone_anywhere_is_exit_2_with_a_clear_text(self) -> None:
        self.server.stop()
        error_output = mock.Mock()
        with mock.patch.object(sys, "stderr", error_output):
            code = self.run_cli(self.pull_argv(with_host=False), self.services(run_ip=lambda: LOOPBACK_SUBNET))
        printed = "".join(call.args[0] for call in error_output.write.call_args_list)
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)
        self.assertIn("приложение с раздачей сцен не найдено", printed)
        self.assertIn("127.0.0.0/29", printed)
        self.assertIn("Share Scenes", printed)
        self.assertNotIn("Traceback", printed)

    def test_auto_with_no_app_and_no_adb_phone_is_exit_2_naming_both_failures(self) -> None:
        self.server.stop()
        error_output = mock.Mock()
        no_device = lambda command: AdbResult(0, "List of devices attached\n", "")  # noqa: E731
        with mock.patch.object(sys, "stderr", error_output):
            code = pull.main(
                self.pull_argv(transport="auto", with_host=False),
                run_adb=no_device,
                checker=self.checker,
                environment={},
                report=self.output.append,
                app_services=self.services(run_ip=lambda: LOOPBACK_SUBNET),
            )
        printed = "".join(call.args[0] for call in error_output.write.call_args_list)
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)
        self.assertIn("приложение", printed)
        self.assertIn("adb", printed)

    def test_foreign_package_is_exit_2_in_auto_too_without_falling_back_to_adb(self) -> None:
        self.server.package = "dev.fasticamera.debug"
        code = self.run_cli(self.pull_argv(transport="auto", with_host=False), self.services(run_ip=lambda: LOOPBACK_SUBNET))
        self.assertEqual(code, pull.EXIT_NO_DEVICE_OR_TOOL)  # run_adb в обвязке упал бы, если бы откат состоялся

    def test_host_with_a_direct_or_adb_transport_is_a_usage_error(self) -> None:
        for transport in ("direct", "adb"):
            code = self.run_cli(["list", "--transport", transport, "--host", self.host_argument])
            self.assertEqual(code, pull.EXIT_USAGE, transport)

    def test_malformed_host_is_a_usage_error(self) -> None:
        self.assertEqual(self.run_cli(["list", "--transport", "app", "--host", "1.2.3.4:abc"]), pull.EXIT_USAGE)


if __name__ == "__main__":
    unittest.main()
