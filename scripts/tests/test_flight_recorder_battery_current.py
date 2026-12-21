"""Тесты доприёмки sim-04: записи ``battery_current`` (ток и напряжение батареи) в ``summary`` и команде ``current``.

Результат, а не вызов: каждый тест проверяет числа, которые инструмент насчитал и сказал человеку (ток разряда, мощность, окна,
знак, пометку «СРАВНИВАТЬ НЕЛЬЗЯ»), и падает при поломке подсчёта.

Строки записей взяты НАСТОЯЩИЕ: это точные строки, которые закрепляет Rust-тест ``battery_current_tests`` в
``crates/frame-journal/src/record/battery_current_tests.rs`` (метка ``t`` там условная, 42). Тест
``rust_pinned_lines_are_the_ones_the_tool_reads`` достаёт их прямо из исходника Rust-теста, поэтому изменение формата записи в Rust
ломает этот набор, пока инструмент не догнали.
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
from test_flight_recorder_scene import STARTED_NS as SCENE_STARTED_NS  # noqa: E402
from test_flight_recorder_scene import SceneJournalBuilder  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
RUST_RECORD_LINES = REPO_ROOT / "crates" / "frame-journal" / "src" / "record" / "battery_current_tests.rs"
NS = 1_000_000_000
START = base.BOOT_BASE_NS
NEGATIVE = "negative_when_discharging"
POSITIVE = "positive_when_discharging"


def rust_pinned_lines() -> list[dict]:
    """Строки ``battery_current``, закреплённые Rust-тестом, по порядку в исходнике."""
    source = RUST_RECORD_LINES.read_text(encoding="utf-8")
    lines = re.findall(r'r#"(\{"t":42,"n":7,"k":"battery_current".*?\})"#', source)
    return [json.loads(line) for line in lines]


def sample(t: int, current_ua: int | None, *, sign: str | None = None, voltage_mv: int | None = 4000, temp_dc: int | None = 312,
           charging: str = "discharging", power: str = "unplugged") -> dict:
    """Запись ``battery_current`` в той форме, какой она лежит в файле: нет значения — нет поля."""
    record: dict = {"k": "battery_current", "t": t, "charging": charging, "power_source": power}
    for name, value in (("current_ua", current_ua), ("discharge_sign", sign), ("voltage_mv", voltage_mv), ("battery_temp_dc", temp_dc)):
        if value is not None:
            record[name] = value
    return record


def recording_samples(currents: list[int | None], **kwargs) -> list[dict]:
    """Отсчёты раз в секунду от 1-й секунды записи."""
    return [sample(START + (index + 1) * NS, value, **kwargs) for index, value in enumerate(currents)]


def prehistory_samples(currents: list[int | None], **kwargs) -> list[dict]:
    """Отсчёты предыстории: ДО старта записи (``t < header.started_ns``)."""
    count = len(currents)
    return [sample(START - (count - index) * NS, value, **kwargs) for index, value in enumerate(currents)]


class CurrentTestCase(base.JournalTestCase):
    def video(self, records: list[dict], name: str = "VID_test.journal.jsonl") -> Path:
        builder = base.JournalBuilder(frame_count=2)
        builder.records.extend(records)
        return self.write(builder, name)

    def scene(self, records: list[dict], name: str = "scene.journal.jsonl") -> Path:
        builder = SceneJournalBuilder(frame_count=3)
        builder.records.extend(records)
        return builder.write(self.directory / name)

    def summary(self, path: Path) -> dict:
        code, out, _ = base.run_tool(["summary", str(path), "--json"])
        self.assertEqual(code, 0)
        return json.loads(out)

    def section(self, path: Path) -> dict:
        section = self.summary(path)["battery_current"]
        self.assertIsNotNone(section, "в журнале есть отсчёты — раздел обязан быть")
        return section


class RustPinnedLinesTests(CurrentTestCase):
    def test_rust_pinned_lines_are_the_ones_the_tool_reads(self) -> None:
        pinned = rust_pinned_lines()
        self.assertEqual(len(pinned), 4, "Rust-тест закрепляет четыре строки (две полные, пустую и нулевую)")
        full, inverted = pinned[0], pinned[1]
        self.assertEqual((full["current_ua"], full["discharge_sign"], full["voltage_mv"]), (-482_000, NEGATIVE, 4_011))
        self.assertEqual((inverted["current_ua"], inverted["discharge_sign"]), (733_000, POSITIVE))

    def test_a_real_rust_line_gives_the_discharge_current_with_the_declared_sign(self) -> None:
        line = {**rust_pinned_lines()[0], "t": START + NS}
        section = self.section(self.video([line]))
        recording = section["windows"]["recording"]
        self.assertEqual(section["sign"]["convention"], NEGATIVE)
        self.assertEqual(recording["discharge_ma"]["mean"], 482.0, "мкА со знаком вендора → мА разряда, положительное число")
        self.assertEqual(recording["power_mw"]["mean"], 482.0 * 4011 / 1000, "мощность = ток разряда × напряжение")


class WindowTests(CurrentTestCase):
    def test_recording_and_prehistory_windows_have_exact_statistics(self) -> None:
        currents = [-500_000, -700_000] * 9  # 18 отсчётов: среднее 600 мА, медиана 600, 500..700
        records = prehistory_samples([-300_000, -300_000], sign=NEGATIVE) + recording_samples(currents, sign=NEGATIVE)
        section = self.section(self.video(records))

        recording = section["windows"]["recording"]
        self.assertEqual(recording["samples"], 18)
        self.assertEqual(recording["discharge_ma"], {"mean": 600.0, "median": 600.0, "min": 500.0, "max": 700.0, "n": 18})
        self.assertEqual(recording["power_mw"]["mean"], 2400.0, "600 мА × 4000 мВ = 2400 мВт")
        self.assertEqual(recording["span_s"], 17.0, "от первого до последнего отсчёта")
        self.assertTrue(recording["comparable"])
        self.assertEqual(recording["blockers"], [])

        idle = section["windows"]["no_recording"]
        self.assertEqual(idle["samples"], 2, "предыстория — отдельное окно «записи нет»")
        self.assertEqual(idle["discharge_ma"]["mean"], 300.0)
        self.assertEqual(idle["power_mw"]["mean"], 1200.0)

    def test_the_text_summary_names_the_windows_and_marks_discharge_positive(self) -> None:
        records = prehistory_samples([-300_000], sign=NEGATIVE) + recording_samples([-600_000] * 4, sign=NEGATIVE)
        code, out, _ = base.run_tool(["summary", str(self.video(records))])
        self.assertEqual(code, 0)
        self.assertIn("Ток батареи (battery_current): отсчётов 5", out)
        self.assertIn("положительное число — РАЗРЯД", out)
        self.assertIn("идёт запись видео: отсчётов 4", out)
        self.assertIn("среднее 600.0 мА", out)
        self.assertIn("записи нет (предыстория до нажатия «Запись»): отсчётов 1", out)
        self.assertNotIn("СРАВНИВАТЬ НЕЛЬЗЯ", out, "на батарее с известным знаком сравнивать можно")

    def test_a_scene_journal_names_the_scene_window(self) -> None:
        records = [sample(SCENE_STARTED_NS + (index + 1) * NS, -500_000, sign=NEGATIVE) for index in range(5)]
        code, out, _ = base.run_tool(["summary", str(self.scene(records))])
        self.assertEqual(code, 0)
        self.assertIn("идёт съёмка RAW-сцены: отсчётов 5", out)
        self.assertIn("среднее 500.0 мА", out)

    def test_an_empty_recording_window_says_there_are_no_samples_and_cannot_be_compared(self) -> None:
        section = self.section(self.video(prehistory_samples([-300_000, -300_000], sign=NEGATIVE)))
        recording = section["windows"]["recording"]
        self.assertEqual(recording["samples"], 0)
        self.assertFalse(recording["comparable"])
        self.assertEqual(recording["blockers"], ["в окне нет отсчётов"])


class SignTests(CurrentTestCase):
    def test_an_inverted_vendor_declared_by_the_application_gives_a_positive_discharge(self) -> None:
        section = self.section(self.video(recording_samples([600_000, 620_000], sign=POSITIVE)))
        self.assertEqual(section["sign"]["convention"], POSITIVE)
        self.assertEqual(section["windows"]["recording"]["discharge_ma"]["mean"], 610.0, "знак не перевёрнут: разряд уже положительный")

    def test_an_undeclared_sign_is_detected_from_samples_on_the_battery(self) -> None:
        records = recording_samples([-600_000] * 12)  # 12 отсчётов на батарее, все отрицательные
        section = self.section(self.video(records))
        self.assertEqual(section["sign"]["convention"], NEGATIVE)
        self.assertIn("определён по показаниям на батарее", section["sign"]["method"])
        self.assertEqual(section["windows"]["recording"]["discharge_ma"]["mean"], 600.0)

        positive = self.section(self.video(recording_samples([450_000] * 12)))
        self.assertEqual(positive["sign"]["convention"], POSITIVE)
        self.assertEqual(positive["windows"]["recording"]["discharge_ma"]["mean"], 450.0)

    def test_too_few_samples_on_the_battery_leave_the_sign_unknown_and_block_the_comparison(self) -> None:
        section = self.section(self.video(recording_samples([-600_000] * 3)))
        self.assertIsNone(section["sign"]["convention"])
        recording = section["windows"]["recording"]
        self.assertIsNone(recording["discharge_ma"], "знака нет — ток разряда не выдумывается")
        self.assertEqual(recording["raw_platform_ma"]["mean"], -600.0, "сырой ток платформы показан как есть")
        self.assertFalse(recording["comparable"])
        self.assertTrue(any("знак тока не определён" in blocker for blocker in recording["blockers"]), recording["blockers"])

    def test_a_split_vote_is_ambiguous_not_a_guess(self) -> None:
        currents = [-600_000] * 7 + [600_000] * 5  # 58 % против 42 %: явного большинства нет
        section = self.section(self.video(recording_samples(currents)))
        self.assertIsNone(section["sign"]["convention"])
        self.assertIn("не дают явного большинства", section["sign"]["method"])

    def test_the_command_line_sign_overrides_everything_and_a_conflict_with_the_battery_is_reported(self) -> None:
        path = self.video(recording_samples([-600_000] * 12, sign=NEGATIVE))
        code, out, _ = base.run_tool(["current", str(path), "--discharge-sign", "positive", "--json"])
        self.assertEqual(code, 0)
        section = json.loads(out)["journals"][0]["current"]
        self.assertEqual(section["sign"]["convention"], POSITIVE)
        self.assertIn("--discharge-sign", section["sign"]["method"])
        self.assertEqual(section["windows"]["recording"]["discharge_ma"]["mean"], -600.0, "задан положительный разряд — отрицательный ток это заряд")
        self.assertEqual(len(section["warnings"]), 1, "расхождение с показаниями на батарее названо")
        self.assertIn("расходится", section["warnings"][0])

    def test_contradicting_declarations_in_one_journal_leave_the_sign_unknown(self) -> None:
        records = recording_samples([-600_000] * 3, sign=NEGATIVE) + recording_samples([600_000] * 3, sign=POSITIVE)
        section = self.section(self.video(records))
        self.assertIsNone(section["sign"]["convention"])
        self.assertIn("разное или неизвестное", section["sign"]["method"])


class ChargingTests(CurrentTestCase):
    def test_a_window_on_the_charger_says_loudly_that_it_cannot_be_compared(self) -> None:
        records = recording_samples([-100_000] * 6, sign=NEGATIVE, charging="charging", power="usb")
        path = self.video(records)
        recording = self.section(path)["windows"]["recording"]
        self.assertFalse(recording["comparable"])
        self.assertTrue(any("зарядке" in blocker and "6 из 6" in blocker and "usb 6" in blocker for blocker in recording["blockers"]), recording["blockers"])
        code, out, _ = base.run_tool(["summary", str(path)])
        self.assertEqual(code, 0)
        self.assertIn("СРАВНИВАТЬ НЕЛЬЗЯ", out)

    def test_partial_charging_in_a_window_blocks_it(self) -> None:
        records = recording_samples([-600_000] * 8, sign=NEGATIVE) + [
            sample(START + 20 * NS, -300_000, sign=NEGATIVE, charging="charging", power="ac")
        ]
        recording = self.section(self.video(records))["windows"]["recording"]
        self.assertFalse(recording["comparable"], "даже один отсчёт на зарядке портит среднее окна")
        self.assertTrue(any("1 из 9" in blocker for blocker in recording["blockers"]))

    def test_an_unknown_power_source_cannot_prove_the_phone_was_on_the_battery(self) -> None:
        recording = self.section(self.video(recording_samples([-600_000] * 6, sign=NEGATIVE, power="unknown")))["windows"]["recording"]
        self.assertFalse(recording["comparable"])
        self.assertTrue(any("источник питания неизвестен" in blocker for blocker in recording["blockers"]))

    def test_full_or_not_charging_on_the_battery_is_not_a_blocker(self) -> None:
        for state in ("full", "not_charging", "discharging"):
            recording = self.section(self.video(recording_samples([-600_000] * 6, sign=NEGATIVE, charging=state)))["windows"]["recording"]
            self.assertTrue(recording["comparable"], state)

    def test_samples_on_the_charger_do_not_vote_for_the_sign(self) -> None:
        records = recording_samples([900_000] * 12, charging="charging", power="usb")  # заряд идёт ПОЛОЖИТЕЛЬНЫМ током
        section = self.section(self.video(records))
        self.assertIsNone(section["sign"]["convention"], "на зарядке знак разряда не узнать")


class MissingValueTests(CurrentTestCase):
    def test_a_missing_current_is_not_a_zero_but_a_real_zero_is_counted(self) -> None:
        records = recording_samples([-600_000, None, 0], sign=NEGATIVE)
        recording = self.section(self.video(records))["windows"]["recording"]
        self.assertEqual(recording["samples"], 3)
        self.assertEqual(recording["discharge_ma"]["n"], 2, "отсчёт без тока в среднее не входит")
        self.assertEqual(recording["discharge_ma"]["mean"], 300.0, "(600 + 0) / 2: настоящий ноль считается")
        self.assertTrue(any("платформа тока не дала" in note for note in recording["notes"]))

    def test_a_missing_voltage_leaves_the_power_of_that_sample_out(self) -> None:
        records = [
            sample(START + NS, -600_000, sign=NEGATIVE, voltage_mv=4000),
            sample(START + 2 * NS, -600_000, sign=NEGATIVE, voltage_mv=None),
        ]
        recording = self.section(self.video(records))["windows"]["recording"]
        self.assertEqual(recording["discharge_ma"]["n"], 2)
        self.assertEqual(recording["power_mw"]["n"], 1, "мощность — только по отсчёту, где есть и ток, и напряжение")

    def test_a_boolean_or_fractional_current_is_not_taken_for_a_number(self) -> None:
        records = recording_samples([-600_000], sign=NEGATIVE)
        records.append({**sample(START + 5 * NS, None, sign=NEGATIVE), "current_ua": True})
        records.append({**sample(START + 6 * NS, None, sign=NEGATIVE), "current_ua": -600_000.5})
        recording = self.section(self.video(records))["windows"]["recording"]
        self.assertEqual(recording["samples"], 3)
        self.assertEqual(recording["discharge_ma"]["n"], 1)

    def test_a_few_samples_are_flagged_as_unreliable(self) -> None:
        recording = self.section(self.video(recording_samples([-600_000] * 3, sign=NEGATIVE)))["windows"]["recording"]
        self.assertTrue(any("мало отсчётов" in note for note in recording["notes"]))


class EmptyJournalTests(CurrentTestCase):
    def test_a_journal_without_samples_has_no_section_and_the_summary_is_unchanged(self) -> None:
        path = self.video([])
        summary = self.summary(path)
        self.assertIsNone(summary["battery_current"])
        code, out, _ = base.run_tool(["summary", str(path)])
        self.assertEqual(code, 0)
        self.assertNotIn("Ток батареи", out)

    def test_the_current_command_says_plainly_that_there_are_no_samples(self) -> None:
        code, out, _ = base.run_tool(["current", str(self.video([]))])
        self.assertEqual(code, 0)
        self.assertIn("отсчётов battery_current нет", out)

    def test_battery_current_is_a_known_kind_not_an_unknown_one(self) -> None:
        summary = self.summary(self.video(recording_samples([-600_000] * 3, sign=NEGATIVE)))
        self.assertEqual(summary["counts"]["battery_current"], 3)
        self.assertNotIn("battery_current", summary["unknown_kinds"])


class CompareCommandTests(CurrentTestCase):
    def test_four_journals_make_a_table_in_the_given_order_with_exact_numbers(self) -> None:
        scene_1080 = self.scene([sample(SCENE_STARTED_NS + (i + 1) * NS, -800_000, sign=NEGATIVE, voltage_mv=4000) for i in range(6)], "scene-1080.journal.jsonl")
        video_1080 = self.video(recording_samples([-600_000] * 6, sign=NEGATIVE), "video-1080.journal.jsonl")
        scene_4k = self.scene([sample(SCENE_STARTED_NS + (i + 1) * NS, -1_000_000, sign=NEGATIVE, voltage_mv=3900) for i in range(6)], "scene-4k.journal.jsonl")
        video_4k = self.video(recording_samples([-900_000] * 6, sign=NEGATIVE, charging="charging", power="usb"), "video-4k.journal.jsonl")

        code, out, _ = base.run_tool(["current", str(scene_1080), str(video_1080), str(scene_4k), str(video_4k), "--json"])
        self.assertEqual(code, 0)
        table = json.loads(out)["table"]
        self.assertEqual([row["name"] for row in table], ["scene-1080", "video-1080", "scene-4k", "video-4k"])
        self.assertEqual([row["mode"] for row in table], ["scene", "video", "scene", "video"])
        self.assertEqual([row["mean_ma"] for row in table], [800.0, 600.0, 1000.0, 900.0])
        self.assertEqual([row["mean_mw"] for row in table], [3200.0, 2400.0, 3900.0, 3600.0])
        self.assertEqual([row["comparable"] for row in table], [True, True, True, False], "последний журнал снят на зарядке")
        self.assertTrue(any("зарядке" in blocker for blocker in table[3]["blockers"]))

    def test_the_text_table_calls_out_the_incomparable_journal(self) -> None:
        good = self.scene([sample(SCENE_STARTED_NS + (i + 1) * NS, -800_000, sign=NEGATIVE) for i in range(6)], "good.journal.jsonl")
        charging = self.video(recording_samples([-100_000] * 6, sign=NEGATIVE, charging="charging", power="usb"), "on-charger.journal.jsonl")
        code, out, _ = base.run_tool(["current", str(good), str(charging)])
        self.assertEqual(code, 0)
        self.assertIn("Окно «идёт запись»", out)
        self.assertIn("можно", out)
        self.assertIn("НЕЛЬЗЯ", out)
        self.assertIn("on-charger: СРАВНИВАТЬ НЕЛЬЗЯ", out)

    def test_a_journal_without_samples_stays_in_the_table_as_not_comparable(self) -> None:
        good = self.video(recording_samples([-600_000] * 6, sign=NEGATIVE))
        empty = self.scene([], "empty.journal.jsonl")
        code, out, _ = base.run_tool(["current", str(good), str(empty), "--json"])
        self.assertEqual(code, 0)
        table = json.loads(out)["table"]
        self.assertEqual((table[1]["samples"], table[1]["comparable"], table[1]["mean_ma"]), (0, False, None))

    def test_an_unreadable_journal_fails_with_the_unreadable_exit_code(self) -> None:
        code, _, err = base.run_tool(["current", str(self.directory / "missing.journal.jsonl")])
        self.assertEqual(code, 2)
        self.assertIn("не читается", err)


if __name__ == "__main__":
    unittest.main()
