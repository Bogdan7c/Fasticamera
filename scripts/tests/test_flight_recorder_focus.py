"""Тесты команды ``focus``, аномалий фокуса (охота, сбой) и раздела фокуса в ``at``: результат, а не вызов."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from three_a_journal_builder import ThreeAJournalBuilder, ThreeAToolMixin, seq_of  # noqa: E402

TAP = {"request": 7, "rect": [0.25, 0.5, 0.125, 0.125], "lock": "unlocked"}


def tap_and_settle(builder: ThreeAJournalBuilder, *, start: int = 20, end: int = 30, request: int = 7, outcome: str = "focused") -> None:
    """Тап на кадре ``start``: движок видит сканирование, кадры несут номер триггера, на кадре ``end`` фокус окончен ``outcome``."""
    builder.action(builder.frame_t(start) - 2_000_000, "metering_point", **{**TAP, "request": request})
    builder.focus_state(start, plan={"kind": "single_shot", "request": request}, progress={"kind": "scanning", "request": request})
    for index in range(start, end):
        builder.focus(index, af_state="active_scan", lens_state="moving", trigger_request=request if index == start else None)
    for key in range(start, start + 1):
        builder.focus_overrides[key]["trigger_request"] = request
    builder.focus_state(end, plan={"kind": "single_shot", "request": request}, progress={"kind": "settled", "request": request, "outcome": outcome})


class FocusReportTests(ThreeAToolMixin, base.JournalTestCase):
    def test_a_trigger_is_assembled_from_start_outcome_first_frame_and_duration(self) -> None:
        builder = ThreeAJournalBuilder()
        tap_and_settle(builder)
        report = self.tool_json(builder, "focus")
        self.assertEqual(len(report["triggers"]), 1)
        trigger = report["triggers"][0]
        self.assertEqual((trigger["request"], trigger["outcome"], trigger["first_frame_seq"]), (7, "focused", seq_of(20)))
        self.assertAlmostEqual(trigger["duration_ms"], 10 * base.FRAME_PERIOD_NS / 1e6, places=3)
        self.assertEqual(report["outcomes"], {"focused": 1})
        self.assertEqual(report["taps"][0]["request"], 7)
        self.assertEqual(report["af_states"], {"passive_focused": 50, "active_scan": 10})
        self.assertEqual(report["lens_states"], {"stationary": 50, "moving": 10})

    def test_a_state_repeat_for_a_new_journal_file_is_not_a_new_trigger_or_a_new_outcome(self) -> None:
        builder = ThreeAJournalBuilder()
        tap_and_settle(builder)
        builder.focus_state(45, plan={"kind": "single_shot", "request": 7}, progress={"kind": "settled", "request": 7, "outcome": "not_focused"}, cause="journal_file_start")
        builder.focus_state(46, plan={"kind": "single_shot", "request": 99}, progress={"kind": "scanning", "request": 99}, cause="layer_enabled")
        triggers = self.tool_json(builder, "focus")["triggers"]
        self.assertEqual([(trigger["request"], trigger["outcome"]) for trigger in triggers], [(7, "focused")])

    def test_a_failed_trigger_joins_its_outcome_with_the_base_event(self) -> None:
        builder = ThreeAJournalBuilder()
        tap_and_settle(builder, outcome="timed_out")
        builder.event(builder.frame_t(30), "focus_failed", request=7, outcome="timed_out")
        trigger = self.tool_json(builder, "focus")["triggers"][0]
        self.assertEqual((trigger["outcome"], trigger["failed_event"]), ("timed_out", "timed_out"))

    def test_with_the_layer_off_the_failure_event_alone_still_names_the_request(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        builder.event(builder.frame_t(30), "focus_failed", request=8, outcome="trigger_not_delivered")
        report = self.tool_json(builder, "focus")
        self.assertFalse(report["layer_enabled"])
        self.assertTrue(any("слой focus выключен" in note for note in report["notes"]))
        self.assertEqual([(t["request"], t["failed_event"], t["outcome"]) for t in report["triggers"]], [(8, "trigger_not_delivered", None)])

    def test_rows_per_second_show_states_lens_movement_distance_and_triggers(self) -> None:
        builder = ThreeAJournalBuilder()
        tap_and_settle(builder)
        for index in range(20, 30):
            builder.focus(index, focus_distance_diopters=1.0 + (index - 20) * 0.1)
        row = self.tool_json(builder, "focus")["rows"][0]
        self.assertEqual((row["lens_moving_frames"], row["triggers"]), (10, [7]))
        self.assertAlmostEqual(row["distance_min"], 1.0)
        self.assertAlmostEqual(row["distance_max"], 2.0)

    def test_text_output_names_the_trigger_and_its_outcome(self) -> None:
        builder = ThreeAJournalBuilder()
        tap_and_settle(builder)
        code, out, _ = base.run_tool(["focus", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertIn("запрос тапа #7: focused", out)
        self.assertIn("первый кадр с номером seq=120", out)


class FocusAnomalyTests(ThreeAToolMixin, base.JournalTestCase):
    def kinds(self, builder: ThreeAJournalBuilder) -> dict[str, list[dict]]:
        found: dict[str, list[dict]] = {}
        for anomaly in self.anomalies(builder)[0]:
            found.setdefault(anomaly["kind"], []).append(anomaly)
        return found

    @staticmethod
    def hunt(builder: ThreeAJournalBuilder, first: int = 10, last: int = 50) -> None:
        """Дистанция ходит туда-сюда каждые 4 кадра на 0,5 дптр, состояние AF меняется на каждом развороте: типичная охота."""
        for index in range(first, last):
            swing = (index - first) // 4
            builder.focus(index, focus_distance_diopters=2.0 + (0.5 if swing % 2 else 0.0), af_state="passive_scan" if swing % 2 else "passive_unfocused")

    def test_hunting_without_a_tap_is_one_finding_with_changes_and_reversals(self) -> None:
        builder = ThreeAJournalBuilder()
        self.hunt(builder)
        found = self.kinds(builder)["focus_hunting"]
        self.assertEqual(len(found), 1, "пересекающиеся окна сливаются в одну находку")
        self.assertEqual(found[0]["seq"], seq_of(10), "находка начинается с первого настоящего события: смена AF passive_focused -> passive_unfocused на кадре 10")
        self.assertIn("охота фокуса без тапа", found[0]["text"])
        self.assertIn("смен состояния AF 11, разворотов дистанции 9", found[0]["text"], "40 кадров по 4 кадра на качание: 10 смен внутри и одна на возврате к норме, 9 разворотов")

    def test_the_same_motion_with_a_tap_inside_is_not_hunting(self) -> None:
        builder = ThreeAJournalBuilder()
        self.hunt(builder)
        builder.action(builder.frame_t(25), "metering_point", **TAP)
        self.assertNotIn("focus_hunting", self.kinds(builder))

    def test_the_same_motion_right_after_a_lens_switch_is_not_hunting(self) -> None:
        # Новая камера ищет фокус заново — это ожидаемое сканирование, как после тапа (запись C телефона, сессия 05).
        builder = ThreeAJournalBuilder()
        self.hunt(builder)
        builder.action(builder.frame_t(25), "lens_switched", camera="ultra_wide")
        self.assertNotIn("focus_hunting", self.kinds(builder))

    def test_hunting_long_after_a_lens_switch_is_still_found(self) -> None:
        # Исключение действует только в окне рядом со сменой: охота через 6 с после неё (окно 2 с) — находка.
        builder = ThreeAJournalBuilder(frame_count=460)  # 460 кадров по 1/60 с — запись длиннее окна в 3 раза
        builder.action(builder.frame_t(10), "lens_switched", camera="ultra_wide")
        self.hunt(builder, first=400, last=440)
        found = self.kinds(builder)["focus_hunting"]
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["seq"], seq_of(400), "находка начинается с охоты, а не со смены объектива")

    def test_a_calm_scan_and_a_single_refocus_are_not_hunting(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(20, 40):  # один плавный подход линзы и остановка: один разворот не нужен, смен AF две
            builder.focus(index, focus_distance_diopters=2.0 + (index - 20) * 0.05, af_state="passive_scan", lens_state="moving")
        self.assertNotIn("focus_hunting", self.kinds(builder))

    def test_small_distance_wobble_below_the_step_is_not_reversals(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(10, 50):
            builder.focus(index, focus_distance_diopters=2.0 + (0.02 if index % 2 else 0.0))  # шум 0,02 дптр при шаге 0,1
        self.assertNotIn("focus_hunting", self.kinds(builder))

    def test_one_failure_is_one_finding_naming_the_request_and_not_a_second_generic_event(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.event(builder.frame_t(30), "focus_failed", request=7, outcome="timed_out")
        found = self.kinds(builder)
        self.assertEqual(len(found["focus_failed"]), 1)
        self.assertEqual(found["focus_failed"][0]["seq"], seq_of(30), "привязано к ближайшему кадру")
        self.assertIn("запрос тапа #7, исход timed_out", found["focus_failed"][0]["text"])
        self.assertNotIn("event:focus_failed", found)

    def test_failures_are_found_with_the_layer_off_and_hunting_is_silent(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        builder.event(builder.frame_t(30), "focus_failed", request=7, outcome="trigger_not_delivered")
        for index in range(10, 50):
            builder.focus(index, focus_distance_diopters=2.0 + (0.5 if (index // 4) % 2 else 0.0))
        found = self.kinds(builder)
        self.assertEqual(len(found["focus_failed"]), 1)
        self.assertNotIn("focus_hunting", found)


class FocusAtTests(ThreeAToolMixin, base.JournalTestCase):
    def test_the_frame_shows_focus_frame_state_trigger_and_nearby_failure(self) -> None:
        builder = ThreeAJournalBuilder()
        tap_and_settle(builder, outcome="timed_out")
        builder.event(builder.frame_t(30), "focus_failed", request=7, outcome="timed_out")
        journal = self.write(builder)
        code, out, err = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(30) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0, err)
        section = json.loads(out)["records"]["focus"]
        self.assertEqual(section["focus_frame"]["af_state"], "passive_focused")
        self.assertEqual(section["state"]["progress"], {"kind": "settled", "request": 7, "outcome": "timed_out"})
        self.assertEqual([event["outcome"] for event in section["failures_nearby"]], ["timed_out"])
        code, text, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(30) / 1e6:.6f}"])
        self.assertIn("focus_failed рядом: запрос #7, исход timed_out", text)


if __name__ == "__main__":
    unittest.main()
