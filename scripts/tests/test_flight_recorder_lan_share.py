"""Тесты sim-05: событие ``lan_share`` (раздача сцен по Wi-Fi) в ``summary`` и ``anomalies``.

Результат, а не вызов: каждый тест проверяет то, что инструмент насчитал и сказал человеку (секунды по фазам, последние и максимальные
счётчики, справку в ``anomalies``), и падает при поломке подсчёта.

Строки событий взяты НАСТОЯЩИЕ: это точные строки, которые закрепляет Rust-тест ``every_event_has_exact_line`` в
``crates/frame-journal/src/record/tests.rs`` (метка ``t`` там условная, 42, сквозной номер ``n`` — 7). Тест ``rust_pinned_lines_are_the_ones_the_tool_reads``
достаёт их прямо из исходника Rust-теста, поэтому изменение формата события в Rust ломает этот набор, пока инструмент не догнали.
Журнал вокруг них строит ``JournalBuilder`` (видео) или ``SceneJournalBuilder`` (сцена).
"""

from __future__ import annotations

import json
import re
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from test_flight_recorder_scene import STARTED_NS, SceneJournalBuilder, SceneTestCase  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
RUST_EVENT_LINES = REPO_ROOT / "crates" / "frame-journal" / "src" / "record" / "tests.rs"
MS = 1_000_000
NS = 1_000_000_000
U64_MAX = 18_446_744_073_709_551_615
KIND = "lan_share"


def rust_pinned_lines() -> dict[str, str]:
    """Строки ``lan_share``, закреплённые Rust-тестом, по фазам (``off`` / ``serving`` / ``waiting_for_recording``)."""
    source = RUST_EVENT_LINES.read_text(encoding="utf-8")
    # Строки таблицы ``every_event_has_exact_line`` стоят каждая на своей строке исходника; лишние строки тестов разбора (с ``let``) не нужны.
    lines = re.findall(r'^\s*r#"(\{"t":42,"n":7,"k":"event","event":"lan_share".*?\})"#,$', source, flags=re.MULTILINE)
    return {json.loads(line)["phase"]: line for line in lines}


def real_event(phase: str, *, t: int) -> dict:
    """Настоящая строка Rust-журнала для фазы ``phase``, только с моим моментом записи ``t``."""
    record = json.loads(rust_pinned_lines()[phase])
    record["t"] = t
    return record


def video_with_events(events: list[dict]) -> base.JournalBuilder:
    builder = base.JournalBuilder()
    builder.records.extend(events)
    return builder


def journal_end_ns(builder: base.JournalBuilder) -> int:
    """Конец журнала, как его пишет ``JournalBuilder.lines``: последняя запись плюс 1 нс (``footer.ended_ns``)."""
    return max(record["t"] for record in builder.records) + 1


class RustPinnedLinesTests(unittest.TestCase):
    def test_rust_pinned_lines_are_the_ones_the_tool_reads(self) -> None:
        pinned = rust_pinned_lines()
        self.assertEqual(sorted(pinned), ["off", "serving", "waiting_for_recording"], "Rust-тест закрепляет по строке на каждую фазу")
        serving = json.loads(pinned["serving"])
        self.assertEqual((serving["connections"], serving["bytes_sent"]), (2, 1_048_576))
        self.assertEqual(json.loads(pinned["waiting_for_recording"])["bytes_sent"], U64_MAX, "u64 без потери точности")


class LanShareSummaryTests(base.JournalTestCase):
    def summary(self, builder: base.JournalBuilder) -> dict:
        code, out, _ = base.run_tool(["summary", str(self.write(builder)), "--json"])
        self.assertEqual(code, 0)
        return json.loads(out)

    def three_phase_builder(self) -> base.JournalBuilder:
        start = base.BOOT_BASE_NS
        return video_with_events(
            [
                real_event("serving", t=start + 100 * MS),
                real_event("waiting_for_recording", t=start + 400 * MS),
                real_event("off", t=start + 700 * MS),
            ]
        )

    def test_time_in_each_phase_follows_the_order_of_events_and_the_last_phase_lasts_to_the_end_of_the_journal(self) -> None:
        builder = self.three_phase_builder()
        section = self.summary(builder)["lan_share"]
        until_end = round((journal_end_ns(builder) - (base.BOOT_BASE_NS + 700 * MS)) / NS, 6)
        self.assertEqual(section["events"], 3)
        self.assertEqual(section["phase_events"], {"serving": 1, "waiting_for_recording": 1, "off": 1})
        self.assertEqual(section["phase_seconds"], {"serving": 0.3, "waiting_for_recording": 0.3, "off": until_end})
        self.assertGreater(until_end, 0.2, "после последнего события остался хвост записи")
        self.assertEqual(list(section["phase_seconds"]), ["serving", "waiting_for_recording", "off"], "фазы — в порядке событий")

    def test_last_and_maximum_connections_differ_and_last_bytes_come_from_the_last_event(self) -> None:
        section = self.summary(self.three_phase_builder())["lan_share"]
        # По порядку: соединений 2, 1, 0; байт 1048576, u64::MAX, 0. Последнее — 0 и 0, максимум соединений — 2.
        self.assertEqual(section["last_connections"], 0)
        self.assertEqual(section["last_bytes_sent"], 0)
        self.assertEqual(section["max_connections"], 2)
        builder = video_with_events([real_event("serving", t=base.BOOT_BASE_NS + 100 * MS), real_event("waiting_for_recording", t=base.BOOT_BASE_NS + 400 * MS)])
        section = self.summary(builder)["lan_share"]
        self.assertEqual((section["last_connections"], section["last_bytes_sent"], section["max_connections"]), (1, U64_MAX, 2))

    def test_the_same_phase_repeated_adds_up_its_time(self) -> None:
        start = base.BOOT_BASE_NS
        builder = video_with_events(
            [
                real_event("serving", t=start + 100 * MS),
                real_event("waiting_for_recording", t=start + 300 * MS),
                real_event("serving", t=start + 500 * MS),
                real_event("off", t=start + 600 * MS),
            ]
        )
        section = self.summary(builder)["lan_share"]
        self.assertEqual(section["phase_events"]["serving"], 2)
        self.assertEqual(section["phase_seconds"]["serving"], 0.3, "0,2 с + 0,1 с")
        self.assertEqual(section["phase_seconds"]["waiting_for_recording"], 0.2)

    def test_text_summary_has_one_line_with_phases_last_values_and_the_maximum(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.write(self.three_phase_builder()))])
        self.assertEqual(code, 0)
        lines = [line for line in out.splitlines() if line.startswith("Раздача сцен")]
        self.assertEqual(len(lines), 1, out)
        line = lines[0]
        self.assertIn("Раздача сцен по Wi-Fi (lan_share): событий 3", line)
        self.assertIn("отдаёт (serving) 0.300 с", line)
        self.assertIn("ждёт конца съёмки RAW-сцены (waiting_for_recording) 0.300 с", line)
        self.assertIn("в конце соединений 0, отдано байт 0", line)
        self.assertIn("максимум соединений 2", line)

    def test_a_video_without_sharing_has_no_section_and_nothing_breaks(self) -> None:
        builder = base.JournalBuilder()
        summary = self.summary(builder)
        self.assertIsNone(summary["lan_share"])
        self.assertNotIn("lan_share", summary["events"])
        code, out, _ = base.run_tool(["summary", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertNotIn("Раздача сцен", out)
        found, _ = self.anomalies(builder)
        self.assertEqual([item for item in found if item["kind"].startswith(KIND) or "lan_share" in item["text"]], [])

    def test_damaged_events_are_survived_and_unknown_words_are_printed_as_they_are(self) -> None:
        start = base.BOOT_BASE_NS
        builder = video_with_events(
            [
                {"k": "event", "t": start + 100 * MS, "event": "lan_share", "phase": "paused", "connections": 4},
                {"k": "event", "t": start + 200 * MS, "event": "lan_share", "connections": "many", "bytes_sent": 7.5},
            ]
        )
        section = self.summary(builder)["lan_share"]
        self.assertEqual(section["events"], 2)
        self.assertEqual(list(section["phase_events"]), ["paused", "?"])
        self.assertEqual((section["last_connections"], section["last_bytes_sent"], section["max_connections"]), (4, None, 4))
        code, out, _ = base.run_tool(["summary", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertIn("paused", out)
        self.assertIn("отдано байт ?", out)


class LanShareAnomalyTests(base.JournalTestCase):
    def lan_share_items(self, builder: base.JournalBuilder) -> list[dict]:
        found, _ = self.anomalies(builder)
        return [item for item in found if item["kind"] == KIND or item["kind"] == f"event:{KIND}"]

    def test_a_working_share_is_one_reference_item_and_not_an_error(self) -> None:
        start = base.BOOT_BASE_NS
        builder = video_with_events(
            [
                real_event("serving", t=start + 100 * MS),
                real_event("waiting_for_recording", t=start + 400 * MS),
                real_event("off", t=start + 700 * MS),
            ]
        )
        items = self.lan_share_items(builder)
        self.assertEqual([item["kind"] for item in items], [KIND], "одна справка на журнал, а не строка на событие и не event:lan_share")
        text = items[0]["text"]
        self.assertTrue(text.startswith("справка, не потеря скорости"), text)
        self.assertIn("в записи работала раздача сцен по Wi-Fi", text)
        self.assertIn("возможная причина просадок", text)
        self.assertIn("отдавала 0.300 с", text)
        self.assertIn("ждала конца съёмки RAW-сцены 0.300 с", text)
        self.assertIn("максимум соединений 2", text)
        self.assertAlmostEqual(items[0]["journal_seconds"], 0.1, places=3, msg="справка стоит у первого включённого состояния")

    def test_bytes_are_counted_as_the_growth_of_the_cumulative_counter(self) -> None:
        start = base.BOOT_BASE_NS
        first = real_event("serving", t=start + 100 * MS)
        second = {**first, "t": start + 300 * MS, "connections": 1, "bytes_sent": first["bytes_sent"] + 5_000}
        items = self.lan_share_items(video_with_events([first, second]))
        self.assertIn("за запись отдано не меньше 5000 байт", items[0]["text"])

    def test_only_a_switched_off_share_gives_no_reference(self) -> None:
        builder = video_with_events([real_event("off", t=base.BOOT_BASE_NS + 100 * MS)])
        self.assertEqual(self.lan_share_items(builder), [])

    def test_a_video_without_sharing_has_no_reference(self) -> None:
        self.assertEqual(self.lan_share_items(base.JournalBuilder()), [])


class LanShareSceneJournalTests(SceneTestCase):
    def test_a_scene_journal_with_a_share_is_summarised_and_explained_too(self) -> None:
        builder = SceneJournalBuilder()
        builder.records.append({**json.loads(rust_pinned_lines()["waiting_for_recording"]), "t": STARTED_NS + 300 * MS})
        builder.end("stopped", 159)
        path = self.scene_journal(builder)
        code, out, _ = base.run_tool(["summary", str(path), "--json"])
        self.assertEqual(code, 0)
        section = json.loads(out)["lan_share"]
        self.assertEqual(section["phase_events"], {"waiting_for_recording": 1})
        self.assertEqual((section["last_connections"], section["last_bytes_sent"]), (1, U64_MAX))
        self.assertGreater(section["phase_seconds"]["waiting_for_recording"], 0)
        self.assertEqual(self.anomaly_kinds(builder).get(KIND), 1)

    def test_a_scene_without_sharing_has_no_section(self) -> None:
        builder = SceneJournalBuilder()
        builder.end("stopped", 159)
        code, out, _ = base.run_tool(["summary", str(self.scene_journal(builder)), "--json"])
        self.assertEqual(code, 0)
        self.assertIsNone(json.loads(out)["lan_share"])
        self.assertNotIn(KIND, self.anomaly_kinds(builder))


if __name__ == "__main__":
    unittest.main()
