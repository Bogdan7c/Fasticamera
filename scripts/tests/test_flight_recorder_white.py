"""Тесты команды ``white``, аномалии скачка цвета и раздела белого в ``at``: результат, а не вызов."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from three_a_journal_builder import ThreeAJournalBuilder, ThreeAToolMixin, seq_of  # noqa: E402

MANUAL = {"kind": "manual"}
FOLLOW_OFF = {"kind": "off"}


def manual_from(builder: ThreeAJournalBuilder, first_index: int, *, mired: float = 160.0, generation: int = 2) -> None:
    """Со кадра ``first_index`` рендер применяет ручное белое (указание поколения ``generation``), движок пишет состояние «рука»."""
    builder.white_state(first_index, generation=generation, cause="changed", origin=MANUAL, follow=FOLLOW_OFF, kelvin=1_000_000 / mired)
    for index in range(first_index, builder.frame_count):
        builder.white(index, applied={"mired": mired, "duv": 0.0}, target={"mired": mired, "duv": 0.0}, directive_generation=generation)


class WhiteReportTests(ThreeAToolMixin, base.JournalTestCase):
    def rows(self, builder: ThreeAJournalBuilder) -> dict[int, dict]:
        return {row["seq"]: row for row in self.tool_json(builder, "white", "--per", "frame")["rows"]}

    def test_each_frame_is_joined_to_the_engine_state_of_its_own_generation(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.white_state(0, generation=1, cause="followed")  # источник «phone», слежение
        manual_from(builder, 30)
        rows = self.rows(builder)
        self.assertEqual((rows[seq_of(20)]["origin"], rows[seq_of(20)]["source"], rows[seq_of(20)]["follow"]), ("source", "phone", "following"))
        self.assertEqual((rows[seq_of(35)]["origin"], rows[seq_of(35)]["follow"], rows[seq_of(35)]["state_generation"]), ("manual", "off", 2))
        self.assertAlmostEqual(rows[seq_of(35)]["held_mired"], 160.0)
        self.assertEqual((rows[seq_of(35)]["mired"], rows[seq_of(35)]["duv"]), (160.0, 0.0))

    def test_the_manual_white_does_not_follow_the_camera_estimate(self) -> None:
        builder = ThreeAJournalBuilder()
        manual_from(builder, 10)
        for index in range(10, 60):  # оценка камеры гуляет, применённое белое рендера — нет
            builder.hint(index, color_gains=[1.0 + index / 100, 1.0, 1.0, 2.0 - index / 100])
        rows = self.rows(builder)
        self.assertEqual({rows[seq_of(index)]["mired"] for index in range(10, 60)}, {160.0})
        self.assertEqual({rows[seq_of(index)]["origin"] for index in range(10, 60)}, {"manual"})
        self.assertNotEqual(rows[seq_of(20)]["color_gains"], rows[seq_of(50)]["color_gains"], "оценка HAL показана как есть, температура из неё не выдумана")

    def test_among_states_of_one_generation_the_last_before_the_frame_wins(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.white_state(0, generation=1, cause="changed", t_ns=builder.frame_t(0) - 1_000_000)
        builder.white_state(0, generation=1, cause="origin_changed", origin=MANUAL, follow=FOLLOW_OFF, t_ns=builder.frame_t(25))  # то же поколение, позже
        rows = self.rows(builder)
        self.assertEqual((rows[seq_of(20)]["origin"], rows[seq_of(20)]["state_cause"]), ("source", "changed"))
        self.assertEqual((rows[seq_of(30)]["origin"], rows[seq_of(30)]["state_cause"]), ("manual", "origin_changed"))

    def test_when_every_state_of_the_generation_is_later_the_earliest_is_taken(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.white_state(0, generation=1, cause="changed", t_ns=builder.frame_t(40))  # состояние записано движком позже кадра (гонка потоков)
        builder.white_state(0, generation=1, cause="origin_changed", origin=MANUAL, follow=FOLLOW_OFF, t_ns=builder.frame_t(50))
        self.assertEqual(self.rows(builder)[seq_of(20)]["state_cause"], "changed")

    def test_a_state_without_a_generation_is_not_attached_to_frames(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.white_state(0, generation=None, cause="journal_file_start")
        row = self.rows(builder)[seq_of(10)]
        self.assertEqual((row["origin"], row["state_generation"]), (None, None))
        self.assertEqual(len(self.tool_json(builder, "white")["states"]), 1, "но в списке смен состояние есть")

    def test_ramping_frames_are_counted_and_the_progress_is_shown(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(20, 25):
            builder.white(index, transition={"state": "ramping", "progress": (index - 19) / 5})
        report = self.tool_json(builder, "white")
        self.assertEqual(report["rows"][0]["ramping_frames"], 5)
        frame_rows = self.rows(builder)
        self.assertEqual((frame_rows[seq_of(22)]["transition"], frame_rows[seq_of(22)]["progress"]), ("ramping", 0.6))

    def test_actions_refusals_and_hint_coverage_are_reported(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.action(builder.frame_t(20), "white_manual", kelvin=3200.0, duv=0.0, transition={"kind": "immediate"})
        builder.action(builder.frame_t(21), "exposure_bias", ev=1.0)
        builder.event(builder.frame_t(22), "white_take_refused", reason="not_streaming")
        report = self.tool_json(builder, "white")
        self.assertEqual([(entry["action"], entry["nearest_seq"]) for entry in report["actions"]], [("white_manual", seq_of(20))])
        self.assertEqual(report["refusals"], {"not_streaming": 1})
        self.assertEqual(report["hint_frames"], 60)

    def test_layer_off_says_so_and_keeps_actions_and_refusals(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        builder.action(builder.frame_t(20), "white_follow", source="phone")
        builder.event(builder.frame_t(22), "white_take_refused", reason="engine_failed")
        report = self.tool_json(builder, "white", "--per", "frame")
        self.assertFalse(report["layer_enabled"])
        self.assertTrue(any("слой white выключен" in note for note in report["notes"]))
        self.assertEqual((len(report["actions"]), report["refusals"]), (1, {"engine_failed": 1}))
        self.assertFalse(any(row["has_record"] for row in report["rows"]))

    def test_text_output_shows_origin_and_state_lines(self) -> None:
        builder = ThreeAJournalBuilder()
        manual_from(builder, 30)
        code, out, _ = base.run_tool(["white", str(self.write(builder))])
        self.assertEqual(code, 0)
        self.assertIn("происхождение manual", out)
        self.assertIn("причина changed, поколение 2", out)


class WhiteAnomalyTests(ThreeAToolMixin, base.JournalTestCase):
    def jumps(self, builder: ThreeAJournalBuilder) -> list[dict]:
        return [a for a in self.anomalies(builder)[0] if a["kind"] == "white_color_jump"]

    def test_an_immediate_manual_white_is_a_jump_with_the_new_directive_and_the_action_named(self) -> None:
        builder = ThreeAJournalBuilder()
        builder.action(builder.frame_t(30), "white_manual", kelvin=6250.0, duv=0.0, transition={"kind": "immediate"})
        manual_from(builder, 30, mired=160.0)
        jump = self.jumps(builder)
        self.assertEqual(len(jump), 1)
        self.assertEqual(jump[0]["seq"], seq_of(30))
        self.assertIn("-40.0 mired", jump[0]["text"])
        self.assertIn("новое указание движка (поколение 1 → 2; причина записи changed, происхождение manual", jump[0]["text"])
        self.assertIn("white_manual", jump[0]["text"])

    def test_a_smooth_ramp_is_not_a_jump(self) -> None:
        builder = ThreeAJournalBuilder()
        for step, index in enumerate(range(20, 30), start=1):
            builder.white(index, applied={"mired": 200.0 - 4 * step, "duv": 0.005}, transition={"state": "ramping", "progress": step / 10})
        for index in range(30, 60):
            builder.white(index, applied={"mired": 160.0, "duv": 0.005})
        self.assertEqual(self.jumps(builder), [], "переход идёт по замыслу; конец перехода на 160 — то же значение, что на последнем кадре перехода")

    def test_pairs_with_no_applied_white_or_a_hidden_cold_start_frame_are_not_judged(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(0, 10):  # указания движка ещё нет: запасное D65
            builder.white(index, applied_from="no_directive", applied=None, cold_start={"state": "hide"})
        for index in range(10, 60):
            builder.white(index, applied={"mired": 120.0, "duv": 0.0})
        builder.white_overrides[10].update({"cold_start": {"state": "hide"}})
        self.assertEqual(self.jumps(builder), [])

    def test_a_jump_without_a_new_directive_or_action_says_the_cause_was_not_found(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(30, 60):
            builder.white(index, applied={"mired": 230.0, "duv": 0.005})
        jump = self.jumps(builder)
        self.assertEqual(len(jump), 1)
        self.assertIn("причина: не найдена", jump[0]["text"])

    def test_the_duv_threshold_alone_makes_a_jump(self) -> None:
        builder = ThreeAJournalBuilder()
        for index in range(30, 60):
            builder.white(index, applied={"mired": 200.0, "duv": 0.012})  # +0,007 при пороге 0,003, mired те же
        self.assertEqual(len(self.jumps(builder)), 1)

    def test_a_layer_off_recording_has_no_color_findings(self) -> None:
        builder = ThreeAJournalBuilder(layers=())
        for index in range(30, 60):
            builder.white(index, applied={"mired": 230.0, "duv": 0.005})
        self.assertEqual(self.jumps(builder), [])


class WhiteAtTests(ThreeAToolMixin, base.JournalTestCase):
    def test_the_frame_shows_white_frame_state_and_the_camera_estimate(self) -> None:
        builder = ThreeAJournalBuilder()
        manual_from(builder, 30)
        builder.hint(35, color_gains=[1.5, 1.0, 1.0, 1.25])
        builder.action(builder.frame_t(35), "white_manual", kelvin=6250.0, duv=0.0, transition={"kind": "immediate"})
        journal = self.write(builder)
        code, out, err = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(35) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0, err)
        section = json.loads(out)["records"]["white"]
        self.assertEqual((section["state_view"]["origin"], section["state_view"]["state_generation"]), ("manual", 2))
        self.assertEqual(section["hint"]["color_gains"], [1.5, 1.0, 1.0, 1.25])
        self.assertEqual([action["action"] for action in section["actions_nearby"]], ["white_manual"])
        code, text, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(35) / 1e6:.6f}"])
        self.assertIn("происхождение manual", text)
        self.assertIn("white_hint (оценка HAL, как есть): усиления [1.5, 1.0, 1.0, 1.25]", text)


if __name__ == "__main__":
    unittest.main()
