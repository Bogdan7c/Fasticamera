"""Тесты раздела ``three_a`` команды ``summary``: счётчики журнала и сверка со старой диагностикой (``--video-budget``).

Сценарий журнала с ИЗВЕСТНЫМИ числами (окно сверки — кадры 0..49): 4 принятых замера и 1 устаревший, 2 предложения, расписание
статистики каждый третий кадр, снятие точки (2 снято, 1 отказ наблюдения, 1 отказ возврата из фона — его счётчик не считает),
2 сбоя фокуса, 1 триггер фокуса, 1 потерянная метка. Эти числа записаны в тесте руками, а не пересчитаны кодом инструмента.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from test_flight_recorder_focus import tap_and_settle  # noqa: E402
from three_a_journal_builder import ThreeAJournalBuilder, ThreeAToolMixin  # noqa: E402

# Что должны насчитать старые счётчики за окно (before, at_stop] = кадры 0..49 (записи с меткой t внутри окна).
EXPECTED = {
    "accepted": 4, "failed": 0, "rejected_foreign_area": 0, "rejected_stale": 1, "ignored_manual": 0, "ignored_holding": 0, "skipped_no_paired_exposure": 0,
    "skipped_no_exposure_stamp": 0, "skipped_meter_busy": 0, "skipped_area_unavailable": 0, "statistics_stale": 0,
    "proposals_published": 2, "requested": 17, "skipped_by_period": 33, "points_released": 2, "point_obsolete_ignored": 1,
    "ae_foreign_camera_proposals_rejected": 0, "focus_timeouts": 1, "focus_trigger_failures": 1, "focus_triggers_sent": 1, "lost_exposure_stamps": 1,
}


def scenario(layers: tuple[str, ...] = ("exposure", "white", "focus")) -> ThreeAJournalBuilder:
    builder = ThreeAJournalBuilder(layers=layers)
    for measured in (5, 10, 15, 20):
        builder.metering(measured)
    builder.metering(30, "rejected_stale")
    builder.proposal(12, 10)
    builder.proposal(24, 20)
    builder.point_released(33, "released", "scene_changed")
    builder.point_released(36, "released", "region_outside_frame")
    builder.point_released(38, "held_by_lock", "scene_changed")
    builder.point_released(39, "no_point", "returned_to_app", request=None)  # возврат из фона без точки — наблюдением не считается
    tap_and_settle(builder, start=20, end=30, request=7, outcome="focused")
    builder.focus_state(40, plan={"kind": "single_shot", "request": 8}, progress={"kind": "settled", "request": 8, "outcome": "trigger_not_delivered"})
    builder.event(builder.frame_t(45), "focus_failed", request=7, outcome="timed_out")
    builder.event(builder.frame_t(46), "focus_failed", request=8, outcome="trigger_not_delivered")
    builder.lose_stamp(40)
    return builder


# Группа раздела отчёта (источник счётчика у приложения) каждого сверяемого счётчика — записана руками по `video_budget_three_a.rs`.
GROUP_OF = {
    **{name: "auto_exposure" for name in list(EXPECTED)[:12]},  # 11 вердиктов замера и proposals_published
    "requested": "statistics", "skipped_by_period": "statistics",
    **{name: "engine" for name in ("points_released", "point_obsolete_ignored", "ae_foreign_camera_proposals_rejected", "focus_timeouts", "focus_trigger_failures", "focus_triggers_sent")},
    "lost_exposure_stamps": "android",
}
SOURCES = ("auto_exposure", "statistics", "white_render", "engine", "white_engine", "android")


def grouped(values: dict[str, int], *, own_ae: bool = True) -> dict:
    """Снимок приложения: счётчики по шести источникам (``null`` вместо группы нашего AE, если его не было)."""
    result: dict = {source: {} for source in SOURCES}
    for name, number in values.items():
        result[GROUP_OF[name]][name] = number
    if not own_ae:
        result["auto_exposure"] = result["statistics"] = None
    return result


class ReconcileCase(ThreeAToolMixin, base.JournalTestCase):
    def video_budget(self, builder: ThreeAJournalBuilder, *, render_age_ms: float | None = 0, engine_age_ms: float | None = 0, delta: dict | None = None,
                     flat: bool = False, own_ae: bool = True, before: dict | None = None, restarted: dict | None = None, **changes) -> Path:
        """Отчёт video-budget в виде раздела ``three_a`` приложения: ``delta_until_stop`` — точные числа окна; ``delta`` и ``changes`` его портят.

        ``render_age_ms`` / ``engine_age_ms`` — ``counters_max_age_ms.render`` / ``.engine`` (``None`` у движка — не измеряется);
        ``flat`` — запасная форма без групп; ``restarted`` — признаки ``counters_restarted``; ``before`` — показания ``before`` поверх нулей."""
        numbers = {**EXPECTED, **(delta or {})}
        zero = {name: 0 for name in numbers}
        before_values = dict(before or {})
        before_time = before_values.pop("boottime_ns", builder.frame_t(0) - 1)
        wrap = (lambda values: dict(values)) if flat else (lambda values: grouped(values, own_ae=own_ae))
        section = {
            "presence": "own_auto_exposure" if own_ae else "no_own_auto_exposure",
            "before": {"boottime_ns": before_time, **wrap({**zero, **before_values})},
            "at_stop": {"boottime_ns": builder.frame_t(50) - 1, **wrap(numbers)},
            "after": {"boottime_ns": builder.frame_t(55), **wrap(numbers)},
            "delta": wrap(numbers), "delta_until_stop": wrap(numbers),
            "counters_restarted": {"render_auto_exposure": False, "render_statistics": False, "render_white": False, "engine": False, "android": False, **(restarted or {})},
            "counters_max_age_ms": {"render": render_age_ms, "engine": engine_age_ms, "android": 0}, **changes,
        }
        path = self.directory / "report.json"
        path.write_text(json.dumps({"scenario": "video-budget", "three_a": section}), encoding="utf-8")
        return path

    def summary_with(self, builder: ThreeAJournalBuilder, report: Path, *, footer: bool = True) -> dict:
        journal = builder.write(self.directory / "VID_test.journal.jsonl", footer=footer)
        code, out, err = base.run_tool(["summary", str(journal), "--video-budget", str(report), "--json"])
        self.assertEqual(code, 0, err + out)
        return json.loads(out)["three_a"]["reconciliation"]

    @staticmethod
    def by_name(result: dict) -> dict[str, dict]:
        return {entry["counter"]: entry for entry in result["counters"]}


class ReconciliationTests(ReconcileCase):
    def test_exact_counters_match_the_journal_number_for_number(self) -> None:
        result = self.summary_with(scenario(), self.video_budget(scenario()))
        self.assertEqual(result["verdict"], "ok", result)
        entries = self.by_name(result)
        self.assertEqual({name: entry["journal"] for name, entry in entries.items()}, EXPECTED, "числа журнала — те, что записаны в сценарии руками")
        self.assertTrue(all(entry["ok"] for entry in entries.values()))

    def test_a_release_by_a_camera_switch_is_not_counted_as_the_engine_releasing_the_point(self) -> None:
        builder = scenario()
        builder.point_released(34, "released", "camera_switch")  # снятие по конфигу при смене камеры: счётчик points_released его не считает
        entry = self.by_name(self.summary_with(builder, self.video_budget(builder)))["points_released"]
        self.assertEqual((entry["journal"], entry["ok"]), (2, True))

    def test_a_focus_state_repeat_is_not_a_trigger_sent(self) -> None:
        builder = scenario()
        builder.focus_state(41, plan={"kind": "single_shot", "request": 55}, progress={"kind": "scanning", "request": 55}, cause="journal_file_start")
        entry = self.by_name(self.summary_with(builder, self.video_budget(builder)))["focus_triggers_sent"]
        self.assertEqual((entry["journal"], entry["ok"]), (1, True))

    def test_a_wrong_report_number_is_a_named_mismatch_with_both_numbers(self) -> None:
        result = self.summary_with(scenario(), self.video_budget(scenario(), delta={"accepted": 5, "points_released": 1}))
        entries = self.by_name(result)
        self.assertEqual(result["verdict"], "mismatch")
        self.assertEqual((entries["accepted"]["ok"], entries["accepted"]["journal_min"], entries["accepted"]["report"], entries["accepted"]["difference"]), (False, 4, 5, -1))
        self.assertEqual((entries["points_released"]["ok"], entries["points_released"]["journal"]), (False, 2))
        self.assertTrue(entries["rejected_stale"]["ok"], "остальные счётчики это не портит")

    def test_the_flat_fallback_form_without_groups_is_read_too(self) -> None:
        result = self.summary_with(scenario(), self.video_budget(scenario(), flat=True))
        self.assertEqual(result["verdict"], "ok", result)
        self.assertEqual(len(result["counters"]), len(EXPECTED))

    def test_a_counter_is_read_only_from_its_own_group(self) -> None:
        builder = scenario()
        path = self.video_budget(builder)
        document = json.loads(path.read_text())
        document["three_a"]["delta_until_stop"]["engine"]["accepted"] = 99  # то же имя в чужой группе (у движка такого счётчика нет)
        path.write_text(json.dumps(document), encoding="utf-8")
        self.assertEqual(self.by_name(self.summary_with(builder, path))["accepted"]["report"], 4)

    def test_each_source_has_its_own_age_and_a_missing_engine_age_falls_back_to_the_threshold(self) -> None:
        builder = scenario()
        result = self.summary_with(builder, self.video_budget(builder, render_age_ms=100, engine_age_ms=None))
        self.assertEqual(result["max_age_ms"], {"render": 100.0, "engine": 250.0, "android": 0.0})
        self.assertEqual(result["max_age_sources"], {"render": "report", "engine": "threshold", "android": "report"})
        entries = self.by_name(result)
        self.assertEqual((entries["accepted"]["age_ms"], entries["points_released"]["age_ms"], entries["lost_exposure_stamps"]["age_ms"]), (100.0, 250.0, 0.0))
        # Возраст движка 250 мс расширяет границы его счётчиков: снятие точки на кадре 36 (позже at_stop - 250 мс) уже «могло не попасть».
        self.assertEqual((entries["points_released"]["journal_min"], entries["points_released"]["journal_max"]), (1, 2))
        self.assertEqual((entries["accepted"]["journal_min"], entries["accepted"]["journal_max"]), (4, 4))

    def test_the_delta_is_computed_from_snapshots_when_the_report_has_none(self) -> None:
        path = self.video_budget(scenario())
        document = json.loads(path.read_text())
        del document["three_a"]["delta_until_stop"]
        path.write_text(json.dumps(document), encoding="utf-8")
        result = self.summary_with(scenario(), path)
        self.assertEqual(result["verdict"], "ok", result)

    def test_lost_stamps_are_judged_from_one_side_the_journal_cannot_exceed_the_counter(self) -> None:
        builder = scenario()
        counted_more = self.by_name(self.summary_with(builder, self.video_budget(builder, delta={"lost_exposure_stamps": 3})))["lost_exposure_stamps"]
        self.assertEqual((counted_more["ok"], counted_more["relation"]), (True, "journal_at_most_report"), "счётчик видит результаты, которые не стали кадрами")
        counted_less = self.by_name(self.summary_with(builder, self.video_budget(builder, delta={"lost_exposure_stamps": 0})))["lost_exposure_stamps"]
        self.assertEqual(counted_less["ok"], False, "журнал насчитал потерю, а счётчик нет: так не бывает")

    def test_the_report_age_widens_the_bounds_at_the_edge_of_the_window(self) -> None:
        builder = scenario()
        builder.metering(44)  # запись замера через 3 кадра после кадра 44: за 50 мс до at_stop, ближе возраста 250 мс
        exact = self.by_name(self.summary_with(builder, self.video_budget(builder, render_age_ms=0, delta={"accepted": 4})))["accepted"]
        self.assertEqual((exact["journal_min"], exact["journal_max"], exact["ok"]), (5, 5, False), "возраст 0: запись внутри окна обязана быть посчитана")
        aged = self.by_name(self.summary_with(builder, self.video_budget(builder, render_age_ms=250, delta={"accepted": 4})))["accepted"]
        self.assertEqual((aged["journal_min"], aged["journal_max"], aged["ok"]), (4, 5, True), "возраст 250 мс: счётчик мог ещё не увидеть последнюю запись")

    def test_a_layer_off_leaves_layer_counters_undefined_and_base_event_counters_compared(self) -> None:
        builder = scenario(layers=())
        report = self.video_budget(builder)
        result = self.summary_with(builder, report)
        entries = self.by_name(result)
        self.assertIsNone(entries["accepted"]["ok"])
        self.assertIn("слой журнала (exposure) выключен", entries["accepted"]["reason"])
        self.assertIn("слой журнала (focus) выключен", entries["focus_triggers_sent"]["reason"])
        self.assertEqual((entries["focus_timeouts"]["ok"], entries["lost_exposure_stamps"]["ok"]), (True, True))
        counters = json.loads(self.tool_json_text(builder))["three_a"]["counters"]["whole_journal"]
        self.assertIsNone(counters["accepted"], "без слоя счётчик не определён, а не «0»")
        self.assertEqual(counters["focus_timeouts"], 1)

    def tool_json_text(self, builder: ThreeAJournalBuilder) -> str:
        code, out, _ = base.run_tool(["summary", str(self.write(builder, name="other.journal.jsonl")), "--json"])
        self.assertEqual(code, 0)
        return out

    def test_lane_loss_makes_layer_counters_undecidable_and_base_loss_does_the_same_for_base_events(self) -> None:
        lane = scenario()
        lane.lane_loss(10, count=2, lane="three_a")
        entries = self.by_name(self.summary_with(lane, self.video_budget(lane)))
        self.assertIsNone(entries["accepted"]["ok"])
        self.assertIn("полоса three_a потеряла 2 записей", entries["accepted"]["reason"])
        self.assertTrue(entries["focus_timeouts"]["ok"], "события основы едут по другой очереди")
        main = scenario()
        main.event(main.frame_t(10), "journal_records_lost", count=5)
        entries = self.by_name(self.summary_with(main, self.video_budget(main)))
        self.assertTrue(entries["accepted"]["ok"])
        self.assertIsNone(entries["focus_timeouts"]["ok"])
        self.assertIn("основная очередь журнала потеряла 5", entries["focus_timeouts"]["reason"])

    def test_a_restarted_counter_is_not_judged(self) -> None:
        builder = scenario()
        result = self.summary_with(builder, self.video_budget(builder, before={"accepted": 90}))
        entry = self.by_name(result)["accepted"]
        self.assertIsNone(entry["ok"])
        self.assertIn("перезапускался", entry["reason"])
        self.assertTrue(self.by_name(result)["rejected_stale"]["ok"])

    def test_a_restart_flag_of_one_source_spares_the_other_sources(self) -> None:
        builder = scenario()
        entries = self.by_name(self.summary_with(builder, self.video_budget(builder, restarted={"render_auto_exposure": True})))
        self.assertIsNone(entries["accepted"]["ok"])
        self.assertIn("auto_exposure", entries["accepted"]["reason"])
        self.assertTrue(entries["requested"]["ok"] and entries["points_released"]["ok"] and entries["lost_exposure_stamps"]["ok"])

    def test_without_an_own_ae_its_counters_are_absent_and_the_engine_ones_still_compared(self) -> None:
        builder = scenario()
        result = self.summary_with(builder, self.video_budget(builder, own_ae=False))
        names = set(self.by_name(result))
        self.assertTrue({"accepted", "requested", "proposals_published"}.isdisjoint(names))
        self.assertEqual({"points_released", "focus_timeouts", "lost_exposure_stamps"} - names, set())
        self.assertEqual(result["verdict"], "ok")
        self.assertTrue(any("нашего AE на рендере не было" in reason for reason in result["reasons"]))

    def test_a_journal_that_does_not_cover_the_window_is_not_compared(self) -> None:
        builder = scenario()
        early = self.summary_with(builder, self.video_budget(builder, before={"boottime_ns": builder.header["started_ns"] - 5_000_000_000}))
        self.assertEqual((early["verdict"], early["counters"]), ("not_compared", []))
        self.assertIn("журнал начинается", early["reasons"][0])
        torn = self.summary_with(scenario(), self.video_budget(scenario()), footer=False)
        self.assertEqual(torn["verdict"], "not_compared", "оборванный журнал: последняя запись минус период сброса на диск раньше at_stop")
        self.assertIn("оборван или обрезан", torn["reasons"][0])

    def test_counters_the_journal_does_not_mirror_are_listed_not_silently_compared(self) -> None:
        builder = scenario()
        path = self.video_budget(builder)
        document = json.loads(path.read_text())
        document["three_a"]["delta_until_stop"]["white_render"]["answers_published"] = 12
        document["three_a"]["delta_until_stop"]["engine"]["results_observed"] = 99
        path.write_text(json.dumps(document), encoding="utf-8")
        result = self.summary_with(builder, path)
        self.assertEqual(result["not_mirrored"], ["engine.results_observed", "white_render.answers_published"])
        self.assertNotIn("answers_published", self.by_name(result))


class ReportSectionsTests(ReconcileCase):
    def test_a_report_without_three_a_is_not_compared_with_a_reason_when_a_report_was_given(self) -> None:
        builder = scenario()
        path = self.directory / "denoiser-only.json"
        path.write_text(json.dumps({"denoiser": {"presence": "active"}}), encoding="utf-8")
        result = self.summary_with(builder, path)
        self.assertEqual(result["verdict"], "not_compared")
        self.assertIn("нет раздела three_a", result["reasons"][0])

    def test_without_a_report_there_is_no_reconciliation_at_all(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.write(scenario())), "--json"])
        self.assertEqual(code, 0)
        self.assertIsNone(json.loads(out)["three_a"]["reconciliation"])

    def test_a_report_with_only_three_a_works_and_leaves_the_denoiser_alone(self) -> None:
        builder = scenario()
        journal = self.write(builder)
        code, out, err = base.run_tool(["summary", str(journal), "--video-budget", str(self.video_budget(builder)), "--json"])
        self.assertEqual(code, 0, err)
        payload = json.loads(out)
        self.assertEqual(payload["three_a"]["reconciliation"]["verdict"], "ok")
        self.assertIsNone(payload["denoise"]["reconciliation"])

    def test_a_section_nested_in_other_objects_is_found_and_neither_section_is_a_readable_error(self) -> None:
        builder = scenario()
        path = self.video_budget(builder)
        nested = self.directory / "nested.json"
        nested.write_text(json.dumps({"report": {"video_budget": json.loads(path.read_text())}}), encoding="utf-8")
        self.assertEqual(self.summary_with(builder, nested)["verdict"], "ok")
        empty = self.directory / "empty.json"
        empty.write_text(json.dumps({"stabilizer": {}}), encoding="utf-8")
        code, _, err = base.run_tool(["summary", str(self.write(builder)), "--video-budget", str(empty)])
        self.assertEqual(code, 2)
        self.assertIn("нет раздела denoiser", err)
        self.assertIn("нет раздела three_a", err)


class SummarySectionTests(ReconcileCase):
    def test_the_section_counts_what_the_layers_recorded(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.write(scenario())), "--json"])
        section = json.loads(out)["three_a"]
        self.assertEqual(section["layers"], {"exposure": True, "white": True, "focus": True})
        self.assertEqual((section["counts"]["ae_metering"], section["counts"]["ae_frame"], section["counts"]["ae_point_released"]), (5, 60, 4))
        self.assertEqual(section["metering"], {"accepted": 4, "rejected_stale": 1})
        self.assertEqual(section["proposals_published"], 2)
        self.assertEqual(section["point_releases"], {"released": 2, "held_by_lock": 1, "no_point": 1})
        self.assertEqual(section["stamps"], {"echoed_from_target": 59, "lost": 1})
        self.assertEqual(section["focus_outcomes"], {"timed_out": 1, "trigger_not_delivered": 1})
        self.assertEqual(section["base_events"], {"exposure_stamp_lost": 1, "focus_failed": 2})

    def test_text_is_short_and_names_the_verdict_and_the_layers(self) -> None:
        builder = scenario()
        code, out, _ = base.run_tool(["summary", str(self.write(builder)), "--video-budget", str(self.video_budget(builder))])
        self.assertEqual(code, 0)
        self.assertIn("Слои автоматики 3A: включены exposure, white, focus", out)
        self.assertIn("сверка с video-budget.three_a", out)
        self.assertIn("accepted: журнал 4 против отчёта 4 (разность 0) — сошлось", out)
        self.assertIn("lost_exposure_stamps: журнал 1 против отчёта 1 (журнал не больше отчёта)", out)

    def test_all_layers_off_is_one_line_with_the_base_events(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.write(scenario(layers=()))), "--json"])
        self.assertEqual(code, 0)
        code, text, _ = base.run_tool(["summary", str(self.write(scenario(layers=()), name="x.journal.jsonl"))])
        line = next(line for line in text.splitlines() if "Exposure / White Balance / Focus" in line)
        self.assertIn("выключены", line)
        self.assertIn("focus_failed=2", line)

    def test_the_new_kinds_are_known_to_the_reader_not_reported_as_unknown(self) -> None:
        code, out, _ = base.run_tool(["summary", str(self.write(scenario())), "--json"])
        self.assertEqual(json.loads(out)["unknown_kinds"], {})


if __name__ == "__main__":
    unittest.main()
