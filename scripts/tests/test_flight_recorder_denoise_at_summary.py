"""Тесты разделов шумодава в ``at`` и ``summary``: что печатается про кадр и сверка со старыми счётчиками (``--video-budget``)."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from denoise_journal_builder import DenoiseJournalBuilder, DenoiseToolMixin, seq_of  # noqa: E402

ANCHOR_ECHO = {"anchor_missing": "gpu_fallback_reset", "motion": "different_stream"}


def at_json(case: base.JournalTestCase, builder: base.JournalBuilder, index: int) -> dict:
    journal = case.write(builder)
    code, out, err = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}", "--json"])
    case.assertEqual(code, 0, err + out)
    return json.loads(out)["records"]


class AtDenoiseSectionTests(base.JournalTestCase):
    def test_gpu_reset_frame_shows_both_truths_and_the_echo_frame_points_back(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20, usable_tiles=3, inlier_tiles=1, required_inliers=6)
        builder.cpu_restart(23, "motion_unavailable", **ANCHOR_ECHO)
        builder.summary(20, "denoise_temporal", {"full_trust_cells": [10] * 4, "partial_trust_cells": [10] * 4, "rejected_cells": [0] * 4, "unexplained_cells": [0] * 4,
                                                 "accepted_d2_q64_sum": [64 * 20 * 3] * 4}, variant="anchor_update")
        real = at_json(self, builder, 20)["denoise"]
        self.assertEqual(real["frame"]["outcome"], "folded", "процессор на кадре N ещё не знал о сбросе: его запись — «сложен»")
        self.assertEqual(real["align"]["record"]["status"], "fallback_reset")
        self.assertEqual(real["align"]["tiles"]["status"], {"converged": 14, "not_converged": 10})
        self.assertEqual(real["align"]["tiles"]["grid"], [6, 4])
        self.assertEqual([event["event"] for event in real["base_events"]], ["denoise_gpu_reset"])
        role = real["episodes"][0]
        self.assertEqual((role["role"], role["seq"], role["delay_frames"], role["cpu"]["seq"]), ("real", seq_of(20), 3, seq_of(23)))
        digest = real["summaries"][0]
        self.assertAlmostEqual(digest["derived"]["accepted_d2_mean"], 3.0, places=6, msg="d2 принятых: 64*20*3 / (64 * 20)")
        echo = at_json(self, builder, 23)["denoise"]
        self.assertEqual(echo["frame"]["outcome"], "restarted")
        self.assertEqual((echo["episodes"][0]["role"], echo["episodes"][0]["seq"]), ("echo", seq_of(20)))

    def test_the_tile_offset_is_the_residual_of_converged_tiles_only(self) -> None:
        # offset_px — остаток поверх подсказки гироскопа; у не сошедшейся плитки это полпути итераций (на сбое сцены — десятки px
        # мусора), и называть его «наибольшим сдвигом кадра» нельзя.
        builder = DenoiseJournalBuilder()
        tiles = [{"status": "converged", "offset_px": [3.0, 4.0], "gain": 1.0, "bias": 0.0}, {"status": "not_converged", "offset_px": [30.0, 40.0], "gain": 1.0, "bias": 0.0},
                 {"status": "diverged", "offset_px": [0.0, 0.0], "gain": 1.0, "bias": 0.0}]
        builder.align(20, tiles=tiles)
        summary = at_json(self, builder, 20)["denoise"]["align"]["tiles"]
        self.assertAlmostEqual(summary["offset_px_max"], 5.0)
        self.assertAlmostEqual(summary["offset_px_max_unconverged"], 50.0)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(20) / 1e6:.6f}"])
        self.assertIn("наибольший остаточный сдвиг сошедшейся плитки (поверх гироскопа) 5.00 px", out)

    def test_a_frame_without_converged_tiles_has_no_offset_to_show(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.align(20, tiles=[{"status": "not_converged", "offset_px": [30.0, 40.0], "gain": 1.0, "bias": 0.0}])
        self.assertIsNone(at_json(self, builder, 20)["denoise"]["align"]["tiles"]["offset_px_max"])
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(20) / 1e6:.6f}"])
        self.assertIn("сошедшихся плиток нет", out)

    def test_at_shows_how_the_model_was_chosen_and_flags_a_model_that_contradicts_its_own_f(self) -> None:
        def at_text(builder: DenoiseJournalBuilder, index: int) -> str:
            journal = self.write(builder)
            code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(index) / 1e6:.6f}"])
            self.assertEqual(code, 0)
            return out

        builder = DenoiseJournalBuilder()
        builder.header["settings"] = {"denoise_model_f_threshold": 10.0}
        builder.align(21, model="perspective", model_f_ratio=6.4, model_rss_perspective=2.5)
        builder.align(22, model="translation", model_f_ratio=None, model_rss_perspective=None)

        consistent = at_text(builder, 20)
        self.assertIn("выбор модели: F 4.50 при пороге 10.0, сумма квадратов остатков гомографии 0.75 px²", consistent)
        self.assertNotIn("НЕ СОГЛАСНА", consistent)
        self.assertIn("F 6.40 при пороге 10.0, сумма квадратов остатков гомографии 2.5 px² — МОДЕЛЬ НЕ СОГЛАСНА С F", at_text(builder, 21))
        self.assertIn("выбор модели: F-тест не считался", at_text(builder, 22))

        # Журнал до появления полей: строки о выборе модели нет вовсе, а не «не считался».
        legacy = self.write(DenoiseJournalBuilder(), "legacy.journal.jsonl")
        records = [json.loads(line) for line in legacy.read_text(encoding="utf-8").splitlines()]
        for record in records:
            record.pop("model_f_ratio", None)
            record.pop("model_rss_perspective", None)
        legacy.write_text("".join(json.dumps(record) + "\n" for record in records), encoding="utf-8")
        _, out, _ = base.run_tool(["at", str(legacy), "--file-time", f"{base.file_pts_us(20) / 1e6:.6f}"])
        self.assertIn("denoise_align:", out)
        self.assertNotIn("выбор модели", out)

    def test_text_names_the_real_reset_frame_for_the_echo(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20)
        builder.cpu_restart(22, "motion_unavailable", **ANCHOR_ECHO)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(22) / 1e6:.6f}"])
        self.assertEqual(code, 0)
        self.assertIn(f"ЭТОТ кадр — эхо сброса видеокарты кадра seq={seq_of(20)} (задержка 2 кадров)", out)
        self.assertIn("сброс: причина motion_unavailable", out)

    def test_layer_off_is_one_honest_line_and_base_events_still_show(self) -> None:
        builder = DenoiseJournalBuilder(layers=())
        builder.cpu_restart(10, "motion_unavailable")
        section = at_json(self, builder, 10)["denoise"]
        self.assertFalse(section["layer_enabled"])
        self.assertIsNone(section["frame"])
        self.assertEqual([event["event"] for event in section["base_events"]], ["denoise_reset"])
        journal = self.write(builder)
        _, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertIn("Denoise & Motion: слой denoise выключен на этой записи", out)
        self.assertIn("Обработка и зум: слой processing_zoom выключен", out)


class AtProcessingFactsTests(base.JournalTestCase):
    def test_params_in_effect_zoom_plan_and_nearest_stream_change(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.params(5, ["white"], white_xy=[0.31, 0.33], wb_gains=[2.0, 1.0, 1.6])
        builder.params(30, ["levels", "look"], black=[64, 64, 64, 64], white_level=1023)
        builder.zoom_changed(30, "wide", "sharp", switches=1)
        builder.stream_changed(28, cause="new_passport", generation=4)
        early = at_json(self, builder, 10)["processing"]
        self.assertEqual(early["params"]["changed"], ["white"])
        self.assertEqual(early["params"]["white_xy"], [0.31, 0.33])
        self.assertEqual(early["zoom_plan"]["kind"], "wide")
        self.assertEqual(early["zoom_plan_changed"], [])
        late = at_json(self, builder, 40)["processing"]
        self.assertEqual(late["params"]["changed"], ["levels", "look"], "в силе последняя запись не позже кадра")
        self.assertEqual(late["stream_change"]["record"]["generation"], 4)
        at_change = at_json(self, builder, 30)["processing"]
        self.assertEqual([(record["from"], record["to"]) for record in at_change["zoom_plan_changed"]], [("wide", "sharp")])
        self.assertEqual(at_change["params"]["changed"], ["levels", "look"], "параметры кадра 30 вступили на нём самом")

    def test_at_shows_the_cause_of_the_params_record_in_effect_and_stays_silent_for_a_journal_without_it(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.params(5, ["stream"], cause="resolved", stages=["levels"])
        builder.params(20, [], cause="journal_file_start", stages=["levels"])
        journal = self.write(builder)
        _, repeated, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(25) / 1e6:.6f}"])
        self.assertIn("причина journal_file_start, изменено []", repeated)
        _, resolved, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertIn("причина resolved, изменено ['stream']", resolved)
        legacy = DenoiseJournalBuilder()
        legacy.params(5, ["stream"], stages=["levels"])  # журнал до пакета F3: поля `cause` нет
        legacy_journal = self.write(legacy, name="legacy.journal.jsonl")
        _, old, _ = base.run_tool(["at", str(legacy_journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertIn("изменено ['stream']", old)
        self.assertNotIn("причина", old)

    def test_the_stage_set_and_the_look_fingerprint_are_shown_with_the_params_in_effect(self) -> None:
        builder = DenoiseJournalBuilder()
        stages = ["levels", "white_balance", "tone", "oetf"]
        builder.params(5, ["stream"], stages=stages, look_fingerprint="00abcdef01234567")
        builder.params(20, ["stages"], stages=["levels", "white_balance", "oetf"], look_fingerprint="00abcdef01234567")
        before = at_json(self, builder, 10)["processing"]["params"]
        self.assertEqual((before["stages"], before["look_fingerprint"]), (stages, "00abcdef01234567"))
        after = at_json(self, builder, 25)["processing"]["params"]
        self.assertEqual((after["changed"], after["stages"]), (["stages"], ["levels", "white_balance", "oetf"]), "в силе последняя запись, смена набора видна")
        journal = self.write(builder)
        _, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(25) / 1e6:.6f}"])
        self.assertIn("изменено ['stages']", out)
        self.assertIn("stages=['levels', 'white_balance', 'oetf']", out)
        self.assertIn("look_fingerprint=00abcdef01234567", out)

    def test_a_frame_before_any_params_says_so(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.params(30, ["white"])
        journal = self.write(builder)
        _, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(5) / 1e6:.6f}"])
        self.assertIn("processing_params: до этого кадра параметров в журнале нет", out)

    def test_processing_layer_off_is_reported_and_prints_no_facts(self) -> None:
        builder = DenoiseJournalBuilder(layers=("denoise",))
        builder.params(5, ["white"])
        section = at_json(self, builder, 10)["processing"]
        self.assertFalse(section["layer_enabled"])
        self.assertIsNone(section["params"])


def full_scenario() -> DenoiseJournalBuilder:
    """Журнал с известными счётчиками: 4 сброса процессора, 1 видеокарты, перевязки, перенос сетки, зум, параметры."""
    builder = DenoiseJournalBuilder()
    builder.cpu_restart(0, "first_frame")
    builder.gpu_reset(20)
    builder.cpu_restart(22, "motion_unavailable", **ANCHOR_ECHO)
    builder.cpu_restart(30, "motion_unreliable", expected_error_px=4.0, tolerance_px=2.0)
    builder.cpu_restart(40, "no_noise_model", no_model="profile_absent")
    builder.frame(12, fold={"alignment": "motion", "skipped_frames": 0, "grid_carry": True, "soft_rebase": False, "keyframe_promoted": False})
    builder.align(15, soft_rebase=True)
    builder.align(16, promoted_keyframe=True)
    builder.align(17, model="translation")
    builder.align(18, status="fallback_gyro", model="translation")  # перенос по гироскопу — не откат изображения: в translation_fallbacks не входит
    builder.zoom_changed(25)
    builder.params(5, ["white"])
    builder.params(35, ["levels"])
    builder.action(builder.frame_t(0), "record_start", boundary_ns=builder.frame_t(0))
    builder.action(builder.frame_t(35) + 1_000_000, "record_stop", boundary_ns=builder.frame_t(35))
    return builder


EXPECTED_WHOLE = {
    "frames_folded": 56, "frames_restarted": 4, "frames_grid_carried": 1, "frames_motion_unavailable": 2, "frames_bypassed_no_noise": 1,
    "gpu_fallback_resets": 1, "soft_rebases": 1, "keyframe_promotions": 1, "translation_fallbacks": 1, "zoom_plan_switches": 1, "params_resolved": 2,
}


class SummaryCountersTests(DenoiseToolMixin, base.JournalTestCase):
    def test_counters_match_the_old_diagnostics_names_for_the_whole_journal_and_the_recording_window(self) -> None:
        summary = self.tool_json(full_scenario(), "summary")["denoise"]
        self.assertEqual(summary["counters"]["whole_journal"], EXPECTED_WHOLE)
        window = summary["counters"]["recording_window"]
        self.assertEqual((window["frames_restarted"], window["params_resolved"]), (3, 2), "сброс кадра 40 — после record_stop")
        whole_part, window_part = summary["breakdown"]["whole_journal"], summary["breakdown"]["recording_window"]
        self.assertEqual(whole_part["restart_reasons"], {"first_frame": 1, "motion_unavailable": 1, "motion_unreliable": 1, "no_noise_model": 1})
        self.assertEqual(window_part["restart_reasons"], {"first_frame": 1, "motion_unavailable": 1, "motion_unreliable": 1}, "сброс кадра 40 — после record_stop")
        self.assertEqual(whole_part["align_status"], {"applied_image_fit": 58, "fallback_gyro": 1, "fallback_reset": 1})
        self.assertEqual(window_part["outcomes"], {"folded": 33, "restarted": 3})
        self.assertEqual(summary["base_events"], {"denoise_reset": 4, "denoise_gpu_reset": 1})
        self.assertIsNone(summary["reconciliation"])
        kinds = summary["counts"]
        self.assertEqual((kinds["denoise_frame"], kinds["denoise_align"], kinds["zoom_plan"], kinds["processing_params"], kinds["zoom_plan_changed"]), (60, 60, 60, 2, 1))
        self.assertEqual(self.tool_json(full_scenario(), "summary")["unknown_kinds"], {}, "все новые виды записей известны инструменту")

    def test_prehistory_resets_are_in_the_whole_journal_but_not_in_the_recording_window(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        builder.action(builder.frame_t(0), "record_start", boundary_ns=builder.frame_t(0))
        for number in range(2):  # шумодав взводится дважды ещё до нажатия «Запись»
            moment = base.BOOT_BASE_NS - 900_000_000 + number * 10_000_000
            builder.permanent.append({"k": "denoise_frame", "t": moment, "seq": 50 + number, "sensor_ns": moment - 5_000_000, "outcome": "restarted",
                                      "restart": {"reason": "first_frame"}, "history": {"frames_held": 0, "limit": 16}})
        breakdown = self.tool_json(builder, "summary")["denoise"]["breakdown"]
        self.assertEqual(breakdown["whole_journal"]["restart_reasons"], {"first_frame": 3})
        self.assertEqual(breakdown["recording_window"]["restart_reasons"], {"first_frame": 1})

    def test_text_summary_has_counters_and_stays_short(self) -> None:
        journal = self.write(full_scenario())
        code, out, _ = base.run_tool(["summary", str(journal)])
        self.assertEqual(code, 0)
        self.assertIn("Слой Denoise & Motion: включён", out)
        self.assertIn("frames_restarted=4", out)
        self.assertIn("gpu_fallback_resets=1", out)
        self.assertLess(len(out.splitlines()), 30)

    def test_layer_off_without_resets_is_one_line_and_the_summary_stays_short(self) -> None:
        journal = self.write(DenoiseJournalBuilder(layers=()))
        code, out, _ = base.run_tool(["summary", str(journal)])
        self.assertEqual(code, 0)
        self.assertEqual(sum(1 for line in out.splitlines() if "Denoise & Motion" in line), 1)
        self.assertLess(len(out.splitlines()), 20)

    def test_layer_off_counts_only_what_base_events_can_prove(self) -> None:
        builder = DenoiseJournalBuilder(layers=())
        builder.cpu_restart(10, "motion_unavailable")
        builder.gpu_reset(20)
        counters = self.tool_json(builder, "summary")["denoise"]["counters"]["whole_journal"]
        self.assertEqual((counters["frames_restarted"], counters["gpu_fallback_resets"], counters["frames_motion_unavailable"]), (1, 1, 1))
        for name in ("frames_folded", "frames_grid_carried", "soft_rebases", "keyframe_promotions", "translation_fallbacks", "zoom_plan_switches", "params_resolved"):
            self.assertIsNone(counters[name], f"{name}: без слоя счётчик не определён, а не «0»")


class ReconciliationTests(DenoiseToolMixin, base.JournalTestCase):
    def video_budget(self, builder: DenoiseJournalBuilder, *, age_ms: float | None = 0, before: dict | None = None, at_stop: dict | None = None,
                     **changes) -> Path:
        """Отчёт video-budget, где ``delta_until_stop`` — точные числа журнала за ``(before, at_stop]``; ``changes`` портит раздел.

        ``age_ms`` — ``counters_max_age_ms`` раздела (0 — как у стенда ПК; ``None`` — поля нет); ``before``/``at_stop`` — поля поверх снимка."""
        delta = {**EXPECTED_WHOLE, "frames_folded": 46}  # кадры 0..49 окна: 4 сброса из 50 дают 46 сложенных (весь журнал — 56)
        delta.update(changes.pop("delta", {}))
        zero = {name: 0 for name in delta}
        section = {
            "presence": "active", "before": {"boottime_ns": builder.frame_t(0) - 1, "zoom_plan_present": True, **zero, **(before or {})},
            "at_stop": {"boottime_ns": builder.frame_t(50) - 1, "zoom_plan_present": True, **delta, **(at_stop or {})},
            "after": {"boottime_ns": builder.frame_t(55), "zoom_plan_present": True, **delta},
            "delta": delta, "delta_until_stop": delta, "counters_restarted": False, **changes,
        }
        if age_ms is not None:
            section["counters_max_age_ms"] = age_ms
        path = self.directory / "report.json"
        path.write_text(json.dumps({"scenario": "video-budget", "denoiser": section}), encoding="utf-8")
        return path

    def summary_with(self, builder: DenoiseJournalBuilder, report: Path, *, footer: bool = True) -> dict:
        journal = builder.write(self.directory / "VID_test.journal.jsonl", footer=footer)
        code, out, err = base.run_tool(["summary", str(journal), "--video-budget", str(report), "--json"])
        self.assertEqual(code, 0, err + out)
        return json.loads(out)["denoise"]["reconciliation"]

    @staticmethod
    def by_name(result: dict) -> dict[str, dict]:
        return {entry["counter"]: entry for entry in result["counters"]}

    def test_a_stage_set_only_params_record_is_not_a_resolve_and_does_not_break_the_params_resolved_match(self) -> None:
        builder = full_scenario()
        builder.params(20, ["stages"], stages=["levels", "oetf"])  # смена набора стадий: параметры не пересчитывались
        ok = self.summary_with(builder, self.video_budget(builder))
        params_counter = self.by_name(ok)["params_resolved"]
        self.assertEqual((params_counter["journal"], params_counter["report"], params_counter["ok"]), (2, 2, True), "два пересчёта, как и в отчёте")
        self.assertEqual(ok["verdict"], "ok")
        # Контроль: запись с пересчётом входа (не одна смена набора) считается.
        resolving = full_scenario()
        resolving.params(20, ["stages", "look"], stages=["levels", "oetf"])
        counted = self.by_name(self.summary_with(resolving, self.video_budget(resolving, delta={"params_resolved": 3})))["params_resolved"]
        self.assertEqual((counted["journal"], counted["ok"]), (3, True))

    def test_params_resolved_counts_exactly_the_records_whose_cause_is_resolved(self) -> None:
        # Журнал с причинами (пакет F3): считается только `resolved`; смена набора и оба повтора камеры (новый файл журнала,
        # включение слоя) счётчик `params_resolved` не двигают, даже с пустым `changed` (по запасному правилу такая запись считалась бы).
        builder = full_scenario()
        for record in builder.permanent:
            if record.get("k") == "processing_params":
                record["cause"] = "resolved"
        builder.params(20, ["stages"], cause="stages_changed", stages=["levels", "oetf"])
        builder.params(21, [], cause="journal_file_start", stages=["levels", "oetf"])
        builder.params(22, [], cause="layer_enabled", stages=["levels", "oetf"])
        ok = self.summary_with(builder, self.video_budget(builder))
        counter = self.by_name(ok)["params_resolved"]
        self.assertEqual((counter["journal"], counter["report"], counter["ok"]), (2, 2, True), "два пересчёта; пять записей в журнале")
        # Контроль от обратного: пересчёт с причиной `resolved` считается, даже если `changed` перечисляет только набор стадий и ещё вход.
        resolving = full_scenario()
        for record in resolving.permanent:
            if record.get("k") == "processing_params":
                record["cause"] = "resolved"
        resolving.params(20, ["stages", "look"], cause="resolved", stages=["levels", "oetf"])
        counted = self.by_name(self.summary_with(resolving, self.video_budget(resolving, delta={"params_resolved": 3})))["params_resolved"]
        self.assertEqual((counted["journal"], counted["ok"]), (3, True))
        # И повтор, принятый за пересчёт (журнал считает лишнее), был бы расхождением.
        miscounted = self.summary_with(builder, self.video_budget(builder, delta={"params_resolved": 3}))
        self.assertEqual(self.by_name(miscounted)["params_resolved"]["ok"], False)

    def test_matching_counters_reconcile_and_every_real_difference_is_named_without_a_tolerance(self) -> None:
        builder = full_scenario()
        ok = self.summary_with(builder, self.video_budget(builder))
        self.assertEqual(ok["verdict"], "ok")
        counters = self.by_name(ok)
        self.assertEqual((counters["frames_restarted"]["journal"], counters["frames_restarted"]["report"], counters["frames_restarted"]["difference"]), (4, 4, 0))
        self.assertEqual(counters["gpu_fallback_resets"]["journal"], 1)
        # Редкие события не прощаются «допуском»: 2 против 0 / 3 против 1 — расхождение, при свежих показаниях (возраст 0) тем более.
        rare = self.summary_with(builder, self.video_budget(builder, delta={"gpu_fallback_resets": 3, "soft_rebases": 0}))
        self.assertEqual(rare["verdict"], "mismatch")
        by_name = self.by_name(rare)
        self.assertEqual((by_name["gpu_fallback_resets"]["ok"], by_name["gpu_fallback_resets"]["difference"]), (False, 1 - 3))
        self.assertEqual((by_name["soft_rebases"]["ok"], by_name["soft_rebases"]["difference"]), (False, 1))
        self.assertTrue(by_name["frames_restarted"]["ok"], "вердикт ставят расходящиеся счётчики, остальные сошлись")
        off_by_one = self.summary_with(builder, self.video_budget(builder, delta={"frames_folded": 45}))
        self.assertEqual(off_by_one["verdict"], "mismatch", "на свежих показаниях разность в один кадр — уже расхождение")

    def test_the_age_of_the_readings_widens_the_bounds_both_ways_and_only_by_that_much(self) -> None:
        builder = full_scenario()  # сбросы процессора на кадрах 0, 22, 30, 40; at_stop = кадр 50, возраст 250 мс ≈ 15 кадров (до кадра 35)
        window_report = lambda restarted, age=250: self.summary_with(builder, self.video_budget(builder, age_ms=age, delta={"frames_restarted": restarted}))  # noqa: E731
        bounds = self.by_name(window_report(4))["frames_restarted"]
        self.assertEqual((bounds["journal_min"], bounds["journal_max"]), (3, 4), "сброс кадра 40 мог не успеть в показание at_stop")
        self.assertEqual([window_report(count)["verdict"] for count in (2, 3, 4, 5)], ["mismatch", "ok", "ok", "mismatch"])
        self.assertEqual(window_report(3, age=0)["verdict"], "mismatch", "тот же отчёт при свежих показаниях (возраст 0) — расхождение")
        # Нет поля counters_max_age_ms — берётся порог по умолчанию (250 мс), и это видно в результате.
        threshold = self.summary_with(builder, self.video_budget(builder, age_ms=None, delta={"frames_restarted": 3}))
        self.assertEqual((threshold["verdict"], threshold["counters_max_age_source"], threshold["counters_max_age_ms"]), ("ok", "threshold", 250.0))
        declared = window_report(3)
        self.assertEqual(declared["counters_max_age_source"], "report")

    def test_zoom_switches_are_counted_ahead_of_the_emitted_event_by_the_look_ahead_lead(self) -> None:
        builder = full_scenario()
        builder.permanent = [record for record in builder.permanent if record.get("k") != "zoom_plan_changed"]
        builder.zoom_changed(5)  # через 83 мс после снимка before: селектор мог насчитать его ДО снимка (упреждение 400 мс)
        results = {count: self.summary_with(builder, self.video_budget(builder, delta={"zoom_plan_switches": count})) for count in (0, 1, 2)}
        zoom = {count: self.by_name(result)["zoom_plan_switches"] for count, result in results.items()}
        self.assertEqual((zoom[1]["journal_min"], zoom[1]["journal_max"]), (0, 1))
        self.assertEqual([zoom[count]["ok"] for count in (0, 1, 2)], [True, True, False])
        # Остальные счётчики запас упреждения не получают.
        self.assertEqual(self.by_name(results[1])["params_resolved"]["journal_min"], 2)

    def test_no_verdict_when_the_journal_does_not_cover_the_window(self) -> None:
        builder = full_scenario()
        # Показание before снято за 5 с до начала журнала, предыстория — 2 с: слева у журнала дыра.
        early = self.summary_with(builder, self.video_budget(builder, before={"boottime_ns": builder.header["started_ns"] - 5_000_000_000}))
        self.assertEqual((early["verdict"], early["counters"]), ("not_compared", []))
        self.assertTrue(any("начинается" in reason for reason in early["reasons"]), early["reasons"])
        # Возраст показаний тоже входит в окно: before ровно на границе предыстории годится при возрасте 0, но не при 250 мс.
        edge = {"boottime_ns": builder.header["started_ns"] - 2_000_000_000}
        self.assertEqual(self.summary_with(builder, self.video_budget(builder, age_ms=0, before=edge))["verdict"], "ok", "покрыто: сверка идёт")
        self.assertEqual(self.summary_with(builder, self.video_budget(builder, age_ms=250, before=edge))["verdict"], "not_compared")
        # Журнал оборван до at_stop (нет итога, последние записи кончаются раньше).
        short = full_scenario()
        short.records = [record for record in short.records if record["t"] < short.frame_t(40)]
        short.permanent = [record for record in short.permanent if record["t"] < short.frame_t(40)]
        torn = self.summary_with(short, self.video_budget(short), footer=False)
        self.assertEqual(torn["verdict"], "not_compared")
        self.assertTrue(any("кончается" in reason for reason in torn["reasons"]), torn["reasons"])

    def test_a_lost_lane_blocks_only_the_counters_it_carries(self) -> None:
        builder = full_scenario()
        builder.event(builder.frame_t(30), "journal_records_lost", lane="processing", count=3)
        processing = self.summary_with(builder, self.video_budget(builder))
        self.assertEqual(processing["verdict"], "not_compared")
        self.assertTrue(all("потеряла 3 записей" in entry["reason"] for entry in processing["counters"]), processing["counters"])
        # Потеря основной очереди (поле lane не пишется): события основы неполны, а записи слоёв шумодава целы.
        main = full_scenario()
        main.event(main.frame_t(30), "journal_records_lost", count=2)
        result = self.summary_with(main, self.video_budget(main))
        by_name = self.by_name(result)
        self.assertEqual(result["verdict"], "ok")
        self.assertEqual([name for name, entry in by_name.items() if entry["ok"] is None],
                         ["frames_restarted", "frames_motion_unavailable", "frames_bypassed_no_noise", "gpu_fallback_resets"])
        self.assertIn("основная очередь", by_name["frames_restarted"]["reason"])
        self.assertTrue(by_name["frames_folded"]["ok"] and by_name["soft_rebases"]["ok"] and by_name["zoom_plan_switches"]["ok"])
        other = full_scenario()
        other.event(other.frame_t(30), "journal_records_lost", lane="stabilization", count=9)
        self.assertEqual(self.summary_with(other, self.video_budget(other))["verdict"], "ok", "чужая полоса сверку не портит")

    def test_a_restart_is_applied_only_to_the_counters_it_concerns(self) -> None:
        builder = full_scenario()
        # Шумодав пересоздан внутри окна: его счётчики на at_stop меньше, чем на before; параметры и зум — нет.
        denoiser_before = {name: 90 for name in EXPECTED_WHOLE if name not in ("zoom_plan_switches", "params_resolved")}
        result = self.summary_with(builder, self.video_budget(builder, before=denoiser_before, counters_restarted=True))
        by_name = self.by_name(result)
        restarted = [name for name, entry in by_name.items() if entry["ok"] is None]
        self.assertEqual(sorted(restarted), sorted(set(EXPECTED_WHOLE) - {"zoom_plan_switches", "params_resolved"}))
        self.assertIn("перезапускался", by_name["frames_folded"]["reason"])
        self.assertEqual((by_name["params_resolved"]["ok"], by_name["zoom_plan_switches"]["ok"]), (True, True))
        self.assertEqual(result["verdict"], "ok")
        # Перезапуск уже ПОСЛЕ остановки (виден только в after) разность до остановки не портит.
        late = self.video_budget(builder, counters_restarted=True)
        report = json.loads(late.read_text())
        report["denoiser"]["after"]["frames_folded"] = 3
        late.write_text(json.dumps(report), encoding="utf-8")
        self.assertEqual(self.summary_with(builder, late)["verdict"], "ok")
        # Флаг есть, а какие счётчики перезапускались, по снимкам не видно — судить нечем.
        blind = self.summary_with(builder, self.video_budget(builder, counters_restarted=True))
        self.assertEqual((blind["verdict"], blind["counters"]), ("not_compared", []))
        self.assertTrue(any("не видно" in reason for reason in blind["reasons"]))

    def test_without_a_denoiser_the_params_and_zoom_counters_are_still_compared(self) -> None:
        builder = full_scenario()
        result = self.summary_with(builder, self.video_budget(builder, presence="no_denoiser"))
        by_name = self.by_name(result)
        self.assertEqual(result["verdict"], "ok")
        self.assertEqual((by_name["params_resolved"]["ok"], by_name["zoom_plan_switches"]["ok"]), (True, True))
        self.assertTrue(all(entry["ok"] is None and "шумодава в сценарии не было" in entry["reason"]
                            for name, entry in by_name.items() if name not in ("params_resolved", "zoom_plan_switches")))
        wrong = self.summary_with(builder, self.video_budget(builder, presence="no_denoiser", delta={"params_resolved": 9}))
        self.assertEqual(wrong["verdict"], "mismatch", "параметры от шумодава не зависят: расхождение видно и без него")

    def test_absent_probe_and_absent_values_are_not_compared_and_nothing_compared_is_not_an_ok(self) -> None:
        builder = full_scenario()
        probe = self.summary_with(builder, self.video_budget(builder, at_stop={"zoom_plan_present": False}, delta={"zoom_plan_switches": 0}))
        zoom = self.by_name(probe)["zoom_plan_switches"]
        self.assertEqual((zoom["ok"], probe["verdict"]), (None, "ok"))
        self.assertIn("zoom_plan_present=false", zoom["reason"])
        nulled = self.video_budget(builder)
        report = json.loads(nulled.read_text())
        report["denoiser"]["at_stop"]["params_resolved"] = None
        del report["denoiser"]["before"]["soft_rebases"]
        nulled.write_text(json.dumps(report), encoding="utf-8")
        result = self.summary_with(builder, nulled)
        by_name = self.by_name(result)
        self.assertEqual((by_name["params_resolved"]["ok"], by_name["soft_rebases"]["ok"]), (None, None))
        self.assertEqual(result["verdict"], "ok", "остальное сверено")
        # Всё, что можно было сверить, отказано — общий вердикт не «ok».
        nothing = self.summary_with(builder, self.video_budget(builder, presence="no_denoiser", at_stop={"zoom_plan_present": False}, delta={"params_resolved": 2},
                                                               before={"params_resolved": None}))
        self.assertEqual(nothing["verdict"], "not_compared")
        self.assertTrue(any("ни один счётчик не сверен" in reason for reason in nothing["reasons"]))

    def test_counter_of_a_disabled_layer_is_marked_not_comparable(self) -> None:
        builder = DenoiseJournalBuilder(layers=("denoise",))  # processing_zoom выключен: zoom/params сверить нечем
        builder.cpu_restart(10, "motion_unavailable")
        result = self.summary_with(builder, self.video_budget(builder, delta={"zoom_plan_switches": 1, "params_resolved": 2, "frames_restarted": 1}))
        by_name = self.by_name(result)
        self.assertIsNone(by_name["zoom_plan_switches"]["ok"])
        self.assertIn("слой журнала", by_name["zoom_plan_switches"]["reason"])

    def test_text_lines_show_each_counter_the_bounds_and_the_verdict(self) -> None:
        builder = full_scenario()
        journal = self.write(builder)
        report = self.video_budget(builder, age_ms=250, delta={"frames_restarted": 9})
        code, out, _ = base.run_tool(["summary", str(journal), "--video-budget", str(report)])
        self.assertEqual(code, 0)
        self.assertIn("сверка с video-budget.denoiser", out)
        self.assertIn("возраст показаний ≤ 250 мс (из отчёта)", out)
        self.assertIn("frames_restarted: журнал 3..4 против отчёта 9 (разность -5) — РАСХОДИТСЯ", out)

    def test_report_without_a_denoiser_section_or_not_json_is_a_readable_error(self) -> None:
        journal = self.write(DenoiseJournalBuilder())
        empty = self.directory / "empty.json"
        empty.write_text(json.dumps({"stabilizer": {}}), encoding="utf-8")
        code, _, err = base.run_tool(["summary", str(journal), "--video-budget", str(empty)])
        self.assertEqual(code, 2)
        self.assertIn("нет раздела denoiser", err)
        broken = self.directory / "broken.json"
        broken.write_text("{not json", encoding="utf-8")
        self.assertEqual(base.run_tool(["summary", str(journal), "--video-budget", str(broken)])[0], 2)
        nested = self.directory / "nested.json"
        nested.write_text(json.dumps({"report": {"video_budget": {"denoiser": {"presence": "active"}}}}), encoding="utf-8")
        code, out, _ = base.run_tool(["summary", str(journal), "--video-budget", str(nested), "--json"])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)["denoise"]["reconciliation"]["verdict"], "not_compared", "раздел найден во вложенном объекте; нет снимков — вердикта нет")


if __name__ == "__main__":
    unittest.main()
