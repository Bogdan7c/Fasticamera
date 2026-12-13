"""Тесты производных полей сводок шумодава и вида «пластик» (``zones --field …`` и ``zones --view plastic``).

Сводки строит ``DenoiseJournalBuilder.summary`` с известными числами по сетке 2x2 (зона = 28x28 = 784 ячейки мозаики):
фон — зоны 0..2 со средним d2 принятых ≈ 1, зона 3 — «человек» с d2 = 2,5 при малой доле отказов. Проверяется то, что
печатает инструмент: отношения (средний d2 делится на ЧИСЛО ПРИНЯТЫХ ячеек), флаги и поведение при пустых знаменателях.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from denoise_journal_builder import REAL_STAGE_GEOMETRY, DenoiseJournalBuilder, DenoiseToolMixin, seq_of  # noqa: E402

AREA = 784  # ячеек в зоне 28x28
SEQ = seq_of(10)


def temporal(zones: list[tuple[int, int, int, int, float]]) -> dict[str, list[int]]:
    """Поля сводки временного слоя из строк ``(полное, частичное, отказ, необъяснимое, средний d2 принятых)`` по зонам."""
    return {
        "full_trust_cells": [full for full, _, _, _, _ in zones],
        "partial_trust_cells": [partial for _, partial, _, _, _ in zones],
        "rejected_cells": [rejected for _, _, rejected, _, _ in zones],
        "unexplained_cells": [unexplained for _, _, _, unexplained, _ in zones],
        "accepted_d2_q64_sum": [round(64 * (full + partial) * d2) for full, partial, _, _, d2 in zones],
        "weight_q1023_sum": [round(1023 * 0.8 * (full + partial + rejected + unexplained)) for full, partial, rejected, unexplained, _ in zones],
    }


BACKGROUND = (700, 50, 30, 4, 1.0)
PERSON = (600, 150, 20, 14, 2.5)  # d2 высок, отказов мало: скрытое подмешивание
ZONES = [BACKGROUND, (700, 50, 30, 4, 1.1), BACKGROUND, PERSON]


def spatial(y_cleaned: list[int]) -> dict[str, list[int]]:
    return {"y_cleaned_cells": y_cleaned, "n_lt3_cells": [0] * 4, "bypass_cells": [0] * 4, "n_eff_q2_sum": [2 * AREA * 10] * 4}


def builder_with(temporal_zones: list[tuple], spatial_cells: list[int] | None = [0, 0, 0, 0]) -> DenoiseJournalBuilder:
    builder = DenoiseJournalBuilder()
    builder.summary(10, "denoise_temporal", temporal(temporal_zones), variant="anchor_update")
    if spatial_cells is not None:
        builder.summary(10, "denoise_spatial", spatial(spatial_cells), variant="chroma_half_3x3")
    return builder


class DerivedFieldTests(DenoiseToolMixin, base.JournalTestCase):
    def zones_json(self, builder: base.JournalBuilder, field: str, stage: str = "denoise_temporal") -> dict:
        return self.tool_json(builder, "zones", "--stage", stage, "--field", field, "--seq", str(SEQ))

    def test_accepted_d2_mean_divides_by_the_accepted_cells_not_by_the_area(self) -> None:
        result = self.zones_json(builder_with(ZONES), "accepted_d2_mean")
        values = [zone["value"] for zone in result["zones"]]
        for got, expected in zip(values, (1.0, 1.1, 1.0, 2.5)):
            self.assertAlmostEqual(got, expected, places=3)
        self.assertEqual(result["zones"][0]["value_kind"], "derived")
        self.assertEqual(result["grid"], [2, 2])

    def test_zone_without_accepted_cells_has_no_value_and_no_error(self) -> None:
        empty = (0, 0, 700, 84, 0.0)  # принятых нет: d2 не определён
        builder = builder_with([BACKGROUND, empty, BACKGROUND, PERSON])
        result = self.zones_json(builder, "accepted_d2_mean")
        self.assertIsNone(result["zones"][1]["value"])
        self.assertAlmostEqual(result["zones"][3]["value"], 2.5, places=3)
        journal = self.directory / "VID_test.journal.jsonl"
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "denoise_temporal", "--field", "accepted_d2_mean", "--seq", str(SEQ)])
        self.assertEqual(code, 0)
        self.assertIn("По кадру целиком:", out)
        self.assertNotIn("Traceback", out)

    def test_shares_and_mean_weight_use_the_evaluated_cells(self) -> None:
        builder = builder_with(ZONES)
        self.assertAlmostEqual(self.zones_json(builder, "partial_share")["zones"][3]["value"], 150 / AREA, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "rejected_share")["zones"][3]["value"], 20 / AREA, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "unexplained_share")["zones"][3]["value"], 14 / AREA, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "accepted_share")["zones"][0]["value"], 750 / AREA, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "mean_weight")["zones"][0]["value"], 0.8, places=3)

    def test_shares_are_fractions_of_the_evaluated_cells_when_part_of_the_zone_has_no_history(self) -> None:
        fresh_edges = (300, 100, 50, 0, 1.0)  # оценено 450 из 784: остальные ячейки зоны без истории или вне кадра
        builder = builder_with([BACKGROUND, fresh_edges, BACKGROUND, BACKGROUND])
        zone = 1
        self.assertAlmostEqual(self.zones_json(builder, "rejected_share")["zones"][zone]["value"], 50 / 450, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "partial_share")["zones"][zone]["value"], 100 / 450, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "accepted_share")["zones"][zone]["value"], 400 / 450, places=6)
        self.assertAlmostEqual(self.zones_json(builder, "mean_weight")["zones"][zone]["value"], 0.8, places=3, msg="вес делится на оценённые ячейки, а не на площадь")
        self.assertAlmostEqual(self.zones_json(builder, "accepted_d2_mean")["zones"][zone]["value"], 1.0, places=3)

    def test_spatial_and_readout_shares_are_fractions_of_the_zone_area(self) -> None:
        builder = builder_with(ZONES, spatial_cells=[0, 392, 0, 0])
        self.assertEqual([round(zone["value"], 3) for zone in self.zones_json(builder, "y_cleaned_share", "denoise_spatial")["zones"]], [0.0, 0.5, 0.0, 0.0])
        self.assertAlmostEqual(self.zones_json(builder, "mean_n_eff", "denoise_spatial")["zones"][0]["value"], 10.0)
        builder.summary(10, "denoise_readout", {"n_lt3_cells": [196, 0, 784, 0], "fresh_cells": [0, 392, 0, 0], "at_limit_cells": [0] * 4, "n_eff_q2_sum": [2 * AREA * 4] * 4}, variant="temporal_only")
        self.assertEqual([round(zone["value"], 3) for zone in self.zones_json(builder, "n_lt3_share", "denoise_readout")["zones"]], [0.25, 0.0, 1.0, 0.0])
        self.assertEqual([round(zone["value"], 3) for zone in self.zones_json(builder, "fresh_share", "denoise_readout")["zones"]], [0.0, 0.5, 0.0, 0.0])

    def test_the_generic_at_summary_does_not_print_a_misleading_area_mean_for_d2(self) -> None:
        builder = builder_with(ZONES)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertEqual(code, 0, out)
        d2_line = next(line for line in out.splitlines() if "accepted_d2_q64_sum=" in line and "итоги" not in line)
        self.assertNotIn("среднее", d2_line)
        self.assertIn("accepted_d2_mean=", out, "раздел шумодава печатает правильное среднее: делённое на принятые ячейки")

    def test_unknown_field_is_an_honest_problem(self) -> None:
        journal = self.write(builder_with(ZONES))
        code, _, err = base.run_tool(["zones", str(journal), "--stage", "denoise_temporal", "--field", "no_such_field", "--seq", str(SEQ)])
        self.assertEqual(code, 1)
        self.assertIn("нет поля", err)

    def test_series_of_a_derived_field_is_the_ratio_of_sums_per_file_second(self) -> None:
        builder = builder_with(ZONES)  # кадр 10: принятых 4 x 750 = 3000, средний d2 1,4
        thin = (100, 0, 0, 0, 4.0)  # кадр 11: принятых 4 x 100 = 400 при d2 = 4
        builder.summary(11, "denoise_temporal", temporal([thin] * 4), variant="anchor_update")
        series = self.tool_json(builder, "zones", "--stage", "denoise_temporal", "--field", "accepted_d2_mean", "--series")
        self.assertEqual([row["second"] for row in series["seconds"]], [0])
        self.assertEqual(series["seconds"][0]["summaries"], 2)
        self.assertAlmostEqual(series["seconds"][0]["value"], (3000 * 1.4 + 400 * 4.0) / 3400, places=3, msg="отношение сумм, не среднее средних (2,7)")

    def test_raw_d2_sum_never_gets_the_area_mean_in_series_or_in_the_zone_table(self) -> None:
        builder = builder_with(ZONES)
        journal = self.write(builder)
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "denoise_temporal", "--field", "accepted_d2_q64_sum", "--series"])
        self.assertEqual(code, 0)
        self.assertNotIn("среднее=", out)
        self.assertIn("сумма=", out)
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "denoise_temporal", "--field", "accepted_d2_q64_sum", "--seq", str(SEQ)])
        self.assertEqual(code, 0)
        self.assertNotIn("сумма / (64", out)
        self.assertIn("accepted_d2_mean", out, "заголовок таблицы отсылает к производному полю")


class SpatialChangeUnitsTests(DenoiseToolMixin, base.JournalTestCase):
    """Поля изменения пространственного слоя — в единицах шума (σ) с запятой 1/64: наибольшее изменение 126 — это 1,97 σ, а не 126 σ."""

    def builder(self) -> DenoiseJournalBuilder:
        builder = DenoiseJournalBuilder()
        zones = {
            "chroma_change_q64_sum": [64 * 100] * 56, "luma_change_q64_sum": [64 * 50] * 56,
            "chroma_change_q64_max": [100] * 55 + [126], "luma_change_q64_max": [30] * 55 + [1024],
        }
        builder.stage_summary(10, "denoise_spatial", zones, variant="chroma_half_3x3")
        return builder

    def test_the_extreme_change_is_shown_in_sigma_not_in_raw_sixty_fourths(self) -> None:
        journal = self.write(self.builder())
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}", "--json"])
        self.assertEqual(code, 0, out)
        digest = next(item for item in json.loads(out)["records"]["shader_summary"] if item["stage"] == "denoise_spatial")
        self.assertEqual(digest["totals"]["chroma_change_q64_max"], 126, "целое число журнала по-прежнему видно")
        self.assertAlmostEqual(digest["extreme_values"]["chroma_change_q64_max"], 126 / 64, places=6)
        self.assertAlmostEqual(digest["extreme_values"]["luma_change_q64_max"], 16.0, places=6, msg="потолок шейдера 16 σ = 1024/64")
        self.assertNotIn("chroma_change_q64_sum", digest["extreme_values"], "суммы не крайние значения: у них есть среднее")
        code, text, _ = base.run_tool(["at", str(journal), "--file-time", f"{base.file_pts_us(10) / 1e6:.6f}"])
        self.assertIn("chroma_change_q64_max=126 (наибольшее по зонам; в единицах поля 1.96", text)


class PlasticViewTests(DenoiseToolMixin, base.JournalTestCase):
    def plastic(self, builder: base.JournalBuilder, *extra: str) -> dict:
        return self.tool_json(builder, "zones", "--view", "plastic", "--seq", str(SEQ), *extra)

    def test_hidden_blending_and_luma_cleaning_are_told_apart_by_zone(self) -> None:
        view = self.plastic(builder_with(ZONES, spatial_cells=[0, 392, 0, 0]))
        self.assertAlmostEqual(view["background_d2_median"], 1.05, places=3)
        self.assertEqual(view["flagged"]["hidden_blending"], [3])
        self.assertEqual(view["flagged"]["spatial_luma_cleaning"], [1])
        person = view["zones"][3]
        self.assertAlmostEqual(person["d2_ratio_to_background"], 2.5 / 1.05, places=3)
        self.assertAlmostEqual(person["refused_share"], 34 / AREA, places=6)
        self.assertEqual(person["flags"], ["hidden_blending"])
        self.assertEqual(view["zones"][1]["flags"], ["spatial_luma_cleaning"])
        self.assertEqual(view["zones"][0]["flags"], [])

    def test_high_d2_with_high_rejection_is_not_hidden_blending(self) -> None:
        rejecting = (300, 50, 400, 34, 3.0)  # d2 высок, но история честно отвергается: слой работает как надо
        view = self.plastic(builder_with([BACKGROUND, BACKGROUND, rejecting, BACKGROUND]))
        self.assertEqual(view["flagged"]["hidden_blending"], [])
        self.assertGreater(view["zones"][2]["refused_share"], 0.10)

    def test_a_zone_can_carry_both_flags(self) -> None:
        view = self.plastic(builder_with(ZONES, spatial_cells=[0, 0, 0, 500]))
        self.assertEqual(view["zones"][3]["flags"], ["hidden_blending", "spatial_luma_cleaning"])

    def test_missing_spatial_stage_is_a_note_not_an_error(self) -> None:
        view = self.plastic(builder_with(ZONES, spatial_cells=None))
        self.assertTrue(any("denoise_spatial" in note for note in view["notes"]))
        self.assertIsNone(view["zones"][1]["y_cleaned_share"])
        self.assertEqual(view["flagged"]["spatial_luma_cleaning"], [])
        self.assertEqual(view["flagged"]["hidden_blending"], [3])

    def test_spatial_summary_with_another_grid_is_not_zipped_by_index(self) -> None:
        builder = builder_with(ZONES, spatial_cells=None)
        builder.summary(10, "denoise_spatial", {"y_cleaned_cells": [3136], "n_lt3_cells": [0], "bypass_cells": [0], "n_eff_q2_sum": [0]}, grid=(1, 1), variant="chroma_half_3x3")
        view = self.plastic(builder)
        self.assertTrue(any("не совпадает" in note and "грубее" in note for note in view["notes"]))
        self.assertTrue(all(zone["y_cleaned_share"] is None for zone in view["zones"]), "сетка 1x1 слишком груба: одно число не размазывается по зонам")

    def test_no_accepted_cells_anywhere_gives_no_background_and_no_flags(self) -> None:
        empty = (0, 0, 700, 84, 0.0)
        view = self.plastic(builder_with([empty] * 4))
        self.assertIsNone(view["background_d2_median"])
        self.assertTrue(any("принятых ячеек нет" in note for note in view["notes"]))
        self.assertEqual(view["flagged"]["hidden_blending"], [])

    def test_zero_background_does_not_divide(self) -> None:
        flat = (700, 50, 30, 4, 0.0)
        view = self.plastic(builder_with([flat] * 4))
        self.assertIsNone(view["background_d2_median"])
        self.assertTrue(all(zone["d2_ratio_to_background"] is None for zone in view["zones"]))

    def test_a_single_zone_grid_warns_that_there_is_no_background(self) -> None:
        builder = DenoiseJournalBuilder()
        one = {name: [value[0] * 4] if name != "accepted_d2_q64_sum" else [value[0] * 4] for name, value in temporal([BACKGROUND]).items()}
        builder.summary(10, "denoise_temporal", one, grid=(1, 1), variant="anchor_update")
        view = self.plastic(builder)
        self.assertTrue(any("одной зоне" in note for note in view["notes"]))
        self.assertEqual(view["zones"][0]["d2_ratio_to_background"], 1.0)

    def test_several_spatial_variants_need_an_explicit_choice(self) -> None:
        builder = builder_with(ZONES)
        builder.summary(10, "denoise_spatial", spatial([0, 0, 0, 0]), variant="bilateral5x5")
        journal = self.write(builder)
        code, _, err = base.run_tool(["zones", str(journal), "--view", "plastic", "--seq", str(SEQ)])
        self.assertEqual(code, 1)
        self.assertIn("--variant", err)
        view = self.plastic(builder, "--variant", "bilateral5x5")
        self.assertEqual(view["stage_variants"]["denoise_spatial"], "bilateral5x5")

    def test_missing_temporal_summary_lists_what_the_frame_has(self) -> None:
        builder = DenoiseJournalBuilder()
        builder.summary(10, "denoise_readout", {"n_eff_q2_sum": [0] * 4})
        journal = self.write(builder)
        code, _, err = base.run_tool(["zones", str(journal), "--view", "plastic", "--seq", str(SEQ)])
        self.assertEqual(code, 1)
        self.assertIn("denoise_temporal", err)
        self.assertIn("denoise_readout", err)

    def test_text_view_lists_zones_with_their_flags(self) -> None:
        journal = self.write(builder_with(ZONES, spatial_cells=[0, 392, 0, 0]))
        code, out, _ = base.run_tool(["zones", str(journal), "--view", "plastic", "--seq", str(SEQ)])
        self.assertEqual(code, 0)
        self.assertIn("hidden_blending: зон 1 (c1r1)", out)
        self.assertIn("spatial_luma_cleaning: зон 1 (c1r0)", out)


class ZonesCommandLineTests(DenoiseToolMixin, base.JournalTestCase):
    def test_view_and_stage_field_are_exclusive_and_one_of_them_is_required(self) -> None:
        journal = self.write(builder_with(ZONES))
        seq = str(SEQ)
        self.assertEqual(base.run_tool(["zones", str(journal), "--view", "plastic", "--stage", "denoise_temporal", "--seq", seq])[0], 64)
        self.assertEqual(base.run_tool(["zones", str(journal), "--view", "plastic", "--series"])[0], 64)
        self.assertEqual(base.run_tool(["zones", str(journal), "--seq", seq])[0], 64)
        self.assertEqual(base.run_tool(["zones", str(journal), "--stage", "denoise_temporal", "--seq", seq])[0], 64)

    def test_the_old_stage_and_field_form_still_works_on_raw_denoise_fields(self) -> None:
        journal = self.write(builder_with(ZONES))
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "denoise_temporal", "--field", "full_trust_cells", "--seq", str(SEQ), "--json"])
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual([zone["raw"] for zone in payload["zones"]], [700, 700, 700, 600])


if __name__ == "__main__":
    unittest.main()


class DifferentStageGridsTests(DenoiseToolMixin, base.JournalTestCase):
    """Настоящая геометрия продукта: при заказанной 8x8 у временной стадии зоны 8x8 (группа 14), у пространственной 8x7 (группа 16),
    у выдачи 5x8 (группа 32x2). Зоны разных стадий — разные прямоугольники: сопоставление «по номеру» дало бы чужие числа."""

    def real_builder(self, *, spatial_zone: int | None = None, spatial_cells: int = 256, readout_zone: int | None = None) -> DenoiseJournalBuilder:
        builder = DenoiseJournalBuilder()
        builder.stage_summary(10, "denoise_temporal", temporal([BACKGROUND] * 64), variant="catmull_rom")
        if spatial_zone is not None:
            cleaned = [0] * 56
            cleaned[spatial_zone] = spatial_cells  # чистка яркости на этом числе ячеек зоны (256 — зона 16x16 целиком)
            builder.stage_summary(10, "denoise_spatial", {"y_cleaned_cells": cleaned, "n_lt3_cells": cleaned, "bypass_cells": [0] * 56, "n_eff_q2_sum": [0] * 56}, variant="chroma_half_3x3")
        if readout_zone is not None:
            fresh = [0] * 40
            fresh[readout_zone] = 448  # зона 32x14 целиком: n_eff < 3 на каждой ячейке
            builder.stage_summary(10, "denoise_readout", {"n_lt3_cells": fresh, "fresh_cells": fresh, "at_limit_cells": [0] * 40, "n_eff_q2_sum": [0] * 40}, variant="catmull_rom")
        return builder

    def plastic(self, builder: base.JournalBuilder) -> dict:
        return self.tool_json(builder, "zones", "--view", "plastic", "--seq", str(SEQ))

    def test_the_real_geometry_of_the_stages_differs_so_a_zip_by_index_would_be_wrong(self) -> None:
        self.assertEqual({stage: geometry["grid"] for stage, geometry in REAL_STAGE_GEOMETRY.items() if stage != "denoise_hot"},
                         {"denoise_temporal": (8, 8), "denoise_readout": (5, 8), "denoise_spatial": (8, 7)})

    def test_luma_cleaning_of_a_spatial_zone_lands_on_the_temporal_zones_it_overlaps_by_area(self) -> None:
        # Зона пространственной стадии c2r1 = x [48,64) y [16,32), чистка на всех 256 её ячейках. Зона временной c2r1 = x [42,70)
        # y [14,28) (392 ячейки): перекрытие 16 x 12 = 192 -> 192/392; c2r2 = y [28,42): перекрытие 16 x 4 = 64 -> 64/392.
        view = self.plastic(self.real_builder(spatial_zone=1 * 8 + 2))
        by_name = {(zone["column"], zone["row"]): zone for zone in view["zones"]}
        self.assertAlmostEqual(by_name[(2, 1)]["y_cleaned_share"], 192 / 392, places=6)
        self.assertAlmostEqual(by_name[(2, 2)]["y_cleaned_share"], 64 / 392, places=6)
        self.assertEqual(by_name[(5, 5)]["y_cleaned_share"], 0.0, "вдали от чистки — нуль, а не «нет данных»")
        self.assertEqual(view["flagged"]["spatial_luma_cleaning"], [1 * 8 + 2], "флаг только там, где чистка занимает не меньше четверти зоны")
        self.assertTrue(any("пересчитаны" in note and "8x7" in note for note in view["notes"]), view["notes"])

    def test_a_spatial_zone_is_not_credited_to_the_temporal_zone_that_merely_has_the_same_number(self) -> None:
        # Зона пространственной стадии номер 24 (c0r3) = x [0,32) y [48,64); у временной номер 24 — тоже c0r3, но другой прямоугольник
        # x [0,28) y [42,56) (392 ячейки). Правильное значение — по перекрытию (28 x 8 = 224 из 392 у временной c0r3), а не «зона на
        # зону»; часть чистки лежит в соседней временной зоне c0r4 (y [56,70)): перекрытие 28 x 8 = 224.
        view = self.plastic(self.real_builder(spatial_zone=3 * 8 + 0, spatial_cells=512))  # зона 32x16 целиком
        by_name = {(zone["column"], zone["row"]): zone for zone in view["zones"]}
        self.assertAlmostEqual(by_name[(0, 3)]["y_cleaned_share"], 224 / 392, places=6)
        self.assertAlmostEqual(by_name[(0, 4)]["y_cleaned_share"], 224 / 392, places=6)
        self.assertEqual(by_name[(0, 2)]["y_cleaned_share"], 0.0, "зона выше чистки её не получает")

    def test_the_readout_stage_with_five_columns_is_resampled_too(self) -> None:
        # Зона выдачи c1r0 = x [32,64) y [0,14) (448 ячеек). Временная c1r0 = x [28,42) y [0,14) (196): перекрытие 10 x 14 = 140;
        # c2r0 = x [42,70) y [0,14) (392): перекрытие 22 x 14 = 308.
        view = self.plastic(self.real_builder(readout_zone=1))
        by_name = {(zone["column"], zone["row"]): zone for zone in view["zones"]}
        self.assertAlmostEqual(by_name[(1, 0)]["readout_n_lt3_share"], 140 / 196, places=6)
        self.assertAlmostEqual(by_name[(2, 0)]["readout_n_lt3_share"], 308 / 392, places=6)
        self.assertEqual(by_name[(0, 0)]["readout_n_lt3_share"], 0.0)
        self.assertTrue(any("denoise_readout" in note and "5x8" in note for note in view["notes"]), view["notes"])

    def test_the_generic_zone_table_of_a_stage_still_prints_the_stage_own_grid(self) -> None:
        result = self.tool_json(self.real_builder(spatial_zone=0), "zones", "--stage", "denoise_spatial", "--field", "y_cleaned_share", "--seq", str(SEQ))
        self.assertEqual(result["grid"], [8, 7], "собственная сетка стадии, без пересчёта")
