"""Тесты сборки длинного результата из строк ``FASTICAMERA_RESULT_PART`` (транспорт частей)."""

from __future__ import annotations

import json
import sys
import unittest
import zlib
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS_DIR))

import smoke_result_parts  # noqa: E402  (путь к scripts/ добавлен строкой выше)
import smoke_wait  # noqa: E402

REFERENCE_FIXTURE = SCRIPTS_DIR / "tests" / "fixtures" / "smoke" / "result_parts_reference.json"
"""Эталон, общий с Rust: фиксированный JSON и строки, которые выдаёт издатель
(``crates/fasticamera-app/src/result_parts_tests.rs``; регенерация описана там же)."""

LOGCAT_MAX_TEXT_BYTES = 4000
"""Лимит текста записи logcat (``logging/record.rs``)."""

LOGCAT_PREFIX = "  1792957061.123  4242  4242 I Fasticamera: "
"""Начало строки ``logcat -v epoch``, как её печатает телефон."""


def logcat_line(text: str) -> str:
    return f"{LOGCAT_PREFIX}{text}\n"


def split_into_part_lines(json_text: str, fragment_chars: int) -> list[str]:
    """Нарезка по протоколу для тестов с разными формами потока (Rust-издатель сверяется эталоном)."""
    fragments = [json_text[start : start + fragment_chars] for start in range(0, len(json_text), fragment_chars)]
    raw = json_text.encode("utf-8")
    group_id = f"{zlib.crc32(raw):08x}"
    return [
        smoke_result_parts.PART_MARKER
        + json.dumps({"id": group_id, "i": index, "n": len(fragments), "len": len(raw), "d": fragment}, ensure_ascii=False)
        for index, fragment in enumerate(fragments)
    ]


def hello_payload(message: str = "ы") -> dict:
    report = {
        "build": {"crate_version": "0.1.0", "git_revision": "8459f12abcd0", "abi": "arm64-v8a", "debug_assertions": True},
        "abi": "arm64-v8a",
        "build_type": "debug",
        "log_filter": "debug",
        "log_write_failures": 0,
        "long_text": message,
    }
    return {"scenario": "hello", "status": "passed", "report": report}


def long_hello_json() -> str:
    """Отчёт `hello` заведомо длиннее одной записи logcat, с русским текстом, кавычками и слешами."""
    text = 'сводка «video» путь C:\\clips "один"\n' * 400
    return json.dumps(hello_payload(text), ensure_ascii=False)


def part_log_lines(json_text: str, fragment_chars: int = 1200) -> list[str]:
    return [logcat_line(part) for part in split_into_part_lines(json_text, fragment_chars)]


class ReferenceFixtureTest(unittest.TestCase):
    """Контракт Rust ↔ python: сборщик из строк издателя получает ровно исходный JSON."""

    def setUp(self) -> None:
        self.fixture = json.loads(REFERENCE_FIXTURE.read_text(encoding="utf-8"))

    def test_reference_lines_assemble_into_the_reference_json(self) -> None:
        collector = smoke_result_parts.ResultPartsCollector()
        results = [collector.feed(logcat_line(line)) for line in self.fixture["lines"]]
        self.assertEqual(results[:-1], [None] * (len(results) - 1), "до последней части результата нет")
        self.assertEqual(results[-1], self.fixture["json"], "байт-в-байт тот же JSON")
        self.assertEqual(json.loads(results[-1])["scenario"], "video")

    def test_reference_lines_fit_a_logcat_record_and_are_multipart(self) -> None:
        self.assertGreaterEqual(len(self.fixture["lines"]), 3)
        for line in self.fixture["lines"]:
            self.assertLessEqual(len(line.encode("utf-8")), LOGCAT_MAX_TEXT_BYTES)

    def test_reference_lines_in_reverse_order_assemble_too(self) -> None:
        collector = smoke_result_parts.ResultPartsCollector()
        results = [collector.feed(logcat_line(line)) for line in reversed(self.fixture["lines"])]
        self.assertEqual(results[-1], self.fixture["json"])


class EvaluateStreamPartsTest(unittest.TestCase):
    """Сборка внутри ожидания результата: вердикт тот же, что у однострочного результата."""

    def assert_passed_with_full_report(self, verdict: smoke_wait.SmokeVerdict, json_text: str) -> None:
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_OK, verdict.message)
        self.assertIn(json_text, verdict.message, "в вердикте тот же отчёт целиком")

    def test_parts_in_order_give_the_same_verdict_as_one_line(self) -> None:
        json_text = long_hello_json()
        lines = part_log_lines(json_text)
        self.assertGreater(len(lines), 2)
        self.assert_passed_with_full_report(smoke_wait.evaluate_stream(lines, "hello"), json_text)

    def test_parts_out_of_order_assemble(self) -> None:
        json_text = long_hello_json()
        lines = part_log_lines(json_text)
        shuffled = [lines[2], lines[0], *lines[3:], lines[1]]
        self.assert_passed_with_full_report(smoke_wait.evaluate_stream(shuffled, "hello"), json_text)

    def test_echo_duplicates_do_not_confuse_the_collector(self) -> None:
        json_text = long_hello_json()
        lines = part_log_lines(json_text)
        # Эхо ×3: целая группа повторяется; дубли приходят и до завершения первой копии.
        stream = [lines[0], lines[0], lines[1], *lines, *lines]
        self.assert_passed_with_full_report(smoke_wait.evaluate_stream(stream, "hello"), json_text)

    def test_parts_between_foreign_lines_and_stages_assemble(self) -> None:
        json_text = long_hello_json()
        lines = part_log_lines(json_text)
        foreign = logcat_line("fasticamera::runtime: что-то посторонее")
        stage = logcat_line('FASTICAMERA_STAGE {"scenario":"hello","stage":"progress"}')
        other_result = logcat_line('FASTICAMERA_RESULT {"scenario":"panic","status":"panicked"}')
        stream = [foreign, lines[0], stage, foreign, other_result, lines[1], foreign, *lines[2:]]
        self.assert_passed_with_full_report(smoke_wait.evaluate_stream(stream, "hello"), json_text)

    def test_part_lost_in_the_first_copy_is_filled_by_the_echo_copy(self) -> None:
        json_text = long_hello_json()
        lines = part_log_lines(json_text)
        first_copy_without_part_one = [lines[0], *lines[2:]]
        stream = [*first_copy_without_part_one, logcat_line("шум"), *lines]
        self.assert_passed_with_full_report(smoke_wait.evaluate_stream(stream, "hello"), json_text)

    def test_lost_part_is_an_explicit_failure_naming_the_part(self) -> None:
        lines = part_log_lines(long_hello_json())
        stream = [lines[0], *lines[2:]]
        verdict = smoke_wait.evaluate_stream(stream, "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_NO_RESULT)
        self.assertIn(f"не хватает части 1 из {len(lines)}", verdict.message)

    def test_wrong_checksum_is_an_explicit_failure(self) -> None:
        json_text = long_hello_json()
        parts = split_into_part_lines(json_text, 1200)
        record = json.loads(parts[1][len(smoke_result_parts.PART_MARKER) :])
        record["d"] = "Ы" + record["d"][1:]  # та же длина в символах, другой текст
        parts[1] = smoke_result_parts.PART_MARKER + json.dumps(record, ensure_ascii=False)
        verdict = smoke_wait.evaluate_stream([logcat_line(part) for part in parts], "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_SCENARIO_FAILED)
        self.assertRegex(verdict.message, "(контрольная сумма|длина) не сошлась")

    def test_wrong_total_length_is_an_explicit_failure(self) -> None:
        json_text = long_hello_json()
        parts = split_into_part_lines(json_text, 1200)
        broken = []
        for part in parts:
            record = json.loads(part[len(smoke_result_parts.PART_MARKER) :])
            record["len"] += 1
            broken.append(logcat_line(smoke_result_parts.PART_MARKER + json.dumps(record, ensure_ascii=False)))
        verdict = smoke_wait.evaluate_stream(broken, "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_SCENARIO_FAILED)
        self.assertIn("длина не сошлась", verdict.message)

    def test_part_that_is_not_json_is_an_explicit_failure(self) -> None:
        lines = part_log_lines(long_hello_json())
        stream = [lines[0], logcat_line(smoke_result_parts.PART_MARKER + "{oops"), *lines[1:]]
        verdict = smoke_wait.evaluate_stream(stream, "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_SCENARIO_FAILED)
        self.assertIn("часть результата не JSON", verdict.message)

    def test_part_with_wrong_fields_is_an_explicit_failure(self) -> None:
        bad = smoke_result_parts.PART_MARKER + json.dumps({"id": "00000000", "i": 5, "n": 3, "len": 10, "d": "x"})
        verdict = smoke_wait.evaluate_stream([logcat_line(bad)], "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_SCENARIO_FAILED)
        self.assertIn("невозможными числами", verdict.message)

    def test_parts_of_one_group_contradicting_each_other_fail(self) -> None:
        parts = split_into_part_lines(long_hello_json(), 1200)
        record = json.loads(parts[1][len(smoke_result_parts.PART_MARKER) :])
        record["n"] += 1
        stream = [logcat_line(parts[0]), logcat_line(smoke_result_parts.PART_MARKER + json.dumps(record))]
        verdict = smoke_wait.evaluate_stream(stream, "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_SCENARIO_FAILED)
        self.assertIn("противоречат", verdict.message)

    def test_edge_whitespace_and_crlf_around_the_line_do_not_matter(self) -> None:
        json_text = long_hello_json()
        parts = split_into_part_lines(json_text, 1200)
        stream = [f"{LOGCAT_PREFIX}{part}   \r\n" for part in parts]
        self.assert_passed_with_full_report(smoke_wait.evaluate_stream(stream, "hello"), json_text)

    def test_assembled_result_goes_through_the_same_scenario_check(self) -> None:
        payload = hello_payload("ы" * 5000)
        payload["report"]["abi"] = "x86_64"
        lines = part_log_lines(json.dumps(payload, ensure_ascii=False))
        verdict = smoke_wait.evaluate_stream(lines, "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_SCENARIO_FAILED)
        self.assertIn("abi='x86_64'", verdict.message)

    def test_finished_foreign_group_echo_is_not_reported_as_incomplete(self) -> None:
        foreign_json = json.dumps({"scenario": "panic", "status": "panicked", "pad": "я" * 3000}, ensure_ascii=False)
        foreign = part_log_lines(foreign_json)
        # Чужая группа собралась целиком, а потом её эхо пришло с потерей: «не хватает части» тут ложь.
        stream = [*foreign, *foreign[:1]]
        verdict = smoke_wait.evaluate_stream(stream, "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_NO_RESULT)
        self.assertNotIn("не хватает", verdict.message)

    def test_part_marker_is_not_mistaken_for_the_one_line_result(self) -> None:
        line = logcat_line(smoke_result_parts.PART_MARKER + '{"id":"x"}')
        self.assertIsNone(smoke_wait.extract_result_payload(line))

    def test_one_line_result_still_works(self) -> None:
        payload = hello_payload()
        line = logcat_line(f"FASTICAMERA_RESULT {json.dumps(payload)}")
        verdict = smoke_wait.evaluate_stream([line], "hello")
        self.assertEqual(verdict.exit_code, smoke_wait.EXIT_OK, verdict.message)


if __name__ == "__main__":
    unittest.main()
