"""Чтение журнала чёрного ящика (JSON Lines, схемы v1, v2 и v3) с честной обработкой обрывов.

Правила чтения (решения E7/E8 и бриф сессии 01):
  * обрезанная последняя строка (убитое приложение) — читаем всё до обрыва, предупреждаем «журнал оборван»;
  * нет записи ``footer`` — предупреждаем «журнал оборван (нет итога)»;
  * ``schema`` не 1, 2 и не 3 — отказ (``JournalSchemaError``), а не попытка угадать формат;
  * неизвестный вид ``k`` или имя события не роняет разбор: запись сохраняется и считается в сводке;
  * записи с ``t`` раньше ``header.started_ns`` — предыстория (до нажатия «Запись»), помечаются.
"""

from __future__ import annotations

import json
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

from flight_recorder_config import INPUTS_SINCE_SCHEMA, SUPPORTED_SCHEMAS

# Виды записей схемы v1. Всё остальное — «неизвестный вид» (вперёд-совместимость): хранится и считается.
KNOWN_KINDS = frozenset(
    {
        "header",
        "camera_frame",
        # «Время железа» (sim-11): кадр, получивший ответы видеокарты, и что с ними стало.
        "answers_taken",
        # «Время железа»: кадры обмена о белой между движком и рендером.
        "white_exchange",
        "answer_fate",
        # Основа (sim-11): цветовое пространство экрана — на первом кадре каждого файла и при смене.
        "screen_color",
        "video_step",
        "video_step_gpu",
        "encoder_submit",
        "muxer_packet",
        "screen_tick",
        "screen_presented",
        "event",
        "action",
        "shader_summary",
        # Основа (сессия 02, FR24): показание монитора нагрева и батареи.
        "power_sample",
        # Основа (доприёмка sim-04): ток и напряжение батареи раз в секунду, пока журнал включён (отдельный вид, не power_sample).
        "battery_current",
        # Слой speed_encoder (сессия 02, FR27): шаг по стадиям, показ кодеру, пакет кодера, запись в файл, подсказка системе.
        "video_step_cpu",
        "encoder_present",
        "encoder_output",
        "muxer_write",
        "performance_hint",
        # Слой stabilization (сессия 03): подача кадров стабилизатору, его решения, сырые отсчёты гироскопа.
        "stab_config",
        "stab_input",
        "stab_frame",
        "gyro_samples",
        "stab_control",
        "stab_grid",
        # Слои denoise («Denoise & Motion») и processing_zoom (сессия 04): кадр шумодава, вердикт совмещения на видеокарте,
        # смена параметров обработки, план зума, смена плана и смена потока.
        "denoise_frame",
        "denoise_align",
        "processing_params",
        "zoom_plan",
        "zoom_plan_changed",
        "stream_change",
        # Слои exposure, white и focus (сессия 05; общая полоса three_a): экспозиция (кадр обработки, замер, ворота предложения,
        # запрос с номером, снятие точки, кадр с эхом номера), белое (кадр, состояние, оценка HAL) и фокус (кадр, состояние).
        "ae_frame",
        "ae_metering",
        "ae_proposal_review",
        "ae_request",
        "ae_point_released",
        "exposure_frame",
        "white_frame",
        "white_state",
        "white_hint",
        "focus_frame",
        "focus_state",
        # Основа схемы 3 (sim-05): записи-входы человека и датчиков. Перечень входов целиком — ``flight_recorder_input_kinds``.
        "settings_change",
        "settings_state",
        "look_recipe",
        "sensor_delivery",
        "footer",
    }
)


class JournalUnreadable(Exception):
    """Файла нет, он пуст или в нём нет читаемого заголовка (код выхода 2)."""


class JournalSchemaError(Exception):
    """``schema`` журнала не поддерживается (код выхода 3)."""


def int_field(record: dict, name: str) -> int | None:
    """Целое поле записи или ``None``. ``bool`` (это тоже ``int`` в Python) и дробные значения не принимаются."""
    value = record.get(name)
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    return value


def str_field(record: dict, name: str) -> str | None:
    value = record.get(name)
    return value if isinstance(value, str) else None


@dataclass
class Journal:
    """Прочитанный журнал: заголовок, итог (если есть), записи в порядке файла и всё, что пошло не так."""

    path: Path
    header: dict
    footer: dict | None
    records: list[dict]
    warnings: list[str] = field(default_factory=list)
    tail_truncated: bool = False
    bad_line_numbers: list[int] = field(default_factory=list)

    @property
    def started_ns(self) -> int | None:
        return int_field(self.header, "started_ns")

    @property
    def schema(self) -> int | None:
        """Схема журнала из заголовка (после ``read_journal`` это одна из ``SUPPORTED_SCHEMAS``)."""
        return int_field(self.header, "schema")

    @property
    def has_ordinals_and_inputs(self) -> bool:
        """Схема 3 и новее: у строк есть сквозной номер ``n``, а входы человека и датчиков записаны (E134)."""
        schema = self.schema
        return schema is not None and schema >= INPUTS_SINCE_SCHEMA

    @property
    def is_scene(self) -> bool:
        """Журнал записи сцены (схема 2, ``header.mode = "scene"``): видеофайла у такой записи нет."""
        return self.header.get("mode") == "scene"

    @property
    def scene_id(self) -> str | None:
        """Номер сцены из ``header.scene.scene_id``; у журнала видео и при порче заголовка — ``None``."""
        scene = self.header.get("scene")
        return str_field(scene, "scene_id") if isinstance(scene, dict) else None

    @property
    def is_complete(self) -> bool:
        """Есть итог (штатное завершение) и последняя строка не обрезана."""
        return self.footer is not None and not self.tail_truncated

    def is_prehistory(self, record: dict) -> bool:
        """Запись сделана ДО старта записи видео (предыстория из памяти, E6)."""
        started = self.started_ns
        time_ns = int_field(record, "t")
        return started is not None and time_ns is not None and time_ns < started

    def kind_counts(self) -> Counter[str]:
        """Число записей по видам (заголовок и итог не входят: они не «записи потока»)."""
        return Counter(str(record.get("k", "?")) for record in self.records)

    def unknown_kinds(self) -> Counter[str]:
        return Counter({kind: count for kind, count in self.kind_counts().items() if kind not in KNOWN_KINDS})

    def journal_seconds(self, time_ns: int) -> float | None:
        """Время записи относительно начала записи видео (``header.started_ns``), секунды."""
        started = self.started_ns
        return None if started is None else (time_ns - started) / 1e9


def _parse_line(text: str) -> dict | None:
    """Строка → объект JSON или ``None``, если это не объект JSON."""
    try:
        parsed = json.loads(text)
    except json.JSONDecodeError:
        return None
    return parsed if isinstance(parsed, dict) else None


def read_journal(path: Path) -> Journal:
    """Читает журнал целиком в память (чтение — работа инструмента, агент сам файл не читает)."""
    try:
        raw_text = path.read_text(encoding="utf-8", errors="replace")
    except OSError as error:
        raise JournalUnreadable(f"журнал {path} не читается: {error}") from error
    numbered_lines = [(number, line) for number, line in enumerate(raw_text.split("\n"), start=1) if line.strip()]
    if not numbered_lines:
        raise JournalUnreadable(f"журнал {path} пуст")

    header_number, header_text = numbered_lines[0]
    header = _parse_line(header_text)
    if header is None or header.get("k") != "header":
        raise JournalUnreadable(f"в {path} первая строка ({header_number}) не заголовок журнала")
    schema = header.get("schema")
    if schema not in SUPPORTED_SCHEMAS:
        supported = ", ".join(str(version) for version in SUPPORTED_SCHEMAS)
        raise JournalSchemaError(f"схема журнала {schema!r}; инструмент понимает схемы {supported}")

    journal = Journal(path=path, header=header, footer=None, records=[])
    last_number = numbered_lines[-1][0]
    missing_time = 0
    for number, text in numbered_lines[1:]:
        record = _parse_line(text)
        if record is None:
            if number == last_number and len(numbered_lines) > 1:
                # Обрезанная строка бывает только в конце файла (запись оборвалась на полуслове).
                journal.tail_truncated = True
            else:
                journal.bad_line_numbers.append(number)
            continue
        kind = record.get("k")
        if kind == "footer":
            journal.footer = record
            continue
        if kind == "header":
            journal.bad_line_numbers.append(number)  # второй заголовок — признак склейки/порчи
            continue
        if int_field(record, "t") is None:
            missing_time += 1
            continue
        journal.records.append(record)
    _add_warnings(journal, missing_time)
    return journal


def _add_warnings(journal: Journal, missing_time: int) -> None:
    if journal.tail_truncated:
        journal.warnings.append("журнал оборван: последняя строка обрезана, прочитано до обрыва")
    if journal.footer is None:
        journal.warnings.append("журнал оборван (нет итога)")
    if journal.bad_line_numbers:
        shown = ", ".join(str(number) for number in journal.bad_line_numbers[:5])
        more = "" if len(journal.bad_line_numbers) <= 5 else f" и ещё {len(journal.bad_line_numbers) - 5}"
        journal.warnings.append(f"нечитаемых строк: {len(journal.bad_line_numbers)} (строки {shown}{more}), пропущены")
    if missing_time:
        journal.warnings.append(f"записей без поля t: {missing_time}, пропущены")
    prehistory = sum(1 for record in journal.records if journal.is_prehistory(record))
    if prehistory:
        journal.warnings.append(f"предыстория (до начала записи): {prehistory} записей, помечены")
