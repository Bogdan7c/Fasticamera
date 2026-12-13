"""Тесты команды ``denoise``: склейка двух правд шумодава (E35), частота сбросов, история, совмещение, связи с событиями.

Журналы строит ``DenoiseJournalBuilder`` с известными числами; сбой подкладывается одним вызовом, а тест проверяет то, что
печатает инструмент: РЕАЛЬНЫЙ кадр сброса, задержку эха, причины, частоту и объяснение сброса.
"""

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


def episode_of(report: dict, seq: int) -> dict:
    found = [entry for entry in report["resets"]["list"] if entry["seq"] == seq]
    assert len(found) == 1, f"ожидался один эпизод на seq={seq}, есть {[e['seq'] for e in report['resets']['list']]}"
    return found[0]


class TwoTruthsJoinTests(DenoiseToolMixin, base.JournalTestCase):
    def test_gpu_reset_and_its_cpu_echo_are_one_episode_at_the_gpu_frame(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        builder.gpu_reset(20, usable_tiles=3, inlier_tiles=1, required_inliers=6)
        builder.cpu_restart(23, "motion_unavailable", **ANCHOR_ECHO)  # процессор узнал через 3 кадра и записал своё «нет движения»
        report = self.tool_json(builder, "denoise")
        episode = episode_of(report, seq_of(20))
        self.assertEqual(episode["kind"], "gpu_echoed")
        self.assertEqual(episode["reason"], "gpu_fallback_reset")
        self.assertEqual(episode["delay_frames"], 3)
        self.assertEqual(episode["cpu"]["seq"], seq_of(23), "эхо процессора — отдельная запись на кадре N+3")
        self.assertEqual(episode["join_basis"], "anchor_missing")
        self.assertEqual((episode["gpu"]["usable_tiles"], episode["gpu"]["inlier_tiles"], episode["gpu"]["required_inliers"]), (3, 1, 6))
        self.assertEqual(episode["gpu"]["source"], "both", "запись совмещения и событие основы — один сброс, не два")
        self.assertEqual([e["seq"] for e in report["resets"]["list"]], [seq_of(0), seq_of(20)], "на кадре эха отдельного сброса нет")
        self.assertEqual(report["resets"]["counted"], 1, "первый кадр цепочки в частоту не входит; GPU+эхо — один сброс")
        self.assertEqual(report["resets"]["by_kind"], {"cpu": 1, "gpu_echoed": 1})

    def test_the_join_follows_frame_keys_not_file_order(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20)
        builder.cpu_restart(21, "motion_unavailable", **ANCHOR_ECHO)
        builder.align(20, t=builder.frame_t(40))  # вердикт видеокарты записан в файле намного ПОЗЖЕ эха процессора
        builder.event(builder.frame_t(40) + 1, "unrelated_marker")
        report = self.tool_json(builder, "denoise")
        episode = episode_of(report, seq_of(20))
        self.assertEqual((episode["kind"], episode["delay_frames"]), ("gpu_echoed", 1))

    def test_reset_from_base_events_alone_joins_by_the_stand_in_reason(self) -> None:
        builder = DenoiseJournalBuilder(layers=())  # слой выключен: покадровых записей нет, остались события основы
        builder.cpu_restart(0, "first_frame")
        builder.gpu_reset(20)
        builder.cpu_restart(22, "motion_unavailable")  # у base-события нет anchor_missing — только причина-заменитель
        report = self.tool_json(builder, "denoise")
        self.assertFalse(report["layer_enabled"])
        self.assertTrue(any("выключен" in note for note in report["notes"]))
        episode = episode_of(report, seq_of(20))
        self.assertEqual((episode["kind"], episode["delay_frames"], episode["join_basis"]), ("gpu_echoed", 2, "motion_unavailable_stand_in"))
        self.assertEqual(episode["gpu"]["source"], "base_event")
        self.assertTrue(any("записи кадра процессора нет" in note for note in episode["notes"]))
        self.assertEqual(report["frames"], 0)
        self.assertEqual(report["alignment"]["records"], 0, "слой выключен: вердиктов совмещения в записях кадров нет")

    def test_a_genuine_motion_refusal_after_a_gpu_reset_is_its_own_episode_not_an_echo(self) -> None:
        # Запись кадра есть, anchor_missing в ней нет: сборка сама пишет, почему опоры нет, — и тут молчит, значит опора была,
        # а движение отказало по-настоящему (too_large). Слабая склейка по «нет движения» тут запрещена.
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(10)
        builder.cpu_restart(12, "motion_unavailable", motion="too_large")
        report = self.tool_json(builder, "denoise")
        self.assertEqual((episode_of(report, seq_of(10))["kind"], episode_of(report, seq_of(12))["kind"]), ("gpu_unechoed", "cpu"))
        self.assertEqual(episode_of(report, seq_of(12))["cpu"]["motion"], "too_large")
        self.assertEqual(len(report["resets"]["list"]), 2)

    def test_the_weak_join_is_for_a_lone_base_event_only(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(10)
        builder.cpu_restart(12, "motion_unavailable")
        builder.without_frame_record.add(12)  # запись кадра потеряна полосой: остался лишь base-сброс без anchor_missing и без motion
        report = self.tool_json(builder, "denoise")
        episode = episode_of(report, seq_of(10))
        self.assertEqual((episode["kind"], episode["join_basis"], episode["delay_frames"]), ("gpu_echoed", "motion_unavailable_stand_in", 2))
        self.assertTrue(any("записи кадра процессора нет" in note for note in episode["notes"]))

    def test_unmatched_sides_are_reported_not_hidden(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(10)  # эха нет в пределах задержки
        builder.cpu_restart(30, "motion_unavailable", **ANCHOR_ECHO)
        builder.without_align_record.add(30)  # записи видеокарты у эха нет вовсе
        builder.gpu_reset(40)
        builder.cpu_restart(52, "motion_unavailable")  # слабое «нет движения» дальше предела 6 кадров — самостоятельный сброс
        report = self.tool_json(builder, "denoise")
        self.assertEqual(episode_of(report, seq_of(10))["kind"], "gpu_unechoed")
        orphan = episode_of(report, seq_of(30))
        self.assertEqual(orphan["kind"], "echo_orphan")
        self.assertTrue(any("записи видеокарты" in note for note in orphan["notes"]))
        self.assertEqual(episode_of(report, seq_of(40))["kind"], "gpu_unechoed")
        self.assertEqual(episode_of(report, seq_of(52))["kind"], "cpu")

    def test_one_cpu_restart_is_claimed_by_the_nearest_gpu_reset_only(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(10)
        builder.gpu_reset(12)
        builder.cpu_restart(14, "motion_unavailable", **ANCHOR_ECHO)
        report = self.tool_json(builder, "denoise")
        self.assertEqual(episode_of(report, seq_of(12))["delay_frames"], 2)
        self.assertEqual(episode_of(report, seq_of(10))["kind"], "gpu_unechoed")


class PipelineFollowUpTests(DenoiseToolMixin, base.JournalTestCase):
    """Слотов совмещения три: после настоящего сброса слоты в полёте отвечают «сброс» с нулями (гонка конвейера). Это тот же сброс."""

    def test_a_follow_up_verdict_belongs_to_the_real_reset_and_the_echo_still_joins_it(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20, usable_tiles=0, inlier_tiles=0, required_inliers=12)
        builder.gpu_follow_up(21)
        builder.cpu_restart(22, "motion_unavailable", **ANCHOR_ECHO)  # эхо процессора приходит ПОСЛЕ хвоста
        report = self.tool_json(builder, "denoise")
        self.assertEqual([entry["seq"] for entry in report["resets"]["list"]], [seq_of(20)], "хвост на кадре 21 отдельным сбросом не стал")
        episode = episode_of(report, seq_of(20))
        self.assertEqual((episode["kind"], episode["delay_frames"]), ("gpu_echoed", 2))
        self.assertEqual(episode["pipeline_follow_ups"], [seq_of(21)])
        self.assertEqual(report["resets"]["counted"], 1)

    def test_text_names_the_follow_up_verdicts(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20, usable_tiles=0, inlier_tiles=0, required_inliers=12)
        builder.gpu_follow_up(21)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["denoise", str(journal)])
        self.assertEqual(code, 0)
        self.assertIn(f"хвост гонки конвейера: ещё вердикты «сброс» на кадрах {seq_of(21)}", out)

    def test_a_follow_up_without_a_real_reset_nearby_stays_an_episode_of_its_own(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_follow_up(30)  # настоящий сброс потерян или запись началась посреди гонки: прятать хвост нельзя
        builder.gpu_reset(10, usable_tiles=0, inlier_tiles=0, required_inliers=12)  # дальше окна склейки
        report = self.tool_json(builder, "denoise")
        self.assertEqual([entry["seq"] for entry in report["resets"]["list"]], [seq_of(10), seq_of(30)])
        self.assertEqual(episode_of(report, seq_of(30))["pipeline_follow_ups"], [])

    def test_the_old_counters_still_count_every_verdict_so_the_reconciliation_keeps_matching(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20, usable_tiles=0, inlier_tiles=0, required_inliers=12)
        builder.gpu_follow_up(21)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["summary", str(journal), "--json"])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)["denoise"]["counters"]["whole_journal"]["gpu_fallback_resets"], 2, "счётчик телефона считает и хвосты")


class FrequencyAndHistoryTests(DenoiseToolMixin, base.JournalTestCase):
    def test_reset_every_five_frames_gives_the_expected_frequency(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        for index in range(5, 60, 5):
            builder.cpu_restart(index, "motion_unavailable")
        report = self.tool_json(builder, "denoise")
        resets = report["resets"]
        self.assertEqual((resets["episodes"], resets["counted"]), (12, 11))
        self.assertEqual(resets["per_second_peak"], 11)
        self.assertAlmostEqual(resets["per_second_mean"], 11 / (59 * base.FRAME_PERIOD_NS / 1e9), places=6)
        self.assertEqual(resets["by_reason"], {"motion_unavailable": 11, "first_frame": 1})

    def test_short_history_frames_are_ranged_by_frames_held(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(0, "first_frame")
        builder.cpu_restart(30, "requested", cause="lens_changed")
        report = self.tool_json(builder, "denoise", "--min-history", "4")
        history = report["history"]
        # frames_held: 0,1,2,3 после каждого сброса — по 4 коротких кадра у двух сбросов
        self.assertEqual(history["short_frames"], 8)
        self.assertEqual(history["short_ranges"], [{"seq_from": seq_of(0), "seq_to": seq_of(3), "frames": 4}, {"seq_from": seq_of(30), "seq_to": seq_of(33), "frames": 4}])
        self.assertEqual(history["frames_held_min"], 0)
        default = self.tool_json(builder, "denoise")["history"]  # умолчание — denoise_short_history_frames = 8
        self.assertEqual((default["min_history"], default["short_frames"]), (8, 16))

    def test_readout_zone_n_eff_catches_one_short_zone_that_the_frame_mean_hides(self) -> None:
        builder = DenoiseJournalBuilder()
        area = 784  # ячеек в зоне: 28x28
        for index in range(builder.frame_count):
            zone_means = [10.0, 10.0, 10.0, 1.5 if 10 <= index <= 12 else 10.0]  # «человек» в одной зоне из четырёх
            sums = [round(2 * area * mean) for mean in zone_means]
            builder.summary(index, "denoise_readout", {"n_eff_q2_sum": sums, "n_lt3_cells": [0, 0, 0, area if zone_means[3] < 3 else 0]}, variant="temporal_only")
        report = self.tool_json(builder, "denoise", "--min-history", "5")
        readout = report["history"]["readout"]
        self.assertEqual(readout["frames_with_summary"], 60)
        self.assertEqual(readout["short_ranges"], [{"seq_from": seq_of(10), "seq_to": seq_of(12), "frames": 3}])
        self.assertEqual(readout["short_zones_total"], 3)
        self.assertAlmostEqual(readout["min_zone_mean_n_eff"], 1.5, places=3)
        self.assertEqual(readout["frame_mean_short_frames"], 0, "средняя по кадру (7,9) выше порога 5 и ничего не показала бы")
        self.assertAlmostEqual(readout["mean_n_eff_median"], 10.0)

    def test_the_readout_view_clamps_the_threshold_to_the_history_limit_like_the_frame_view(self) -> None:
        builder = DenoiseJournalBuilder()
        area = 784
        for index in range(builder.frame_count):
            builder.frame(index, history={"frames_held": 4, "limit": 4})  # память дошла до своего предела 4: короче уже некуда
            builder.summary(index, "denoise_readout", {"n_eff_q2_sum": [2 * area * 4] * 4, "n_lt3_cells": [0] * 4}, variant="temporal_only")
        history = self.tool_json(builder, "denoise")["history"]  # порог 8 больше предела 4: n_eff = 4 — норма
        self.assertEqual((history["short_frames"], history["readout"]["short_frames"]), (0, 0))
        self.assertEqual((history["readout"]["short_zones_total"], history["readout"]["frame_mean_short_frames"]), (0, 0))
        self.assertEqual(history["readout"]["frames_with_summary"], 60, "сводки прочитаны, просто короткими не названы")

    def test_history_limit_below_the_threshold_does_not_make_every_frame_short(self) -> None:
        builder = DenoiseJournalBuilder()
        for index in range(builder.frame_count):
            builder.frame(index, history={"frames_held": min(index, 4), "limit": 4})  # память копится только до 4 кадров — это её предел, не сбой
        history = self.tool_json(builder, "denoise")["history"]  # порог 8 больше предела 4
        self.assertEqual(history["short_frames"], 4, "короткие только кадры 0..3, пока память не дошла до предела")
        self.assertEqual(history["short_ranges"], [{"seq_from": seq_of(0), "seq_to": seq_of(3), "frames": 4}])


class LinksAndAlignmentTests(DenoiseToolMixin, base.JournalTestCase):
    def test_resets_are_linked_to_zoom_stream_lens_and_motion_and_explained(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(10, "motion_unavailable", motion="too_large")
        builder.zoom_changed(10, "wide", "sharp", switches=3)
        builder.cpu_restart(25, "motion_unavailable")
        builder.stream_changed(None, cause="stream_inactive", t_ns=builder.frame_t(25) + 20_000_000)  # без ключа кадра: связь только по времени
        builder.cpu_restart(35, "motion_unavailable")
        builder.action(builder.frame_t(35) - 30_000_000, "lens_switched", camera="1")
        builder.cpu_restart(50, "motion_unreliable", motion="blur", expected_error_px=4.5, tolerance_px=2.0)  # рядом ничего: сброс не объяснён
        builder.align(50, expected_error_px=4.5)
        report = self.tool_json(builder, "denoise")
        zoom = episode_of(report, seq_of(10))["links"]
        self.assertEqual([item["to"] for item in zoom["zoom_plan_changed"]], ["sharp"])
        self.assertEqual(zoom["explained_by"], ["zoom_plan_changed рядом"])
        self.assertEqual(len(episode_of(report, seq_of(25))["links"]["stream_change"]), 1)
        self.assertEqual(episode_of(report, seq_of(35))["links"]["lens_switched"][0]["camera"], "1")
        lonely = episode_of(report, seq_of(50))
        self.assertEqual(lonely["links"]["explained_by"], [])
        self.assertEqual(lonely["cpu"]["expected_error_px"], 4.5)
        self.assertEqual(lonely["links"]["motion"][-1]["expected_error_px"], 4.5, "движение: совмещение кадра сброса рядом с ним")
        self.assertEqual(report["resets"]["explained"], 3)

    def test_a_lens_switch_link_carries_the_camera_the_producer_writes(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(35, "motion_unavailable")
        builder.action(builder.frame_t(35) - 30_000_000, "lens_switched", camera="ultra_wide")
        link = episode_of(self.tool_json(builder, "denoise"), seq_of(35))["links"]["lens_switched"]
        self.assertEqual(link, [{"t": builder.frame_t(35) - 30_000_000, "seq": None, "camera": "ultra_wide"}])

    def test_a_camera_stream_inactive_action_explains_a_reset_next_to_it(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(35, "motion_unavailable")
        builder.action(builder.frame_t(35) - 30_000_000, "camera_stream_inactive")
        links = episode_of(self.tool_json(builder, "denoise"), seq_of(35))["links"]
        self.assertEqual(links["explained_by"], ["camera_stream_inactive рядом"])
        self.assertEqual(len(links["stream_inactive"]), 1)

    def test_alignment_status_distribution_and_per_tile_counts(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(10)
        builder.gpu_reset(30)
        builder.align(20, status="applied_image_fit", model="translation", soft_rebase=True)
        alignment = self.tool_json(builder, "denoise")["alignment"]
        self.assertEqual(alignment["records"], 60)
        self.assertEqual(alignment["status"], {"applied_image_fit": 58, "fallback_reset": 2})
        self.assertEqual(alignment["model"], {"affine": 57, "none": 2, "translation": 1})
        self.assertEqual(alignment["tile_status"], {"converged": 58 * 24 + 2 * 14, "not_converged": 20})
        self.assertEqual(alignment["tile_grids"], [[6, 4]])
        self.assertEqual(alignment["soft_rebases"], 1)

    def test_selection_by_seq_and_per_frame_rows(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(10, "motion_unavailable")
        builder.cpu_restart(40, "motion_unavailable")
        report = self.tool_json(builder, "denoise", "--seq-from", str(seq_of(35)), "--seq-to", str(seq_of(45)), "--per", "frame")
        self.assertEqual(report["frames"], 11)
        self.assertEqual([entry["seq"] for entry in report["resets"]["list"]], [seq_of(40)])
        self.assertEqual(len(report["rows"]), 11)
        row = next(row for row in report["rows"] if row["seq"] == seq_of(40))
        self.assertEqual((row["outcome"], row["restart_reason"], row["frames_held"], row["reset_episode"]), ("restarted", "motion_unavailable", 0, "cpu"))
        by_second = self.tool_json(builder, "denoise")["rows"]
        self.assertEqual([(row["label"], row["frames"], row["resets"]) for row in by_second], [("файл 0 с", 60, 2)])

    def test_selection_by_file_time_keeps_only_resets_of_frames_inside(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(10, "motion_unavailable")
        builder.cpu_restart(40, "motion_unavailable")
        report = self.tool_json(builder, "denoise", "--from", f"{base.file_pts_us(30) / 1e6:.6f}", "--to", f"{base.file_pts_us(50) / 1e6:.6f}")
        self.assertEqual((report["frames"], [entry["seq"] for entry in report["resets"]["list"]]), (21, [seq_of(40)]))

    def test_text_report_names_the_real_frame_the_echo_and_the_verdict(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.gpu_reset(20)
        builder.cpu_restart(22, "motion_unavailable", **ANCHOR_ECHO)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["denoise", str(journal)])
        self.assertEqual(code, 0)
        self.assertIn(f"seq={seq_of(20)} | gpu_echoed: причина gpu_fallback_reset", out)
        self.assertIn(f"эхо на процессоре: seq={seq_of(22)} через 2 кадров", out)
        self.assertIn("видеокарта: запасной сброс, плиток годных 3, согласных 1, нужно 6", out)
        self.assertIn("объяснён: НЕТ", out)


class LayerOffAndUsageTests(DenoiseToolMixin, base.JournalTestCase):
    def test_layer_off_without_events_says_so_and_has_nothing_to_report(self) -> None:
        journal = self.write(DenoiseJournalBuilder(layers=()))
        code, out, _ = base.run_tool(["denoise", str(journal)])
        self.assertEqual(code, 1)
        self.assertIn("слой denoise выключен", out)
        self.assertIn("нет ни кадров шумодава, ни сбросов", out)

    def test_bad_arguments_are_usage_errors(self) -> None:
        journal = self.write(DenoiseJournalBuilder())
        self.assertEqual(base.run_tool(["denoise", str(journal), "--min-history", "0"])[0], 64)
        self.assertEqual(base.run_tool(["denoise", str(journal), "--from", "0", "--seq-from", "1"])[0], 64)

    def test_unknown_labels_and_missing_optional_fields_do_not_break_the_report(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.cpu_restart(10, "from_the_future", cause="new_cause")
        builder.frame(11, history={})  # нет frames_held — кадр без истории не падает и не считается коротким
        builder.frame(12, restart=None)
        report = self.tool_json(builder, "denoise")
        episode = episode_of(report, seq_of(10))
        self.assertEqual((episode["reason"], episode["cause"]), ("from_the_future", "new_cause"))
        self.assertEqual(report["history"]["frames_without_history_field"], 1)
        json.dumps(report)  # JSON сериализуется целиком


if __name__ == "__main__":
    unittest.main()
