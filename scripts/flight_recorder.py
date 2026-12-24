#!/usr/bin/env python3
"""Инструмент агента на ПК для «чёрного ящика» камеры (план user/flight-recorder/, решения E7, E8, FR8).

    flight_recorder.py pull [--serial S] [--package dev.fasticamera] [--dest DIR] [--with-video]
    flight_recorder.py summary <журнал> [--video-budget ОТЧЁТ.json] [--smoke-log ВЫВОД_СМОУКА.txt] [--three-a РАЗДЕЛ.json] [--json]
    flight_recorder.py current <журнал>... [--discharge-sign negative|positive] [--json]
    flight_recorder.py anomalies <журнал> [--thresholds FILE] [--limit N] [--json]
    flight_recorder.py at <журнал> (--file-time СЕК [--video FILE --frame-out PNG] | --seq N) [--window-ms 100] [--json]
    flight_recorder.py reconcile <журнал> --video FILE [--thresholds FILE] [--json]
    flight_recorder.py scene-reconcile <журнал сцены> --scene КАТАЛОГ_СЦЕНЫ [--json]
    flight_recorder.py zones <журнал> --stage S --field F (--file-time СЕК | --seq N | --series) [--variant V] [--json]
    flight_recorder.py zones <журнал> --view plastic (--file-time СЕК | --seq N) [--variant V] [--json]
    flight_recorder.py lost <журнал> [--frames N] [--json]
    flight_recorder.py time <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--json]
    flight_recorder.py stab <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]
    flight_recorder.py denoise <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--min-history N] [--json]
    flight_recorder.py exposure <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]
    flight_recorder.py white <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]
    flight_recorder.py focus <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]
    flight_recorder.py table <журнал | папка прогона> [--frames A..B | --seq A..B | --time ОТ..ДО] [--columns СПИСОК] [--limit N] [--csv ФАЙЛ] [--json ФАЙЛ]
    flight_recorder.py table --list-columns
    flight_recorder.py inputs <журнал> [--scene КАТАЛОГ_СЦЕНЫ] [--kind ВИД] [--limit N] [--json]
    flight_recorder.py stab-export <журнал> (--from СЕК --to СЕК | --seq-from N --seq-to N) --out ВЫРЕЗКА.jsonl [--json]
    flight_recorder.py stab-replay <журнал> [--instance N] [--json] [--tolerances ...] [--spec-override F] [--frames-out F] [--warm-up-ms N] [--no-memory-restore]

Агент не читает журнал целиком: каждая команда отвечает коротко (счётчики, первые N аномалий, одна цепочка кадра).
Только стандартная библиотека Python и внешние ``adb``/``ffprobe``/``ffmpeg``.

Коды выхода: 0 — готово; 1 — расхождения (reconcile), цепочка кадра не найдена (at), проблемы переноса (pull);
2 — журнал/видео не читается или нет устройства/инструмента; 3 — схема журнала не 1, не 2 и не 3; 64 — неверный вызов.

Схема 3 (sim-05, «входы сцены»): у каждой строки журнала (кроме ``header``/``footer``) есть сквозной номер ``n`` — дыра в нём внутри файла
значит потерянную запись (``summary`` показывает дыры, ``anomalies`` называет кадры потерь по ``journal_records_lost``); записи-входы
человека и датчиков пишутся всегда, пока журнал включён (FR108); команда ``inputs`` (модули ``flight_recorder_inputs``,
``flight_recorder_inputs_scene``) читает их по возрастанию ``n``: номер, время, вид, кадр (``after`` или последний ``camera_frame`` до
входа по ``n``), причина (``journal_file_start`` — состояние в силе, повторённое в начале файла), с ``--scene`` — номер кадра в сцене и
«разгон / полезная часть». Перечень видов-входов — файл ``flight_recorder_input_kinds.json`` (порождает и сверяет Rust-тест
``crates/frame-journal/tests/input_kinds_json.rs``; обновление: ``FASTICAMERA_UPDATE_INPUT_KINDS=1``); модуль ``flight_recorder_input_kinds``
читает его, второго списка в Python нет. Потери и сквозные номера — ``flight_recorder_losses``. Журнал схем 1–2 входов не содержит:
``inputs`` отвечает «входов в журнале нет (схема N)» кодом 1. Число отсчётов ``gyro_samples``: ``count`` в схеме 3, ``n`` в схемах 1–2 —
инструмент берёт длину массива ``ts`` (``flight_recorder_stab``).

Журнал записи сцены (схема 2, без видеофайла): ``summary``, ``anomalies`` и ``at --seq`` читают его так же, как журнал видео; сверка кадров
сцены с журналом — ``scene-reconcile`` (модули ``flight_recorder_scene``, ``flight_recorder_scene_reconcile``). Смена камеры посреди сцены
(события ``scene_stream_changed`` / ``scene_stream_ended``): ``flight_recorder_scene_switch`` (разбор, строки ``summary``, объяснение разрыва на
стыке в ``anomalies``) и ``flight_recorder_scene_switch_reconcile`` (справка и проверки ``scene-reconcile``).

Модули: чтение журнала — ``flight_recorder_log``; связь кадр↔пакет — ``flight_recorder_timeline``; команды —
``flight_recorder_{summary,anomalies,at,reconcile,pull,zones_cmd}`` (сводки шейдеров по зонам — ещё
``flight_recorder_zones`` и ``flight_recorder_zones_render``); слой «Speed & Encoder» (сессия 02): ``flight_recorder_speed``
(связи), ``..._speed_frames`` (числа кадра), ``flight_recorder_{lost,time}`` (команды ``lost``/``time``),
``..._speed_{at,anomalies,summary}``, ``flight_recorder_power`` (нагрев и батарея); слой «Stabilization & Gyro» (сессия 03):
``flight_recorder_stab`` (индекс слоя), ``..._stab_{report,render}`` (команда ``stab``), ``..._stab_{at,anomalies,summary}``,
``..._stab_export`` (``stab-export``), ``..._stab_replay`` (обёртка над crate ``stab-replay``); слои «Denoise & Motion» и
«Обработка и зум» (сессия 04): ``flight_recorder_denoise`` (индекс), ``..._denoise_join`` (склейка двух правд E35 и связи
сброса), ``..._denoise_{report,render}`` (команда ``denoise``), ``..._denoise_{at,anomalies,summary}``, ``..._denoise_zones``
(производные поля сводок и вид ``zones --view plastic``); слои «Exposure», «White Balance» и «Focus» (сессия 05, полоса three_a):
``flight_recorder_exposure`` (общий индекс трёх слоёв), ``..._exposure_chain`` (цепочка «замер → предложение → ворота → запрос →
кадр», задержка в кадрах, запрошено/применено), ``..._exposure_{report,render}`` (команда ``exposure``), ``flight_recorder_white``
и ``..._white_render`` (``white``), ``flight_recorder_focus`` и ``..._focus_render`` (``focus``), ``..._exposure_{at,summary,
reconcile}`` (разделы ``at``/``summary`` и сверка с раздела ``three_a`` отчёта video-budget), ``..._{exposure,white,focus}_anomalies``;
пороги — ``flight_recorder_thresholds.toml``.

Судьба кадра (sim-04d): ``flight_recorder_frame_fate`` (аномалия «кадр без судьбы» — есть ``camera_frame``, нет ни ``video_step``, ни
``frame_lost``, ни ``frame_discarded`` там, где шаг обязан быть; строка «судьба кадра» в ``at``), ``flight_recorder_discard`` (события
``frame_discarded`` — сознательные выбросы видеопути: сводка, справка в ``anomalies``, строка в ``lost``; причиной пропуска в сцене
не служат), ``flight_recorder_stab_key`` (ключ потока стабилизатора ``stab_input.stream``: смены и лишние смены, источник геометрии
``geometry.source``), ``flight_recorder_stop_tail`` (``stop_tail_timeout``: сколько миллисекунд не хватило файлу до границы стопа).

Таблица по кадрам (sim-12): команда ``table`` — ``flight_recorder_table`` (строки, судьба кадра, отрезок, итоги),
``..._table_columns`` (описание колонок данными), ``..._table_source`` (журнал или папка прогона симулятора), ``..._table_render``.

Раздача сцен по Wi-Fi (sim-05): ``flight_recorder_lan_share`` (события ``lan_share``: фаза ``off`` / ``serving`` / ``waiting_for_recording``,
открытые соединения и отданные байты; раздел ``lan_share`` в ``summary`` — время по фазам, последние и максимальные значения; справка в
``anomalies``: раздача — возможная причина просадок видео; у записей без раздачи раздела нет).

Ток батареи (доприёмка sim-04): ``flight_recorder_battery_current`` (записи ``battery_current`` раз в секунду, пока журнал включён: ток в мкА
со знаком вендора, напряжение, температура, зарядка и питание; раздел ``battery_current`` в ``summary`` — окна «идёт запись» и «записи нет»,
ток разряда (положительное число — РАЗРЯД), мощность, пометка «СРАВНИВАТЬ НЕЛЬЗЯ» при зарядке) и команда ``current`` (несколько журналов и
сводная таблица, ``flight_recorder_current_cmd``).
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from collections.abc import Sequence
from pathlib import Path
from typing import NoReturn, TextIO

import flight_recorder_config as config
from device_thermal_log import AdbRunner, ThermalLogError, find_device_serial
from flight_recorder_anomalies import Anomaly, analyze_journal, count_by_kind
from flight_recorder_at import attach_frame_png, locate_frame, locate_frame_by_seq, render_at_text
from flight_recorder_current_cmd import build_current_report, render_current_text
from flight_recorder_battery_current import SIGN_CLI_CHOICES
from flight_recorder_denoise_render import render_denoise_text
from flight_recorder_denoise_report import PER_FRAME as DENOISE_PER_FRAME
from flight_recorder_denoise_report import PER_SECOND as DENOISE_PER_SECOND
from flight_recorder_denoise_report import build_denoise_report
from flight_recorder_denoise_summary import VideoBudgetReportError
from flight_recorder_exposure_render import render_exposure_text
from flight_recorder_exposure_report import PER_FRAME as EXPOSURE_PER_FRAME
from flight_recorder_exposure_report import PER_SECOND as EXPOSURE_PER_SECOND
from flight_recorder_exposure_report import build_exposure_report
from flight_recorder_focus import build_focus_report
from flight_recorder_focus_render import render_focus_text
from flight_recorder_white import build_white_report
from flight_recorder_white_render import render_white_text
from flight_recorder_input_kinds import InputKindsError
from flight_recorder_inputs import DEFAULT_LIMIT as INPUTS_DEFAULT_LIMIT
from flight_recorder_inputs import InputsUsageError, build_inputs_report, render_inputs_text
from flight_recorder_log import Journal, JournalSchemaError, JournalUnreadable, read_journal
from flight_recorder_lost import build_lost_report
from flight_recorder_lost_render import render_lost_text
from flight_recorder_smoke_log import resolve_summary_sources
from flight_recorder_pull import PhoneFiles, PullError, pull_journals, render_pull_text, run_adb_subprocess
from flight_recorder_reconcile import reconcile, render_reconcile_text
from flight_recorder_scene_reconcile import SceneReconcileError, reconcile_scene, render_scene_reconcile_text
from flight_recorder_stab_export import build_stab_export, render_export_text
from flight_recorder_stab_render import render_stab_text
from flight_recorder_stab_replay import CommandRunner, add_replay_arguments, run_command_subprocess, run_stab_replay
from flight_recorder_stab_report import PER_FRAME, PER_SECOND, build_stab_report
from flight_recorder_summary import build_summary, render_summary_text
from flight_recorder_table import RangeSelection, TableProblem, build_table
from flight_recorder_table_columns import UnknownColumn, list_columns_text, select_columns
from flight_recorder_table_render import render_table_text, write_csv, write_json
from flight_recorder_table_source import read_table_input
from flight_recorder_time import TimeSelection, build_time_report, render_time_text
from flight_recorder_timeline import Timeline
from flight_recorder_video import VideoToolError, probe_video_packets
from flight_recorder_denoise_zones import PLASTIC_VIEW, is_derived_field
from flight_recorder_zones_cmd import (
    ZonesProblem,
    ZonesQuery,
    derived_series_by_second,
    plastic_of_frame,
    render_frame_text,
    render_plastic_text,
    render_series_text,
    series_by_second,
    zones_of_frame,
)

DEFAULT_ANOMALY_LIMIT = 40
DEFAULT_WINDOW_MS = 100.0
DEFAULT_TABLE_ROWS = 30  # сколько строк таблицы кадров печатается на экран


class UsageError(Exception):
    """Неверный вызов командной строки (код выхода 64)."""


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:  # argparse по умолчанию выходит с кодом 2, у нас неверный вызов = 64
        raise UsageError(message)


def build_parser() -> argparse.ArgumentParser:
    parser = _Parser(description="Чёрный ящик камеры: инструмент агента на ПК")
    sub = parser.add_subparsers(dest="command", required=True, parser_class=_Parser)

    pull = sub.add_parser("pull", help="выгрузить журналы с телефона (ничего на телефоне не удаляет)")
    pull.add_argument("--serial", default=None, help="серийник телефона (иначе ANDROID_SERIAL или единственный подходящий)")
    pull.add_argument("--package", default=config.DEFAULT_PACKAGE)
    pull.add_argument("--dest", type=Path, default=config.DEFAULT_DESTINATION)
    pull.add_argument("--with-video", action="store_true", help="забрать и видео с тем же именем из DCIM/Camera")
    pull.add_argument("--json", action="store_true")

    summary = sub.add_parser("summary", help="короткая сводка журнала")
    summary.add_argument("journal", type=Path)
    summary.add_argument("--video-budget", type=Path, default=None, help="отчёт сценария video-budget (JSON с разделами denoiser и/или three_a): сверка журнала со старыми счётчиками шумодава и автоматики 3A")
    summary.add_argument("--smoke-log", type=Path, default=None, help="сохранённый вывод device-smoke.sh (video-budget): из него берутся результат (раздел denoiser) и раздел three_a из частей FASTICAMERA_DETAIL detail_three_a")
    summary.add_argument("--three-a", type=Path, default=None, help="готовый JSON раздела three_a (слитые части detail_three_a); главнее раздела из --video-budget и --smoke-log")
    summary.add_argument("--thresholds", type=Path, default=None)
    summary.add_argument("--json", action="store_true")

    current = sub.add_parser("current", help="ток батареи (battery_current) по одному или нескольким журналам: окна «идёт запись» и «записи нет», таблица")
    current.add_argument("journals", type=Path, nargs="+", help="журналы в нужном порядке (сцена и видео — в таблицу в том же порядке)")
    current.add_argument("--discharge-sign", choices=sorted(SIGN_CLI_CHOICES), default=None, help="знак тока платформы при разряде: negative — как в документации Android, positive — инвертирован вендором (иначе берётся из записей или определяется по показаниям на батарее)")
    current.add_argument("--json", action="store_true")

    anomalies = sub.add_parser("anomalies", help="аномалии: по строке на каждую")
    anomalies.add_argument("journal", type=Path)
    anomalies.add_argument("--thresholds", type=Path, default=None, help="свой файл порогов (перекрывает умолчания)")
    anomalies.add_argument("--limit", type=int, default=DEFAULT_ANOMALY_LIMIT, help="сколько печатать (0 = все)")
    anomalies.add_argument("--json", action="store_true")

    at = sub.add_parser("at", help="время в видеофайле (или номер кадра камеры) -> кадр и все его записи")
    at.add_argument("journal", type=Path)
    at_key = at.add_mutually_exclusive_group(required=True)
    at_key.add_argument("--file-time", type=float, default=None, help="секунды от начала видеофайла (у журнала видео)")
    at_key.add_argument("--seq", type=int, default=None, help="номер кадра камеры (seq): единственный ключ журнала сцены, у видео — кадр без пакета")
    at.add_argument("--video", type=Path, default=None)
    at.add_argument("--frame-out", type=Path, default=None, help="куда положить PNG кадра (нужен --video)")
    at.add_argument("--window-ms", type=float, default=DEFAULT_WINDOW_MS)
    at.add_argument("--thresholds", type=Path, default=None)
    at.add_argument("--json", action="store_true")

    scene_reconcile = sub.add_parser("scene-reconcile", help="сверка кадров сцены (main-*.frames.jsonl) с записями camera_frame журнала сцены один к одному")
    scene_reconcile.add_argument("journal", type=Path)
    scene_reconcile.add_argument("--scene", type=Path, required=True, help="каталог сцены (с main-*.frames.jsonl)")
    scene_reconcile.add_argument("--json", action="store_true")

    reconcile_parser = sub.add_parser("reconcile", help="сверка пакетов видеофайла с журналом один к одному")
    reconcile_parser.add_argument("journal", type=Path)
    reconcile_parser.add_argument("--video", type=Path, required=True)
    reconcile_parser.add_argument("--thresholds", type=Path, default=None)
    reconcile_parser.add_argument("--json", action="store_true")

    zones = sub.add_parser("zones", help="сводка шейдера: сетка зон одного поля для кадра или ряд по секундам файла; --view plastic — вид «пластик»")
    zones.add_argument("journal", type=Path)
    zones.add_argument("--stage", default=None, help="стадия сводки (например video_tail); обязательна без --view")
    zones.add_argument("--field", default=None, help="поле сводки (например clipped_px) или производное поле шумодава (accepted_d2_mean); обязательно без --view")
    zones.add_argument("--view", choices=(PLASTIC_VIEW,), default=None, help="готовый вид вместо --stage/--field: plastic — средний d2 принятых ячеек и чистка яркости по зонам")
    zones.add_argument("--variant", default=None, help="вариант шейдера, если у кадра несколько сводок стадии")
    which = zones.add_mutually_exclusive_group(required=True)
    which.add_argument("--file-time", type=float, default=None, help="секунды от начала видеофайла")
    which.add_argument("--seq", type=int, default=None, help="номер кадра камеры")
    which.add_argument("--series", action="store_true", help="сумма поля по секундам файла за весь журнал")
    zones.add_argument("--thresholds", type=Path, default=None)
    zones.add_argument("--json", action="store_true")

    lost = sub.add_parser("lost", help="по каждому потерянному кадру: что делали видеокарта, процессор, кодер и запись в файл рядом")
    lost.add_argument("journal", type=Path)
    lost.add_argument("--frames", type=int, default=None, help="кадров камеры по обе стороны от потерянного (иначе lost_window_frames из порогов)")
    lost.add_argument("--thresholds", type=Path, default=None)
    lost.add_argument("--json", action="store_true")

    time_parser = sub.add_parser("time", help="куда ушло время: стадии, p50/p95/max, доли периода, потери и нагрев за отрезок")
    time_parser.add_argument("journal", type=Path)
    time_parser.add_argument("--from", dest="file_from", type=float, default=None, help="начало отрезка, секунды видеофайла")
    time_parser.add_argument("--to", dest="file_to", type=float, default=None, help="конец отрезка, секунды видеофайла")
    time_parser.add_argument("--seq-from", type=int, default=None, help="первый кадр камеры отрезка (seq)")
    time_parser.add_argument("--seq-to", type=int, default=None, help="последний кадр камеры отрезка (seq)")
    time_parser.add_argument("--thresholds", type=Path, default=None)
    time_parser.add_argument("--json", action="store_true")

    stab = sub.add_parser("stab", help="движение камеры и поправка стабилизатора: по секундам файла или по кадрам")
    _add_segment_arguments(stab)
    stab.add_argument("--per", choices=(PER_SECOND, PER_FRAME), default=PER_SECOND, help="строка отчёта: секунда файла (умолчание) или кадр")
    stab.add_argument("--json", action="store_true")

    denoise = sub.add_parser("denoise", help="шумодав: сбросы памяти с причинами и частотой, история, совмещение, связи со сменой зума/объектива")
    _add_segment_arguments(denoise)
    denoise.add_argument("--per", choices=(DENOISE_PER_SECOND, DENOISE_PER_FRAME), default=DENOISE_PER_SECOND, help="строка отчёта: секунда файла (умолчание) или кадр")
    denoise.add_argument("--min-history", type=int, default=None, help="история короче стольких кадров — «короткая» (умолчание denoise_short_history_frames из порогов)")
    denoise.add_argument("--json", action="store_true")

    for name, help_text in (
        ("exposure", "экспозиция: замер, цель, применённое камерой, цепочка запроса с задержкой в кадрах, расхождения запрошенного и применённого"),
        ("white", "белое: применённое рендером (mired, duv), цель, переход, происхождение и слежение движка, оценка камеры"),
        ("focus", "фокус: состояния AF, линза, дистанция, триггеры и их исходы"),
    ):
        layer_parser = sub.add_parser(name, help=help_text)
        _add_segment_arguments(layer_parser)
        layer_parser.add_argument("--per", choices=(EXPOSURE_PER_SECOND, EXPOSURE_PER_FRAME), default=EXPOSURE_PER_SECOND, help="строка отчёта: секунда файла (умолчание) или кадр")
        layer_parser.add_argument("--json", action="store_true")

    table = sub.add_parser("table", help="таблица по кадрам: судьба, экспозиция, белое, фокус, шумодав, стабилизатор, времена; итоги по отрезку")
    table.add_argument("journal", type=Path, nargs="?", help="журнал *.jsonl или папка прогона симулятора")
    table_range = table.add_mutually_exclusive_group()
    table_range.add_argument("--frames", default=None, help="номера кадров материала A..B (как у play; только папка прогона)")
    table_range.add_argument("--seq", default=None, help="номера кадров камеры A..B")
    table_range.add_argument("--time", default=None, help="секунды от первого кадра таблицы ОТ..ДО")
    table.add_argument("--columns", default=None, help="имена колонок или групп через запятую (иначе обзор)")
    table.add_argument("--list-columns", action="store_true", help="описание всех колонок")
    table.add_argument("--limit", type=int, default=DEFAULT_TABLE_ROWS, help="строк на экран (0 = все); файлы получают все")
    table.add_argument("--csv", type=Path, default=None, help="записать строки таблицы в CSV")
    table.add_argument("--json", type=Path, default=None, help="записать отчёт (строки и итоги) в JSON-файл")
    table.add_argument("--thresholds", type=Path, default=None)

    inputs = sub.add_parser("inputs", help="входы журнала (схема 3) по возрастанию n: вид, кадр, причина, содержимое; с --scene — кадр в сцене и разгон")
    inputs.add_argument("journal", type=Path)
    inputs.add_argument("--scene", type=Path, default=None, help="каталог сцены: добавить номер кадра в сцене и «разгон / полезная часть»")
    inputs.add_argument("--kind", default=None, help="только этот вид: полное имя (action/record_start), поле k (action) или подвид (record_start)")
    inputs.add_argument("--limit", type=int, default=INPUTS_DEFAULT_LIMIT, help="сколько печатать (0 = все)")
    inputs.add_argument("--json", action="store_true")

    stab_export = sub.add_parser("stab-export", help="вырезка отрезка журнала для повтора/тюнинга стабилизатора на ПК")
    _add_segment_arguments(stab_export)
    stab_export.add_argument("--out", type=Path, required=True, help="куда записать вырезку (журнал того же формата)")
    stab_export.add_argument("--json", action="store_true")

    stab_replay = sub.add_parser("stab-replay", help="повтор стабилизатора на ПК по журналу (обёртка над crate stab-replay)")
    add_replay_arguments(stab_replay)
    return parser


def _add_segment_arguments(parser: argparse.ArgumentParser) -> None:
    """Журнал, отрезок (время видеофайла ИЛИ номера кадров) и файл порогов — общие у ``stab`` и ``stab-export``."""
    parser.add_argument("journal", type=Path)
    parser.add_argument("--from", dest="file_from", type=float, default=None, help="начало отрезка, секунды видеофайла")
    parser.add_argument("--to", dest="file_to", type=float, default=None, help="конец отрезка, секунды видеофайла")
    parser.add_argument("--seq-from", type=int, default=None, help="первый кадр камеры отрезка (seq)")
    parser.add_argument("--seq-to", type=int, default=None, help="последний кадр камеры отрезка (seq)")
    parser.add_argument("--thresholds", type=Path, default=None)


def _emit(out: TextIO, as_json: bool, payload: dict, text: str) -> None:
    out.write((json.dumps(payload, ensure_ascii=False) if as_json else text) + "\n")


def _load_journal(path: Path) -> Journal:
    return read_journal(path.expanduser())


# ---- команды ----


def run_summary(args: argparse.Namespace, out: TextIO) -> int:
    thresholds = config.load_thresholds(args.thresholds)
    sources = resolve_summary_sources(
        None if args.video_budget is None else args.video_budget.expanduser(),
        None if args.smoke_log is None else args.smoke_log.expanduser(),
        None if args.three_a is None else args.three_a.expanduser(),
    )
    summary = build_summary(
        _load_journal(args.journal), thresholds, denoiser_report=sources.denoiser, three_a_report=sources.three_a, compare_three_a=sources.compare
    )
    _emit(out, args.json, summary, render_summary_text(summary))
    return config.EXIT_OK


def _format_anomaly(anomaly: Anomaly) -> str:
    file_part = "file ?" if anomaly.file_time_us is None else f"file {anomaly.file_time_us / 1e6:.3f}s"
    journal_part = "j ?" if anomaly.journal_seconds is None else f"j{anomaly.journal_seconds:+.3f}s"
    frame_part = f"seq={'?' if anomaly.seq is None else anomaly.seq}"
    if anomaly.sensor_ns is not None:
        frame_part += f" sensor_ns={anomaly.sensor_ns}"
    prehistory = " [предыстория]" if anomaly.prehistory else ""
    return f"{file_part} | {journal_part} | {frame_part} | {anomaly.kind}: {anomaly.text}{prehistory}"


def run_current(args: argparse.Namespace, out: TextIO) -> int:
    forced = None if args.discharge_sign is None else SIGN_CLI_CHOICES[args.discharge_sign]
    report = build_current_report([_load_journal(path) for path in args.journals], forced)
    _emit(out, args.json, report, render_current_text(report))
    return config.EXIT_OK


def run_anomalies(args: argparse.Namespace, out: TextIO) -> int:
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = analyze_journal(journal, Timeline(journal, thresholds), thresholds)
    found = report.anomalies
    warnings = [*journal.warnings, *report.warnings]
    shown = found if args.limit == 0 else found[: args.limit]
    payload = {
        "file": str(journal.path),
        "total": len(found),
        "by_kind": count_by_kind(found),
        "shown": len(shown),
        "anomalies": [anomaly.to_json() for anomaly in shown],
        "warnings": warnings,
    }
    by_kind = ", ".join(f"{kind}={count}" for kind, count in sorted(payload["by_kind"].items()))
    lines = [f"Аномалий: {len(found)}" + (f" ({by_kind})" if by_kind else "")]
    lines.extend(_format_anomaly(anomaly) for anomaly in shown)
    if len(found) > len(shown):
        lines.append(f"... показано {len(shown)} из {len(found)} (--limit 0 — все)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in warnings)
    _emit(out, args.json, payload, "\n".join(lines))
    return config.EXIT_OK


def run_at(args: argparse.Namespace, out: TextIO) -> int:
    if (args.video is None) != (args.frame_out is None):
        raise UsageError("--video и --frame-out нужны вместе (кадр вынимается из видео в PNG)")
    if args.seq is not None and args.video is not None:
        raise UsageError("--video и --frame-out работают только с --file-time: кадр из видео вынимается по времени файла")
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    timeline = Timeline(journal, thresholds)
    if args.seq is not None:
        result = locate_frame_by_seq(journal, timeline, thresholds, args.seq, args.window_ms)
    else:
        result = locate_frame(journal, timeline, thresholds, args.file_time, args.window_ms)
    if args.video is not None:
        tolerance = config.pts_tolerance_for(journal.header, thresholds)  # тот же выбор допуска, что у reconcile
        if tolerance.warning is not None:
            result["warnings"].append(tolerance.warning)
        attach_frame_png(result, args.video.expanduser(), args.frame_out.expanduser(), tolerance.tolerance_us)
    _emit(out, args.json, result, render_at_text(result, journal))
    return config.EXIT_PROBLEMS if result["problems"] else config.EXIT_OK


def run_reconcile(args: argparse.Namespace, out: TextIO) -> int:
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    file_packets = probe_video_packets(args.video.expanduser())
    result = reconcile(journal, Timeline(journal, thresholds), file_packets, thresholds)
    _emit(out, args.json, result, render_reconcile_text(result, thresholds.reconcile_report_limit))
    return config.EXIT_OK if result["ok"] else config.EXIT_PROBLEMS


def run_scene_reconcile(args: argparse.Namespace, out: TextIO) -> int:
    journal = _load_journal(args.journal)
    result = reconcile_scene(journal, args.scene.expanduser())
    _emit(out, args.json, result, render_scene_reconcile_text(result))
    return config.EXIT_OK if result["ok"] else config.EXIT_PROBLEMS


def run_zones(args: argparse.Namespace, out: TextIO) -> int:
    if args.view is not None:
        if args.stage is not None or args.field is not None or args.series:
            raise UsageError("--view не сочетается с --stage/--field/--series: вид сам берёт нужные стадии кадра (--file-time или --seq)")
    elif args.stage is None or args.field is None:
        raise UsageError("нужны --stage и --field (или готовый вид: --view plastic)")
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    timeline = Timeline(journal, thresholds)
    if args.view is not None:
        result = plastic_of_frame(journal, timeline, thresholds, file_time_s=args.file_time, seq=args.seq, variant=args.variant)
        _emit(out, args.json, result, render_plastic_text(result))
        return config.EXIT_OK
    query = ZonesQuery(stage=args.stage, field=args.field, variant=args.variant)
    if args.series:
        series = (derived_series_by_second if is_derived_field(args.stage, args.field) else series_by_second)(journal, timeline, query)
        _emit(out, args.json, series, render_series_text(series))
    else:
        frame = zones_of_frame(journal, timeline, thresholds, query, file_time_s=args.file_time, seq=args.seq)
        _emit(out, args.json, {key: value for key, value in frame.items() if key != "table"}, render_frame_text(frame))
    return config.EXIT_OK


def run_lost(args: argparse.Namespace, out: TextIO) -> int:
    if args.frames is not None and args.frames < 0:
        raise UsageError("--frames не может быть отрицательным")
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = build_lost_report(journal, Timeline(journal, thresholds), thresholds, args.frames)
    _emit(out, args.json, report, render_lost_text(report))
    return config.EXIT_OK


def _selection_of(args: argparse.Namespace) -> TimeSelection:
    """Отрезок из аргументов: время видеофайла ИЛИ номера кадров, не оба сразу."""
    by_file = args.file_from is not None or args.file_to is not None
    by_seq = args.seq_from is not None or args.seq_to is not None
    if by_file and by_seq:
        raise UsageError("отрезок задаётся ИЛИ временем файла (--from/--to), ИЛИ номерами кадров (--seq-from/--seq-to), не обоими")
    return TimeSelection(args.file_from, args.file_to, args.seq_from, args.seq_to)


def run_time(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = build_time_report(journal, Timeline(journal, thresholds), thresholds, selection)
    _emit(out, args.json, report, render_time_text(report))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_stab(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    thresholds = config.load_thresholds(args.thresholds)  # файл порогов проверяется и здесь: опечатка в ключе — ошибка, а не молчание
    journal = _load_journal(args.journal)
    report = build_stab_report(journal, Timeline(journal, thresholds), selection, args.per)
    _emit(out, args.json, report, render_stab_text(report))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_denoise(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    if args.min_history is not None and args.min_history < 1:
        raise UsageError("--min-history должен быть не меньше 1")
    thresholds = config.load_thresholds(args.thresholds)
    min_history = thresholds.denoise_short_history_frames if args.min_history is None else args.min_history
    journal = _load_journal(args.journal)
    report = build_denoise_report(journal, Timeline(journal, thresholds), thresholds, selection, args.per, min_history)
    _emit(out, args.json, report, render_denoise_text(report, thresholds.denoise_report_row_limit))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_exposure(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = build_exposure_report(journal, Timeline(journal, thresholds), thresholds, selection, args.per)
    _emit(out, args.json, report, render_exposure_text(report, thresholds.exposure_report_row_limit))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_white(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = build_white_report(journal, Timeline(journal, thresholds), thresholds, selection, args.per)
    _emit(out, args.json, report, render_white_text(report, thresholds.exposure_report_row_limit))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_focus(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = build_focus_report(journal, Timeline(journal, thresholds), thresholds, selection, args.per)
    _emit(out, args.json, report, render_focus_text(report, thresholds.exposure_report_row_limit))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_stab_export(args: argparse.Namespace, out: TextIO) -> int:
    selection = _selection_of(args)
    thresholds = config.load_thresholds(args.thresholds)
    journal = _load_journal(args.journal)
    report = build_stab_export(journal, Timeline(journal, thresholds), thresholds, selection, args.out.expanduser())
    _emit(out, args.json, report, render_export_text(report))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def _range_of(flag: str, text: str | None, number: type) -> tuple | None:
    """``A..B`` двумя числами ``number`` с ``A <= B``; флаг не задан — ``None``."""
    if text is None:
        return None
    first, separator, last = text.partition("..")
    try:
        bounds = (number(first), number(last)) if separator else None
    except ValueError:
        bounds = None
    if bounds is None or not bounds[0] <= bounds[1]:
        raise UsageError(f"{flag}: нужно ОТ..ДО с ОТ не больше ДО, а получено «{text}»")
    return bounds


def run_table(args: argparse.Namespace, out: TextIO) -> int:
    if args.list_columns:
        out.write(list_columns_text() + "\n")
        return config.EXIT_OK
    if args.journal is None:
        raise UsageError("нужен журнал или папка прогона (или --list-columns)")
    if args.limit < 0:
        raise UsageError("--limit не может быть отрицательным")
    selection = RangeSelection(
        _range_of("--frames", args.frames, int), _range_of("--seq", args.seq, int), _range_of("--time", args.time, float)
    )
    try:
        columns = select_columns(args.columns)
    except UnknownColumn as error:
        raise UsageError(str(error)) from error
    thresholds = config.load_thresholds(args.thresholds)
    report = build_table(read_table_input(args.journal), thresholds, selection, columns)
    for path, write in ((args.csv, write_csv), (args.json, write_json)):
        if path is None:
            continue
        try:
            write(report, path.expanduser())
        except OSError as error:
            raise TableProblem(f"{path} не записывается: {error}") from error
    out.write(render_table_text(report, args.limit) + "\n")
    return config.EXIT_OK


def run_inputs(args: argparse.Namespace, out: TextIO) -> int:
    journal = _load_journal(args.journal)
    scene_directory = None if args.scene is None else args.scene.expanduser()
    report = build_inputs_report(journal, scene_directory, args.kind, args.limit)
    _emit(out, args.json, report, render_inputs_text(report))
    return config.EXIT_PROBLEMS if report["problems"] else config.EXIT_OK


def run_pull(args: argparse.Namespace, out: TextIO, run_adb: AdbRunner, environment: dict[str, str]) -> int:
    serial = args.serial or find_device_serial(run_adb, environment)  # нет телефона — ThermalLogError (код 2)
    phone = PhoneFiles(run_adb, serial, args.package)
    rows = pull_journals(phone, args.dest.expanduser(), with_video=args.with_video, report=lambda line: print(line, file=sys.stderr))
    _emit(out, args.json, {"files": [row.to_json() for row in rows]}, render_pull_text(rows))
    return config.EXIT_PROBLEMS if any(row.problem for row in rows) else config.EXIT_OK


def main(
    argv: Sequence[str] | None = None,
    *,
    run_adb: AdbRunner = run_adb_subprocess,
    run_command: CommandRunner = run_command_subprocess,
    out: TextIO | None = None,
    err: TextIO | None = None,
    environment: dict[str, str] | None = None,
) -> int:
    out = sys.stdout if out is None else out
    err = sys.stderr if err is None else err
    env = dict(os.environ) if environment is None else environment
    try:
        args = build_parser().parse_args(argv)
        if args.command == "pull":
            return run_pull(args, out, run_adb, env)
        if args.command == "stab-replay":  # вывод и код выхода у crate свои: out не нужен
            return run_stab_replay(args, err, run_command)
        handlers = {
            "summary": run_summary,
            "current": run_current,
            "anomalies": run_anomalies,
            "at": run_at,
            "reconcile": run_reconcile,
            "scene-reconcile": run_scene_reconcile,
            "zones": run_zones,
            "lost": run_lost,
            "time": run_time,
            "stab": run_stab,
            "denoise": run_denoise,
            "exposure": run_exposure,
            "white": run_white,
            "focus": run_focus,
            "inputs": run_inputs,
            "table": run_table,
            "stab-export": run_stab_export,
        }
        return handlers[args.command](args, out)
    except (UsageError, InputsUsageError) as error:
        print(f"неверный вызов: {error}", file=err)
        return config.EXIT_USAGE
    except JournalSchemaError as error:
        print(f"отказ: {error}", file=err)
        return config.EXIT_UNSUPPORTED_SCHEMA
    except (JournalUnreadable, SceneReconcileError, InputKindsError, VideoToolError, config.ThresholdsError, ThermalLogError, VideoBudgetReportError) as error:
        print(f"ошибка: {error}", file=err)
        return config.EXIT_UNREADABLE
    except TableProblem as error:  # пустой отрезок или выбор, которого этот вход не поддерживает
        print(f"проблема: {error}", file=err)
        return config.EXIT_PROBLEMS
    except ZonesProblem as error:  # нет кадра, стадии или поля, либо выбор неоднозначен
        print(f"проблема: {error}", file=err)
        return config.EXIT_PROBLEMS
    except PullError as error:  # телефон есть, но журналов/каталога нет или скачивание не удалось
        print(f"ошибка: {error}", file=err)
        return config.EXIT_PROBLEMS


if __name__ == "__main__":
    sys.exit(main())
