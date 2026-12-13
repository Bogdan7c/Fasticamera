"""Тесты ``summary --smoke-log`` / ``--three-a``: результат и раздел ``three_a`` из сохранённого вывода смоука.

Лог искусственный: строки собраны по контрактам ``smoke_wait`` (``FASTICAMERA_RESULT``, ``FASTICAMERA_RESULT_PART``, строка вердикта,
``FASTICAMERA_DETAIL``). Проверяется то, что инструмент насчитал и сверил, а не то, что разобрал строки.
"""

from __future__ import annotations

import json
import sys
import unittest
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import test_flight_recorder as base  # noqa: E402
from test_flight_recorder_exposure_summary import EXPECTED, ReconcileCase, scenario  # noqa: E402

SECTION_ORDER = ("before", "at_stop", "after", "delta", "delta_until_stop")


def detail_line(part: int, parts: int, items: list[dict], *, scenario_name: str = "video-budget", stage: str = "detail_three_a") -> str:
    return "FASTICAMERA_DETAIL " + json.dumps({"scenario": scenario_name, "stage": stage, "part": part, "parts": parts, "items": items}, ensure_ascii=False)


def result_part_lines(payload: str, size: int = 120) -> list[str]:
    """Результат строками-частями (контракт ``result_parts.rs``): id — CRC-32 полного JSON, ``len`` — байты UTF-8."""
    data = payload.encode("utf-8")
    group = f"{zlib.crc32(data):08x}"
    chunks = [payload[start : start + size] for start in range(0, len(payload), size)]
    return [f"I/FastiCamera: FASTICAMERA_RESULT_PART " + json.dumps({"id": group, "i": index, "n": len(chunks), "len": len(data), "d": chunk}) for index, chunk in enumerate(chunks)]


class SmokeLogCase(ReconcileCase):
    def section(self, builder) -> dict:
        path = self.video_budget(builder)
        return json.loads(path.read_text())["three_a"]

    @staticmethod
    def items_of(section: dict) -> list[dict]:
        """Элементы как у ``ThreeAReport::detail_items``: первый — мелкие поля, дальше по одному на снимок и разность."""
        small = {key: value for key, value in section.items() if key not in SECTION_ORDER}
        return [small, *({name: section[name]} for name in SECTION_ORDER)]

    def summary_json(self, builder, *arguments: str) -> tuple[int, dict | None, str]:
        journal = builder.write(self.directory / "VID_test.journal.jsonl")
        code, out, err = base.run_tool(["summary", str(journal), *arguments, "--json"])
        return code, (json.loads(out) if code == 0 else None), err

    def log(self, lines: list[str]) -> Path:
        path = self.directory / "run.txt"
        path.write_text("\n".join(lines) + "\n", encoding="utf-8")
        return path


class SmokeLogTests(SmokeLogCase):
    def test_parts_out_of_order_with_foreign_stages_merge_into_the_section_and_reconcile_ok(self) -> None:
        builder = scenario()
        items = self.items_of(self.section(builder))
        lines = [
            "сценарий video-budget прошёл: " + json.dumps({"scenario": "video-budget", "denoiser": {"presence": "active"}}),
            detail_line(3, 3, items[4:]),
            detail_line(1, 3, items[:2]),
            detail_line(1, 1, [{"before": {"accepted": 999}}], scenario_name="other-scenario"),  # чужой сценарий
            detail_line(1, 1, [{"x": 1}], stage="detail_standby"),  # чужая стадия
            "шум logcat",
            detail_line(2, 3, items[2:4]),
            detail_line(2, 3, items[2:4]),  # дубль части: безвреден
        ]
        code, payload, err = self.summary_json(builder, "--smoke-log", str(self.log(lines)))
        self.assertEqual(code, 0, err)
        reconciliation = payload["three_a"]["reconciliation"]
        self.assertEqual(reconciliation["verdict"], "ok", reconciliation)
        self.assertEqual({entry["counter"]: entry["journal"] for entry in reconciliation["counters"]}, EXPECTED)
        self.assertEqual(payload["denoise"]["reconciliation"]["verdict"], "not_compared", "раздел denoiser из результата дошёл до сверки шумодава")

    def test_missing_part_is_an_honest_error_naming_it(self) -> None:
        builder = scenario()
        items = self.items_of(self.section(builder))
        lines = [detail_line(1, 3, items[:2]), detail_line(3, 3, items[4:])]
        code, payload, err = self.summary_json(builder, "--smoke-log", str(self.log(lines)))
        self.assertEqual(code, 2)
        self.assertIn("части detail_three_a неполны: нет 2 из 3", err)

    def test_contradicting_duplicates_and_disagreeing_totals_are_errors(self) -> None:
        builder = scenario()
        items = self.items_of(self.section(builder))
        code, _, err = self.summary_json(builder, "--smoke-log", str(self.log([detail_line(1, 2, items[:2]), detail_line(1, 2, items[2:3]), detail_line(2, 2, items[3:])])))
        self.assertEqual((code, "пришла с разным содержимым" in err), (2, True))
        code, _, err = self.summary_json(builder, "--smoke-log", str(self.log([detail_line(1, 2, items[:2]), detail_line(2, 3, items[2:])])))
        self.assertEqual((code, "разное или неверное число частей" in err), (2, True))

    def test_the_result_from_one_line_from_parts_and_from_the_verdict_line_gives_the_same_denoiser(self) -> None:
        builder = scenario()
        result = json.dumps({"scenario": "video-budget", "denoiser": {"presence": "active"}, "padding": "x" * 400})
        for label, lines in (
            ("однострочный", ["I/FastiCamera: FASTICAMERA_RESULT " + result]),
            ("части не по порядку", list(reversed(result_part_lines(result)))),
            ("вердикт", ["сценарий video-budget прошёл: " + result]),
        ):
            with self.subTest(label):
                code, payload, err = self.summary_json(builder, "--smoke-log", str(self.log(lines)))
                self.assertEqual(code, 0, err)
                self.assertEqual(payload["denoise"]["reconciliation"]["presence"], "active")
                self.assertEqual(payload["three_a"]["reconciliation"]["verdict"], "not_compared")
                self.assertIn("нет раздела three_a", payload["three_a"]["reconciliation"]["reasons"][0])

    def test_a_result_of_another_scenario_is_not_taken(self) -> None:
        builder = scenario()
        lines = ["FASTICAMERA_RESULT " + json.dumps({"scenario": "denoise-bench", "denoiser": {"presence": "active"}})]
        code, _, err = self.summary_json(builder, "--smoke-log", str(self.log(lines)))
        self.assertEqual(code, 2)
        self.assertIn("нет ни результата сценария video-budget", err)

    def test_a_broken_result_part_group_is_reported_not_swallowed(self) -> None:
        builder = scenario()
        result = json.dumps({"scenario": "video-budget", "denoiser": {"presence": "active"}, "padding": "y" * 400})
        parts = result_part_lines(result)
        code, _, err = self.summary_json(builder, "--smoke-log", str(self.log(parts[:-1])))
        self.assertEqual(code, 2)
        self.assertIn("не хватает части", err)

    def test_an_unreadable_log_is_an_error(self) -> None:
        code, _, err = self.summary_json(scenario(), "--smoke-log", str(self.directory / "нет.txt"))
        self.assertEqual((code, "не читается" in err), (2, True))


class ThreeAFileTests(SmokeLogCase):
    def test_a_ready_section_file_reconciles_and_beats_the_log_and_the_report(self) -> None:
        builder = scenario()
        section = self.section(builder)
        path = self.directory / "three_a.json"
        path.write_text(json.dumps(section), encoding="utf-8")
        wrong = self.directory / "wrong.json"
        wrong_section = json.loads(json.dumps(section))
        wrong_section["delta_until_stop"]["auto_exposure"]["accepted"] = 77
        wrong.write_text(json.dumps({"three_a": wrong_section}), encoding="utf-8")
        code, payload, err = self.summary_json(builder, "--video-budget", str(wrong), "--three-a", str(path))
        self.assertEqual(code, 0, err)
        self.assertEqual(payload["three_a"]["reconciliation"]["verdict"], "ok", "явный --three-a главнее раздела из --video-budget")

    def test_the_section_may_sit_inside_a_report_and_a_file_without_it_is_an_error(self) -> None:
        builder = scenario()
        nested = self.directory / "nested.json"
        nested.write_text(json.dumps({"report": {"three_a": self.section(builder)}}), encoding="utf-8")
        code, payload, _ = self.summary_json(builder, "--three-a", str(nested))
        self.assertEqual((code, payload["three_a"]["reconciliation"]["verdict"]), (0, "ok"))
        empty = self.directory / "empty.json"
        empty.write_text("{}", encoding="utf-8")
        code, _, err = self.summary_json(builder, "--three-a", str(empty))
        self.assertEqual((code, "нет раздела three_a" in err), (2, True))
        broken = self.directory / "broken.json"
        broken.write_text("{не json", encoding="utf-8")
        self.assertEqual(self.summary_json(builder, "--three-a", str(broken))[0], 2)

    def test_without_any_source_there_is_no_reconciliation(self) -> None:
        code, payload, _ = self.summary_json(scenario())
        self.assertEqual((code, payload["three_a"]["reconciliation"]), (0, None))


if __name__ == "__main__":
    unittest.main()
