"""Источники счётчиков для ``summary``: отчёт ``video-budget`` из сохранённого вывода смоука и раздел ``three_a``.

    summary J [--video-budget R.json] [--three-a FILE] [--smoke-log run.txt]

``--smoke-log`` — сохранённый вывод ``device-smoke.sh`` (``... 2>&1 | tee run.txt``). Из него достаются ДВА документа:

  * результат сценария ``video-budget`` (раздел ``denoiser`` и прочее): строка ``FASTICAMERA_RESULT {json}``, длинный результат
    строками-частями ``FASTICAMERA_RESULT_PART`` (сборка — ``smoke_result_parts``, тот же разбор, что у ожидания результата в
    ``smoke_wait``) или строка вердикта ``сценарий video-budget прошёл: {json}``, которую печатает сам ``smoke_wait``;
  * раздел ``three_a`` — из строк ``FASTICAMERA_DETAIL {"scenario":"video-budget","stage":"detail_three_a","part":N,"parts":M,
    "items":[…]}``: элементы всех частей, слитые по ключам верхнего уровня, дают JSON раздела. Части приходят не по порядку, с
    дублями и вперемешку с чужими стадиями; полнота проверяется (``part`` = 1..``parts``, ``parts`` одно у всех): неполно —
    ``VideoBudgetReportError`` (код выхода 2), а не молчаливо урезанный раздел.

Явные ``--video-budget`` и ``--three-a`` (готовый JSON раздела или отчёт, где он вложен) главнее того, что нашлось в логе.
Есть любой источник — сверка выполняется (нет раздела — ``not_compared`` с причиной); нет ни одного — сверки нет.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

import smoke_result_parts
import smoke_wait
from flight_recorder_counter_windows import find_section
from flight_recorder_denoise_summary import VideoBudgetReportError
from flight_recorder_exposure_summary import load_video_budget_sections

SCENARIO = "video-budget"
THREE_A_STAGE = "detail_three_a"
SECTION_SEARCH_DEPTH = 3
# Строка вердикта, которую печатает ``smoke_wait.main`` при успехе: ``сценарий <имя> прошёл: <json>`` (формат — в ``smoke_wait``).
VERDICT_PREFIX = f"сценарий {SCENARIO} прошёл: "


@dataclass(frozen=True)
class SummarySources:
    """Что сверять: разделы отчёта и признак «источник задан» (по нему сверка с причиной «нет раздела»)."""

    denoiser: dict | None
    three_a: dict | None
    compare: bool


def _read_lines(path: Path) -> list[str]:
    try:
        return path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError as error:
        raise VideoBudgetReportError(f"лог смоука {path} не читается: {error}") from error


def _result_of_line(line: str, collector: smoke_result_parts.ResultPartsCollector) -> dict | None:
    """Результат ``video-budget`` из строки лога: однострочный, собранный из частей или из строки вердикта; иначе ``None``."""
    payload = smoke_wait.extract_result_payload(line)
    if payload is None:
        try:
            payload = collector.feed(line)
        except smoke_result_parts.ResultPartsError as error:
            raise VideoBudgetReportError(f"лог смоука: {error}") from error
    if payload is None and line.startswith(VERDICT_PREFIX):
        payload = line[len(VERDICT_PREFIX) :].strip()
    if payload is None:
        return None
    try:
        result = json.loads(payload)
    except json.JSONDecodeError:
        return None  # битая строка чужого сценария или обрезанная копия: следующая копия результата дополнит
    return result if isinstance(result, dict) and result.get("scenario") == SCENARIO else None


def _three_a_events(lines: list[str]) -> list[dict]:
    """Строки ``FASTICAMERA_DETAIL`` стадии ``detail_three_a`` сценария ``video-budget`` (чужие стадии и битые строки пропущены)."""
    events = []
    for line in lines:
        position = line.find(smoke_wait.DETAIL_LINE_MARKER)
        if position < 0:
            continue
        try:
            event = json.loads(line[position + len(smoke_wait.DETAIL_LINE_MARKER) :].strip())
        except json.JSONDecodeError:
            continue
        if isinstance(event, dict) and event.get("scenario") == SCENARIO and event.get("stage") == THREE_A_STAGE:
            events.append(event)
    return events


def merge_three_a_parts(events: list[dict]) -> dict | None:
    """Раздел ``three_a`` из частей ``detail_three_a``; ``None`` — частей нет; неполные или противоречивые — ``VideoBudgetReportError``."""
    if not events:
        return None
    totals = {event.get("parts") for event in events}
    if len(totals) != 1 or not isinstance(next(iter(totals)), int) or isinstance(next(iter(totals)), bool) or next(iter(totals)) < 1:
        raise VideoBudgetReportError(f"части detail_three_a называют разное или неверное число частей: {sorted(map(str, totals))}")
    total = next(iter(totals))
    by_part: dict[int, list] = {}
    for event in events:
        number, items = event.get("part"), event.get("items")
        if isinstance(number, bool) or not isinstance(number, int) or not 1 <= number <= total or not isinstance(items, list):
            raise VideoBudgetReportError(f"часть detail_three_a с неверным номером или без items: part={number!r} из {total}")
        if number in by_part and by_part[number] != items:
            raise VideoBudgetReportError(f"часть {number} detail_three_a пришла с разным содержимым")
        by_part[number] = items
    missing = [number for number in range(1, total + 1) if number not in by_part]
    if missing:
        raise VideoBudgetReportError(
            f"части detail_three_a неполны: нет {', '.join(map(str, missing))} из {total} (пришло {sorted(by_part)}); раздел three_a не собран"
        )
    section: dict = {}
    for number in sorted(by_part):
        for item in by_part[number]:
            if not isinstance(item, dict):
                raise VideoBudgetReportError(f"элемент части {number} detail_three_a не объект JSON")
            section.update(item)
    return section


def load_smoke_log(path: Path) -> tuple[dict | None, dict | None]:
    """``(denoiser, three_a)`` из сохранённого вывода смоука; нет ни результата, ни частей ``detail_three_a`` — ``VideoBudgetReportError``."""
    lines = _read_lines(path)
    collector = smoke_result_parts.ResultPartsCollector()
    result = None
    for line in lines:
        found = _result_of_line(line, collector)
        if found is not None and result is None:
            result = found  # первая дошедшая копия результата (эхо результата повторяет его)
    three_a = merge_three_a_parts(_three_a_events(lines))
    if result is None and three_a is None:
        incomplete = collector.incomplete_report()
        raise VideoBudgetReportError(
            f"в логе смоука {path} нет ни результата сценария {SCENARIO} (FASTICAMERA_RESULT / FASTICAMERA_RESULT_PART / строка вердикта), "
            f"ни строк FASTICAMERA_DETAIL {THREE_A_STAGE}" + (f"; {incomplete}" if incomplete else "")
        )
    denoiser = None if result is None else find_section(result, "denoiser", SECTION_SEARCH_DEPTH)
    return denoiser, three_a


def load_three_a_file(path: Path) -> dict:
    """Готовый JSON раздела ``three_a`` (после слияния частей) либо отчёт, где он вложен."""
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise VideoBudgetReportError(f"файл раздела three_a {path} не читается: {error}") from error
    except json.JSONDecodeError as error:
        raise VideoBudgetReportError(f"файл раздела three_a {path} не JSON: {error}") from error
    if isinstance(document, dict) and ("before" in document or "at_stop" in document):
        return document
    nested = find_section(document, "three_a", SECTION_SEARCH_DEPTH)
    if nested is None:
        raise VideoBudgetReportError(f"в файле {path} нет раздела three_a (ни самого раздела с before/at_stop, ни вложенного three_a)")
    return nested


def resolve_summary_sources(video_budget: Path | None, smoke_log: Path | None, three_a_file: Path | None) -> SummarySources:
    """Собирает разделы из трёх возможных источников; явные файлы главнее лога смоука."""
    denoiser = three_a = None
    if smoke_log is not None:
        denoiser, three_a = load_smoke_log(smoke_log)
    if video_budget is not None:
        report_denoiser, report_three_a = load_video_budget_sections(video_budget)
        denoiser = report_denoiser if report_denoiser is not None else denoiser
        three_a = report_three_a if report_three_a is not None else three_a
    if three_a_file is not None:
        three_a = load_three_a_file(three_a_file)
    return SummarySources(denoiser, three_a, compare=any(source is not None for source in (video_budget, smoke_log, three_a_file)))
