"""Тесты сводок шейдеров по зонам в инструменте «чёрного ящика»: ``summary``, ``at``, ``zones`` и формула зон.

Журналы строит ``JournalBuilder`` из ``test_flight_recorder`` (согласованная ось времени кадров); сюда добавляются
записи ``shader_summary`` с известными числами. Проверяется то, что печатает инструмент: точные доли, средние,
прямоугольники зон на неровных случаях, ряд по секундам и чтение журналов без сводок.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402  (путь к tests/ добавлен строкой выше)
from flight_recorder_zones import ParsedSummary, axis_ranges, classify_field, FieldKind, parse_summary, zone_rects  # noqa: E402

EXTENT = [1920, 1080]
GROUP = [64, 8]
FIELDS = ("clipped_px", "luma_q1023_sum")
PIXELS = EXTENT[0] * EXTENT[1]


def clipped_default(zone: int) -> int:
    """Пересвет по зонам: зона ``z`` — ``z * 1000`` точек (всего 120000 при сетке 4x4)."""
    return zone * 1000


def luma_default(zone: int) -> int:
    """Яркость: во всех зонах поровну, итого 1_059_286_000 (среднее 0.499359 на кадре 1920x1080)."""
    return 66_205_375


def summary_record(
    builder: base.JournalBuilder,
    index: int,
    *,
    stage: str = "video_tail",
    variant: str = "ha_dual_lut",
    columns: int = 4,
    rows: int = 4,
    extent: list[int] | None = None,
    group: list[int] | None = None,
    zones: dict[str, list[int]] | None = None,
    unit: str = "px",
) -> dict:
    """Запись ``shader_summary`` кадра ``index`` (после времени видеокарты шага, как у настоящего журнала)."""
    count = columns * rows
    if zones is None:
        zones = {"clipped_px": [clipped_default(z) for z in range(count)], "luma_q1023_sum": [luma_default(z) for z in range(count)]}
    return {
        "k": "shader_summary", "t": builder.sensor_ns(index) + 31_000_000, "seq": base.FIRST_SEQ + index,
        "sensor_ns": builder.sensor_ns(index), "slot": index % 3, "stage": stage, "variant": variant, "unit": unit,
        "grid": [columns, rows], "extent": extent or EXTENT, "group": group or GROUP, "zones": zones,
    }


def builder_with_summaries(frame_count: int = base.FRAME_COUNT, grid: int = 4, **summary_args) -> base.JournalBuilder:
    builder = base.JournalBuilder(frame_count=frame_count)
    builder.header["layers"] = ["processing_zoom"]
    builder.header["summary_grid"] = {"columns": grid, "rows": grid}
    builder.records.extend(summary_record(builder, i, columns=grid, rows=grid, **summary_args) for i in range(frame_count))
    return builder


class ZonesTestCase(base.JournalTestCase):
    def run_json(self, arguments: list[str]) -> tuple[int, dict, str]:
        code, out, err = base.run_tool([*arguments, "--json"])
        return code, (json.loads(out) if out.strip() else {}), err


class FormulaTests(unittest.TestCase):
    """Прямоугольники зон: формула механизма, неровные случаи, независимая проверка «как в шейдере»."""

    def test_axis_ranges_for_1920x1080_group_64x8(self) -> None:
        # 1920/64 = 30 групп по x, 1080/8 = 135 групп по y. Сетка 4x4: границы групп 0, 8, 15, 23, 30 и 0, 34, 68, 102, 135.
        self.assertEqual(axis_ranges(1920, 64, 4), [(0, 512), (512, 960), (960, 1472), (1472, 1920)])
        self.assertEqual(axis_ranges(1080, 8, 4), [(0, 272), (272, 544), (544, 816), (816, 1080)])

    def test_sixteen_by_sixteen_is_uneven_but_covers_the_frame_without_gaps(self) -> None:
        columns = axis_ranges(1920, 64, 16)
        rows = axis_ranges(1080, 8, 16)
        # 30 групп на 16 колонок: колонки по 2 или 1 группе (128 или 64 пикселя), первые границы: 2, 4, 6, 8, 10, 12, 14, 15 групп.
        self.assertEqual(columns[:8], [(0, 128), (128, 256), (256, 384), (384, 512), (512, 640), (640, 768), (768, 896), (896, 960)])
        self.assertEqual(columns[-1], (1856, 1920))  # последняя колонка — одна группа: 29-я из 30
        # 135 групп на 16 строк: границы 9, 17, 26, 34 групп -> 72, 136, 208, 272 пикселя.
        self.assertEqual(rows[:4], [(0, 72), (72, 136), (136, 208), (208, 272)])
        self.assertEqual(rows[-1], (1016, 1080))  # группы 127..134 из 135
        for ranges, extent in ((columns, 1920), (rows, 1080)):
            self.assertEqual(ranges[0][0], 0)
            self.assertEqual(ranges[-1][1], extent)
            self.assertTrue(all(left[1] == right[0] for left, right in zip(ranges, ranges[1:])))

    def test_formula_matches_the_shader_assignment_of_groups_to_zones(self) -> None:
        """Независимо: рабочая группа ``g`` из ``G`` лежит в зоне ``g * C // G`` (так шейдер выбирает колонку)."""
        for extent, group in ((1920, 64), (1080, 8), (100, 64), (50, 8), (4000, 16)):
            groups = -(-extent // group)
            for zones in (1, 2, 4, 8, 16):
                if zones > groups:
                    continue
                expected = [[] for _ in range(zones)]
                for g in range(groups):
                    expected[g * zones // groups].append(g)
                ranges = axis_ranges(extent, group, zones)
                for zone, member_groups in enumerate(expected):
                    self.assertEqual(ranges[zone], (min(member_groups[0] * group, extent), min((member_groups[-1] + 1) * group, extent)), (extent, group, zones, zone))

    def test_edge_zone_is_clipped_to_the_output_size(self) -> None:
        # 100x50 при группе 64x8: 2x7 групп; вторая колонка короче группы (36 пикселей), последняя строка обрезана до 50.
        self.assertEqual(axis_ranges(100, 64, 2), [(0, 64), (64, 100)])
        self.assertEqual(axis_ranges(50, 8, 2), [(0, 32), (32, 50)])

    def test_field_names_are_classified_by_convention(self) -> None:
        self.assertEqual(classify_field("clipped_px").kind, FieldKind.COUNT)
        self.assertEqual(classify_field("flat_cells").kind, FieldKind.COUNT)
        q = classify_field("high_lut_weight_q255_sum")
        self.assertEqual((q.kind, q.scale), (FieldKind.Q_SUM, 255))
        self.assertEqual(classify_field("mystery").kind, FieldKind.RAW)

    def test_parse_rejects_malformed_records_with_a_reason(self) -> None:
        builder = base.JournalBuilder(frame_count=1)
        good = summary_record(builder, 0)
        self.assertIsInstance(parse_summary(good), ParsedSummary)
        short = summary_record(builder, 0, zones={"clipped_px": [1, 2, 3]})
        self.assertIn("ожидается 16", str(parse_summary(short)))
        self.assertIn("нуль", str(parse_summary({**good, "extent": [0, 1080]})))
        self.assertIn("sensor_ns", str(parse_summary({k: v for k, v in good.items() if k != "sensor_ns"})))
        self.assertEqual(len(zone_rects(parse_summary(good))), 16)  # type: ignore[arg-type]


class SummaryCommandTests(ZonesTestCase):
    def test_summary_prints_layers_grid_and_per_stage_counts(self) -> None:
        journal = self.write(builder_with_summaries())
        code, out, _ = base.run_tool(["summary", str(journal)])
        self.assertEqual(code, 0)
        self.assertIn("слои processing_zoom", out)
        self.assertIn("Сетка зон сводок: 4x4; сводки шейдеров по стадиям: video_tail=60", out)
        self.assertLess(len(out.splitlines()), 20)
        code, payload, _ = self.run_json(["summary", str(journal)])
        self.assertEqual(payload["header"]["summary_grid"], "4x4")
        self.assertEqual(payload["shader_summaries"], {"video_tail": base.FRAME_COUNT})
        self.assertEqual(payload["counts"]["shader_summary"], base.FRAME_COUNT)
        self.assertEqual(payload["unknown_kinds"], {}, "shader_summary — известный вид")

    def test_journal_without_summaries_still_reads_and_says_so(self) -> None:
        journal = self.write(base.JournalBuilder())
        code, out, _ = base.run_tool(["summary", str(journal)])
        self.assertEqual(code, 0)
        self.assertIn("Сетка зон сводок: н/д (в заголовке нет); сводки шейдеров по стадиям: нет", out)
        _, payload, _ = self.run_json(["summary", str(journal)])
        self.assertIsNone(payload["header"]["summary_grid"])
        self.assertEqual(payload["shader_summaries"], {})

    def test_summaries_of_unknown_stages_are_counted_not_rejected(self) -> None:
        builder = builder_with_summaries(frame_count=3, stage="future_stage", zones={"weird_field": [1] * 16})
        _, payload, _ = self.run_json(["summary", str(self.write(builder))])
        self.assertEqual(payload["shader_summaries"], {"future_stage": 3})
        self.assertEqual(payload["warnings"], [])


class AtCommandTests(ZonesTestCase):
    def test_at_prints_totals_fractions_and_means_of_the_frame(self) -> None:
        builder = builder_with_summaries()
        journal = self.write(builder)
        # Кадр 30 лежит в файле на 0.5 с (60 к/с).
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", "0.500000"])
        self.assertEqual(code, 0, out)
        self.assertIn("сводка video_tail/ha_dual_lut: сетка 4x4, выход 1920x1080 px, группа 64x8", out)
        self.assertIn("clipped_px=120000 доля=0.057870", out)  # 120000 / 2 073 600
        self.assertIn("luma_q1023_sum=1059286000 среднее=0.499359", out)  # 1 059 286 000 / (1023 × 2 073 600)
        code, payload, _ = self.run_json(["at", str(journal), "--file-time", "0.500000"])
        digest = payload["records"]["shader_summary"][0]
        self.assertEqual(digest["totals"], {"clipped_px": 120000, "luma_q1023_sum": 1_059_286_000})
        self.assertAlmostEqual(digest["fractions"]["clipped_px"], 120000 / PIXELS, places=12)
        self.assertAlmostEqual(digest["means"]["luma_q1023_sum"], 1_059_286_000 / (1023 * PIXELS), places=12)
        self.assertEqual(payload["frame"]["seq"], base.FIRST_SEQ + 30)

    def test_at_picks_the_summary_of_its_own_frame_not_a_neighbour(self) -> None:
        builder = builder_with_summaries()
        for index in range(base.FRAME_COUNT):  # у каждого кадра свой пересвет: seq-зависимое число
            record = next(r for r in builder.records if r["k"] == "shader_summary" and r["seq"] == base.FIRST_SEQ + index)
            record["zones"]["clipped_px"] = [index] + [0] * 15
        _, payload, _ = self.run_json(["at", str(self.write(builder)), "--file-time", "0.500000"])
        self.assertEqual(payload["records"]["shader_summary"][0]["totals"]["clipped_px"], 30)

    def test_at_works_on_a_journal_without_summaries(self) -> None:
        journal = self.write(base.JournalBuilder())
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", "0.500000"])
        self.assertEqual(code, 0)
        self.assertNotIn("сводка ", out)
        _, payload, _ = self.run_json(["at", str(journal), "--file-time", "0.500000"])
        self.assertEqual(payload["records"]["shader_summary"], [])

    def test_at_shows_unknown_fields_as_plain_totals_and_warns_about_a_malformed_summary(self) -> None:
        builder = builder_with_summaries(frame_count=60, stage="future_stage", zones={"weird_field": [2] * 16})
        broken = next(r for r in builder.records if r["k"] == "shader_summary" and r["seq"] == base.FIRST_SEQ + 10)
        broken["zones"] = {"weird_field": [2] * 3}
        journal = self.write(builder)
        _, out, _ = base.run_tool(["at", str(journal), "--file-time", "0.500000"])
        self.assertIn("сводка future_stage/ha_dual_lut", out)
        self.assertIn("weird_field=32", out)
        self.assertNotIn("weird_field=32 доля", out)
        code, out, _ = base.run_tool(["at", str(journal), "--file-time", f"{10 / 60:.6f}"])
        self.assertEqual(code, 0)
        self.assertIn("ВНИМАНИЕ: сводка шейдера future_stage seq=110 не разобрана", out)


class ZonesCommandTests(ZonesTestCase):
    def test_zone_table_of_a_frame_by_file_time_has_exact_fractions_and_rectangles(self) -> None:
        journal = self.write(builder_with_summaries())
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--file-time", "0.500000"])
        self.assertEqual(code, 0, out)
        self.assertIn("Колонки по x: c0=[0,512) c1=[512,960) c2=[960,1472) c3=[1472,1920)", out)
        self.assertIn("Строки по y: r0=[0,272) r1=[272,544) r2=[544,816) r3=[816,1080)", out)
        self.assertIn("Сумма по кадру: 120000", out)
        _, payload, _ = self.run_json(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--file-time", "0.500000"])
        zones = payload["zones"]
        self.assertEqual(len(zones), 16)
        zone5 = zones[5]  # колонка 1, строка 1: x [512,960) × y [272,544), 448 × 272 = 121856 точек
        self.assertEqual((zone5["column"], zone5["row"], zone5["rect"], zone5["raw"]), (1, 1, [512, 272, 960, 544], 5000))
        self.assertAlmostEqual(zone5["value"], 5000 / 121856, places=12)
        self.assertIn("0.041032", out)  # та же доля в таблице
        self.assertEqual(payload["file_time_us"], base.file_pts_us(30))

    def test_sixteen_by_sixteen_rectangles_come_from_the_uneven_formula(self) -> None:
        builder = builder_with_summaries(grid=16)
        _, payload, _ = self.run_json(["zones", str(self.write(builder)), "--stage", "video_tail", "--field", "luma_q1023_sum", "--seq", "105"])
        zones = payload["zones"]
        self.assertEqual(payload["grid"], [16, 16])
        self.assertEqual(len(zones), 256)
        self.assertEqual(zones[0]["rect"], [0, 0, 128, 72])
        self.assertEqual(zones[7]["rect"], [896, 0, 960, 72], "колонка с одной группой по x")
        self.assertEqual(zones[16 + 1]["rect"], [128, 72, 256, 136])
        self.assertEqual(zones[255]["rect"], [1856, 1016, 1920, 1080])
        # Среднее считается на площади зоны: 66_205_375 / (1023 × 128 × 72)
        self.assertAlmostEqual(zones[0]["value"], 66_205_375 / (1023 * 128 * 72), places=12)

    def test_edge_zone_area_uses_the_clipped_rectangle(self) -> None:
        builder = builder_with_summaries(frame_count=1, grid=2, extent=[100, 50], group=[64, 8],
                                         zones={"clipped_px": [100, 36 * 32, 64 * 18, 36 * 18], "luma_q1023_sum": [0] * 4})
        _, payload, _ = self.run_json(["zones", str(self.write(builder)), "--stage", "video_tail", "--field", "clipped_px", "--seq", "100"])
        self.assertEqual([zone["rect"] for zone in payload["zones"]], [[0, 0, 64, 32], [64, 0, 100, 32], [0, 32, 64, 50], [64, 32, 100, 50]])
        self.assertEqual(payload["zones"][3]["value"], 1.0, "последняя зона целиком пересвечена: 36 × 18 точек из 36 × 18")
        self.assertAlmostEqual(payload["zones"][0]["value"], 100 / (64 * 32), places=12)

    def test_problems_name_what_is_available_and_exit_with_code_1(self) -> None:
        journal = self.write(builder_with_summaries())
        code, _, err = base.run_tool(["zones", str(journal), "--stage", "nope", "--field", "clipped_px", "--seq", "100"])
        self.assertEqual(code, 1)
        self.assertIn("нет сводки стадии 'nope' (есть: video_tail)", err)
        code, _, err = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "nope", "--seq", "100"])
        self.assertEqual(code, 1)
        self.assertIn("нет поля 'nope' (есть: clipped_px, luma_q1023_sum)", err)
        code, _, err = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--seq", "99999"])
        self.assertEqual(code, 1)
        self.assertIn("нет кадра камеры seq=99999", err)

    def test_two_summaries_of_one_stage_need_a_variant(self) -> None:
        builder = builder_with_summaries(frame_count=2)
        builder.records.append(summary_record(builder, 0, variant="ha_acescct"))
        journal = self.write(builder)
        code, _, err = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--seq", "100"])
        self.assertEqual(code, 1)
        self.assertIn("укажите --variant", err)
        code, payload, _ = self.run_json(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--seq", "100", "--variant", "ha_acescct"])
        self.assertEqual((code, payload["variant"]), (0, "ha_acescct"))

    def test_journal_without_summaries_reports_the_absence_instead_of_crashing(self) -> None:
        journal = self.write(base.JournalBuilder())
        code, _, err = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--file-time", "0.5"])
        self.assertEqual(code, 1)
        self.assertIn("нет сводки стадии 'video_tail' (есть: ни одной)", err)
        code, payload, _ = self.run_json(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--series"])
        self.assertEqual(code, 0)
        self.assertEqual(payload["seconds"], [])
        self.assertIn("в журнале нет сводок стадии 'video_tail'", payload["warnings"])

    def test_selection_flags_are_mutually_exclusive_and_required(self) -> None:
        journal = str(self.write(builder_with_summaries(frame_count=2)))
        for extra in ([], ["--seq", "100", "--series"], ["--seq", "100", "--file-time", "0.1"]):
            code, _, err = base.run_tool(["zones", journal, "--stage", "video_tail", "--field", "clipped_px", *extra])
            self.assertEqual(code, 64, extra)
            self.assertIn("неверный вызов", err)


class SeriesTests(ZonesTestCase):
    def build_series_journal(self) -> base.JournalBuilder:
        """3 секунды по 60 кадров: пересвет 10 точек на кадр в первые две секунды и 5000 точек на кадр в третьей."""
        builder = builder_with_summaries(frame_count=180)
        for record in builder.records:
            if record["k"] == "shader_summary":
                index = record["seq"] - base.FIRST_SEQ
                record["zones"]["clipped_px"] = [5000 if index >= 120 else 10] + [0] * 15
        return builder

    def test_series_sums_the_field_per_second_of_file_time(self) -> None:
        journal = self.write(self.build_series_journal())
        code, payload, _ = self.run_json(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--series"])
        self.assertEqual(code, 0)
        rows = payload["seconds"]
        self.assertEqual([(row["second"], row["summaries"], row["total"]) for row in rows], [(0, 60, 600), (1, 60, 600), (2, 60, 300_000)])
        self.assertAlmostEqual(rows[2]["value"], 300_000 / (60 * PIXELS), places=12)
        self.assertEqual(payload["without_file_time"], 0)

    def test_series_text_has_one_line_per_second_and_shows_the_jump(self) -> None:
        journal = self.write(self.build_series_journal())
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "clipped_px", "--series"])
        self.assertEqual(code, 0)
        lines = [line for line in out.splitlines() if line.startswith("файл ")]
        self.assertEqual(lines, [
            "файл 0 с: сводок 60 сумма=600 доля=0.000005",
            "файл 1 с: сводок 60 сумма=600 доля=0.000005",
            "файл 2 с: сводок 60 сумма=300000 доля=0.002411",
        ])

    def test_series_of_a_q_sum_field_prints_the_mean(self) -> None:
        journal = self.write(self.build_series_journal())
        code, out, _ = base.run_tool(["zones", str(journal), "--stage", "video_tail", "--field", "luma_q1023_sum", "--series"])
        self.assertEqual(code, 0)
        self.assertIn("файл 0 с: сводок 60 сумма=63557160000 среднее=0.499359", out)

    def test_summaries_without_a_packet_in_the_file_are_counted_separately(self) -> None:
        builder = self.build_series_journal()
        builder.remove_packet(5)
        builder.remove_packet(6)
        _, payload, _ = self.run_json(["zones", str(self.write(builder)), "--stage", "video_tail", "--field", "clipped_px", "--series"])
        self.assertEqual(payload["without_file_time"], 2)
        self.assertEqual(payload["seconds"][0]["summaries"], 58)
        self.assertEqual(payload["seconds"][0]["total"], 580)


if __name__ == "__main__":
    unittest.main()
