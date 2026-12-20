#!/usr/bin/env python3
"""Перенос сцен и серий RAW с телефона на ПК: докачка, проверка бинарём, удаление на телефоне после проверки.

Запись бывает двух видов (поле ``version`` манифеста ``series.json``): сцена (версия 2, каталог ``raw-scenes``) и
серия (версия 1, каталог ``raw-series`` ушедшей сборки REC; понимается, если найдена на телефоне). Запись неизвестной
версии не переносится и не удаляется с телефона.

    python3 scripts/raw_series_pull.py list [--package dev.fasticamera] [--transport auto|app|direct|adb] [--host АДРЕС[:ПОРТ]]
    python3 scripts/raw_series_pull.py pull [--package dev.fasticamera.debug] [--dest ~/fasticamera-captures/raw-scenes]
                                           [--last | --name ID ...] [--include-unfinished] [--keep-on-phone]
                                           [--checker путь] [--transport auto|app|direct|adb] [--host АДРЕС[:ПОРТ]]
                                           [--streams N] [--port-base P]
    python3 scripts/raw_series_pull.py probe [--package dev.fasticamera] [--host АДРЕС[:ПОРТ]] [--seconds S] [--streams N]

Способ общения с телефоном (``--transport``, по умолчанию ``auto``):
  * ``app`` — приложение само раздаёт сцены по домашней сети (тумблер «Share Scenes», протокол ``/v1`` на порту 47110):
    список, манифесты, файлы с докачкой (``Range``) и удаление идут по сети, adb не нужен вовсе. Телефон ищется так:
    ``--host`` → запомненный адрес (``~/.cache/fasticamera/``) → перебор частной подсети ПК исходящими TCP (не больше
    4 с; файрвол ПК входящие режет, поэтому ни broadcast, ни mDNS). Свой телефон узнаётся по ``/v1/info``; чужой пакет,
    другая версия протокола или два телефона сразу — ошибка с объяснением, а не молчаливый выбор. Пока на телефоне
    пишется новая RAW-сцена, раздача файлов ждёт (съёмка главнее): скрипт ждёт тоже и один раз пишет об этом. Обрыв —
    переподключение и докачка с принятого места в пределах окна (30 с), потом честная ошибка (скачанное сохранено);
  * ``direct`` / ``adb`` — прежний путь: списки и удаление через adb, байты прямым TCP по Wi-Fi мимо adb
    (``--transport direct``, ~28-40 МБ/с против 7-14 у adb) или ``adb exec-out`` (работает и по кабелю);
  * ``auto`` — приложение раздаёт → ``app``; не раздаёт → прежний путь (``direct``, при отсутствии Wi-Fi у телефона —
    ``adb``) с одной строкой о причине. Нет ни приложения, ни adb-телефона — код 2.
Файлы одной записи качаются параллельно (``--streams``, большие первыми). Безопасность раздачи не защищается: только
домашняя сеть. Команда ``probe`` меряет потолок канала тем же сервером (``/v1/probe``): среднее без первой секунды
разгона, минимум и максимум за секунду, байты каждого потока. Суммы CRC32C файлов считает быстрый ``raw-series-crc32c``
(рядом с ``raw-series-check``, собирается той же командой); нет его — медленный Python и строка об этом.

Без ``--last`` и ``--name`` забираются все закрытые записи. Порядок для каждой записи (удаление на телефоне — в самом
конце и только если всё прошло):
  1. прочитать ``series.json`` на телефоне; запись без итога (``in_progress``) пропускается (флаг ``--include-unfinished``);
  2. скачать каждый файл каталога во временный ``<dest>/.incoming/<id>`` с докачкой: недокачанный файл лежит как
     ``<имя>.part`` и при повторном запуске продолжается с места остановки, целые файлы второй раз не качаются;
     через приложение файлы крупнее 32 МиБ качаются частями сразу всеми потоками (``raw_series_pull_pieces``);
  3. сверить размер и (для файлов из ``files`` манифеста) CRC32C;
  4. проверить запись бинарём ``raw-series-check`` (ЕДИНСТВЕННЫЙ источник правды о годности, логика не дублируется);
  5. годна — переложить в ``<dest>/<id>`` и удалить каталог на телефоне (если не ``--keep-on-phone``).
Оборванная запись (без итога) на телефоне не удаляется никогда.

Коды выхода: 0 — все записи годны и перенесены (или пропущены осознанно); 1 — были проблемы (негодная запись, не
сошлись размеры, обрыв связи, мало места, ошибка adb или приложения); 2 — нет устройства (ни приложения в сети, ни
adb-телефона) или инструмента проверки; 64 — неверный
вызов; 130 — Ctrl+C (скачанное сохранено, повторный запуск продолжит). Никаких ``uninstall`` и ``pm clear``: они
стирают каталог с ещё не перенесёнными записями.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn

from device_thermal_log import AdbResult, AdbRunner
from raw_series_pull_common import (
    AdbStreamer,
    Clock,
    FileTransport,
    PullError,
    Reporter,
    format_bytes,
    format_duration,
    format_rate,
)
from raw_series_pull_app_discovery import NoPhoneError
from raw_series_pull_app_settings import AppServices
from raw_series_pull_config import (
    CHECKER_BINARY_RELATIVE,
    CHECKER_BUILD_COMMAND,
    CHECKER_EXIT_PROBLEMS,
    CHECKER_EXIT_USABLE,
    DEFAULT_DESTINATION,
    DEFAULT_PACKAGE,
    DEFAULT_PORT_BASE,
    DEFAULT_STREAMS,
    DISK_RESERVE_BYTES,
    EXIT_INTERRUPTED,
    EXIT_NO_DEVICE_OR_TOOL,
    EXIT_OK,
    EXIT_PROBLEMS,
    EXIT_USAGE,
    INCOMING_DIRECTORY_NAME,
    MAX_STREAMS,
    MIN_STREAMS,
    PARTIAL_SUFFIX,
    PROBE_DEFAULT_SECONDS,
    PROBE_DEFAULT_STREAMS,
    TRANSPORT_ADB,
    TRANSPORT_APP,
    TRANSPORT_AUTO,
    TRANSPORT_DIRECT,
)
from raw_series_pull_crc import BinaryCrc32c, Crc32cCalculator, crc32c_of_file, locate_crc_binary
from raw_series_pull_direct import ListenerLauncher, launch_adb_listener
from raw_series_pull_download import FetchKind, ResumableFileDownloader, TransferProgress
from raw_series_pull_parallel import FileJob, fetch_files_in_parallel
from raw_series_pull_phone import (  # ``PhoneRecords`` — adb-реализация контракта записей; имя доступно как ``pull.PhoneRecords``
    InspectedRecord,
    PhoneRecords,  # noqa: F401
    Selection,
    inspect_records,
    select_records,
)
from raw_series_pull_pieces import received_in_pieces
from raw_series_pull_session import Backend, explicit_host_of, open_backend, run_probe_command
from raw_series_pull_store import PhoneRecordStore
from raw_series_pull_manifest import (
    FileSeal,
    SeriesRow,
    expected_file_names,
    file_seals,
)


@dataclass(frozen=True)
class CheckerVerdict:
    """Ответ проверяющего бинаря: код выхода и JSON из stdout (как есть)."""

    exit_code: int
    report_text: str


Checker = Callable[[Path], CheckerVerdict]
"""Проверка каталога записи на ПК. В тестах подставляется фейк; настоящая — ``make_binary_checker``."""


class CheckerUnavailable(RuntimeError):
    """Нет проверяющего бинаря (не собрался или ``--checker`` указывает в пустоту): код выхода 2."""


@dataclass
class PullOptions:
    package: str = DEFAULT_PACKAGE
    destination: Path = field(default_factory=lambda: DEFAULT_DESTINATION)
    include_unfinished: bool = False
    keep_on_phone: bool = False


def local_file_sizes(directory: Path) -> dict[str, int]:
    """Размеры целых файлов каталога (недокачанные ``.part`` не считаются)."""
    return {
        entry.name: entry.stat().st_size
        for entry in directory.iterdir()
        if entry.is_file() and not entry.name.endswith(PARTIAL_SUFFIX)
    }


def describe_size_mismatch(phone: dict[str, int], local: dict[str, int]) -> str | None:
    """Пустое значение — размеры совпали; иначе человекочитаемое описание первого расхождения."""
    for name, phone_size in sorted(phone.items()):
        if name not in local:
            return f"файла {name} нет на ПК"
        if local[name] != phone_size:
            return f"{name}: на телефоне {phone_size} Б, на ПК {local[name]} Б"
    extra = sorted(set(local) - set(phone))
    if extra:
        return f"на ПК лишний файл {extra[0]}"
    return None


def already_downloaded_bytes(incoming_directory: Path, phone_sizes: dict[str, int]) -> int:
    """Сколько из файлов записи уже лежит во временном каталоге (целые и недокачанные): их заново не качать."""
    total = 0
    if not incoming_directory.is_dir():
        return 0
    for name, phone_size in phone_sizes.items():
        for candidate in (incoming_directory / name, incoming_directory / (name + PARTIAL_SUFFIX)):
            if candidate.is_file():
                total += min(candidate.stat().st_size, phone_size)
                break
        else:  # файл качали по частям: длина его данных — не «принято», правду знает карта
            total += received_in_pieces(incoming_directory, name, phone_size)
    return total


@dataclass(frozen=True)
class TransferPlan:
    """Что делать с одной записью: где она, какие файлы на телефоне, их печати из манифеста, качать ли."""

    item: InspectedRecord
    phone_sizes: dict[str, int]
    seals: dict[str, FileSeal]
    needs_pull: bool


class SeriesTransfer:
    """Перенос записей: оркестрация шагов. Ввод-вывод (adb, файлы, проверка, часы) приходит снаружи."""

    def __init__(
        self,
        phone: PhoneRecordStore,
        checker: Checker,
        options: PullOptions,
        report: Reporter,
        transport: FileTransport,
        streams: int,
        clock: Clock,
        crc32c: Crc32cCalculator = crc32c_of_file,
    ) -> None:
        self._phone = phone
        self._checker = checker
        self._options = options
        self._report = report
        self._transport = transport
        self._streams = streams
        self._clock = clock
        self._crc32c = crc32c
        self._received_bytes = 0
        self._started_at = clock()

    def run(self, selection: Selection) -> list[SeriesRow]:
        chosen = select_records(inspect_records(self._phone), selection)
        plans: list[TransferPlan] = []
        for item in chosen:
            if item.manifest is None:
                continue  # причина уже в строке таблицы
            try:
                plan = self._plan(item)
            except PullError as error:
                self._fail(item.row, str(error))
                continue
            if plan is not None:
                plans.append(plan)
        self._ensure_free_space(plans)
        for plan in plans:
            try:
                self._transfer(plan)
            except PullError as error:
                self._fail(plan.item.row, str(error))
            except OSError as error:
                self._fail(plan.item.row, f"ошибка диска ПК: {error}")
        self._report_overall_speed()
        return [item.row for item in chosen]

    @staticmethod
    def _fail(row: SeriesRow, message: str) -> None:
        row.note = message
        row.problem = True

    def _plan(self, item: InspectedRecord) -> TransferPlan | None:
        """Решает, что делать с записью: ``None`` — пропустить; иначе план с размерами файлов на телефоне."""
        row, manifest = item.row, item.manifest or {}
        if not row.supported:
            row.note = "не перенесена и не удалена на телефоне"
            return None
        if row.unfinished and not self._options.include_unfinished:
            row.note = "пропущена: ещё пишется или оборвана (нужен --include-unfinished)"
            return None
        sizes = self._phone.file_sizes(item.location)
        missing = [name for name in expected_file_names(manifest) if name not in sizes]
        if missing:
            raise PullError(f"на телефоне нет файла {missing[0]}, записанного в манифесте; запись не тронута")
        row.size = format_bytes(sum(sizes.values()))
        needs_pull = not (self._options.destination / item.location.record_id).exists()
        return TransferPlan(item, sizes, file_seals(manifest), needs_pull)

    def _ensure_free_space(self, plans: list[TransferPlan]) -> None:
        """Останавливает перенос ДО первого скачивания, если на ПК не хватает места (с запасом). Скачанное не считается."""
        needed = 0
        for plan in plans:
            if plan.needs_pull:
                incoming = self._incoming_directory(plan.item.location.record_id)
                needed += sum(plan.phone_sizes.values()) - already_downloaded_bytes(incoming, plan.phone_sizes)
        if needed <= 0:
            return
        self._options.destination.mkdir(parents=True, exist_ok=True)
        free = shutil.disk_usage(self._options.destination).free
        if free < needed + DISK_RESERVE_BYTES:
            raise PullError(
                f"на ПК мало места: нужно {format_bytes(needed)} + запас {format_bytes(DISK_RESERVE_BYTES)}, "
                f"свободно {format_bytes(free)}"
            )

    def _incoming_directory(self, record_id: str) -> Path:
        return self._options.destination / INCOMING_DIRECTORY_NAME / record_id

    def _transfer(self, plan: TransferPlan) -> None:
        row, record_id = plan.item.row, plan.item.location.record_id
        destination = self._options.destination / record_id
        if plan.needs_pull:
            candidate = self._download(plan)
        else:
            candidate = destination
            row.note = "уже на ПК"
            mismatch = describe_size_mismatch(plan.phone_sizes, local_file_sizes(candidate))
            if mismatch:
                raise PullError(f"каталог на ПК уже есть, но отличается от телефона ({mismatch}); не перезаписан")
        verdict = self._checker(candidate)
        if verdict.exit_code != CHECKER_EXIT_USABLE:
            row.valid = "нет" if verdict.exit_code == CHECKER_EXIT_PROBLEMS else "не читается"
            if plan.needs_pull:
                self._place(candidate, destination)
                row.transferred = "да (негодная, лежит на ПК)"
            raise PullError(
                f"проверка вернула код {verdict.exit_code}; на телефоне НЕ удалена. {self._redownload_hint(plan)} "
                f"Отчёт проверки: {verdict.report_text.strip()[:300]}"
            )
        row.valid = "да"
        if plan.needs_pull:
            self._place(candidate, destination)
        row.transferred = "да"
        self._delete_on_phone_if_allowed(plan)

    def _redownload_hint(self, plan: TransferPlan) -> str:
        """Как скачать запись заново: повтор той же команды упрётся в «уже на ПК», пока каталог на месте."""
        record_id = plan.item.location.record_id
        return (
            f"Скачать заново: удалите каталог {self._options.destination / record_id} "
            f"и повторите команду pull --name {record_id}."
        )

    def _delete_on_phone_if_allowed(self, plan: TransferPlan) -> None:
        """Удаление на телефоне: только после успешной проверки; оборванную запись не удаляем никогда."""
        row = plan.item.row
        if row.unfinished:
            row.note = (row.note + "; " if row.note else "") + "оборванная запись на телефоне не удаляется никогда"
        elif self._options.keep_on_phone:
            row.note = (row.note + "; " if row.note else "") + "оставлена на телефоне (--keep-on-phone)"
        else:
            self._phone.delete(plan.item.location)
            row.deleted_on_phone = "да"

    def _download(self, plan: TransferPlan) -> Path:
        """Скачивает файлы записи в ``.incoming/<id>`` с докачкой; обрыв оставляет скачанное на месте."""
        record_id, row = plan.item.location.record_id, plan.item.row
        incoming = self._incoming_directory(record_id)
        incoming.mkdir(parents=True, exist_ok=True)
        progress = TransferProgress(record_id, sum(plan.phone_sizes.values()), self._report, self._clock)
        downloader = ResumableFileDownloader(self._transport, incoming, progress, self._crc32c)
        jobs = [
            FileJob(self._phone.remote_path_of(plan.item.location, name), name, size, plan.seals.get(name))
            for name, size in plan.phone_sizes.items()
        ]
        try:
            fetched = fetch_files_in_parallel(downloader, jobs, self._streams, self._transport)
            resumed_files = sum(result.kind is FetchKind.RESUMED for result in fetched)
        finally:
            self._received_bytes += progress.received_bytes  # и при обрыве: принятое уже на диске
        if resumed_files:
            row.note = f"докачано с места остановки файлов: {resumed_files}"
        self._report(progress.summary_line())
        mismatch = describe_size_mismatch(plan.phone_sizes, local_file_sizes(incoming))
        if mismatch:
            raise PullError(f"размеры не сошлись ({mismatch}); на телефоне НЕ удалена")
        return incoming

    def _place(self, downloaded: Path, destination: Path) -> None:
        downloaded.rename(destination)
        try:
            (self._options.destination / INCOMING_DIRECTORY_NAME).rmdir()  # пуст, если докачивать больше нечего
        except OSError:
            pass  # в нём лежат недокачанные другие записи — это не ошибка

    def _report_overall_speed(self) -> None:
        if self._received_bytes:
            elapsed = max(self._clock() - self._started_at, 1e-6)
            self._report(
                f"всего принято {format_bytes(self._received_bytes)} за {format_duration(elapsed)}, "
                f"средняя скорость {format_rate(self._received_bytes / elapsed)} ({self._transport.label})"
            )


def make_binary_checker(binary: Path) -> Checker:
    def check(directory: Path) -> CheckerVerdict:
        completed = subprocess.run([str(binary), str(directory)], capture_output=True, text=True, errors="replace")
        return CheckerVerdict(completed.returncode, completed.stdout)

    return check


def ensure_checker_binary(explicit: Path | None, repository_root: Path) -> Path:
    """Путь к ``raw-series-check``: из ``--checker`` или после ``cargo build --release``."""
    if explicit is not None:
        if not explicit.is_file():
            raise CheckerUnavailable(f"--checker: файла нет: {explicit}")
        return explicit
    built = subprocess.run(CHECKER_BUILD_COMMAND, cwd=repository_root)
    binary = repository_root / CHECKER_BINARY_RELATIVE
    if built.returncode != 0 or not binary.is_file():
        raise CheckerUnavailable("не удалось собрать raw-series-check (cargo build --release -p raw-series)")
    return binary


PULL_COLUMNS: tuple[tuple[str, Callable[[SeriesRow], str]], ...] = (
    ("запись", lambda row: row.series_id),
    ("вид", lambda row: row.kind),
    ("кадров", lambda row: row.frames),
    ("пропусков", lambda row: row.skipped),
    ("исход", lambda row: row.outcome),
    ("годна", lambda row: row.valid),
    ("перенесена", lambda row: row.transferred),
    ("удалена на тел.", lambda row: row.deleted_on_phone),
    ("примечание", lambda row: row.note),
)
LIST_COLUMNS: tuple[tuple[str, Callable[[SeriesRow], str]], ...] = (
    ("запись", lambda row: row.series_id),
    ("вид", lambda row: row.kind),
    ("состояние", lambda row: row.state),
    ("размер", lambda row: row.size),
    ("длина", lambda row: row.length),
    ("кадров", lambda row: row.frames),
    ("пропусков", lambda row: row.skipped),
    ("исход", lambda row: row.outcome),
    ("примечание", lambda row: row.note),
)


def render_table(rows: Sequence[SeriesRow], columns: Sequence[tuple[str, Callable[[SeriesRow], str]]] = PULL_COLUMNS) -> str:
    headers = tuple(header for header, _ in columns)
    body = [tuple(getter(row) for _, getter in columns) for row in rows]
    widths = [max(len(str(cell)) for cell in column) for column in zip(headers, *body)]
    lines = ["  ".join(str(cell).ljust(width) for cell, width in zip(line, widths)).rstrip() for line in [headers, *body]]
    return "\n".join(lines)


def exit_code_for(rows: Sequence[SeriesRow]) -> int:
    return EXIT_PROBLEMS if any(row.problem for row in rows) else EXIT_OK


def empty_phone_message(phone: PhoneRecordStore) -> str:
    return "на телефоне нет записей (" + phone.where_description() + ")"


def run_list(phone: PhoneRecordStore, report: Reporter) -> int:
    """Показывает записи на телефоне: вид, состояние, размер, длину, кадры, исход (ничего не качает и не удаляет)."""
    rows: list[SeriesRow] = []
    for item in inspect_records(phone):
        rows.append(item.row)
        if item.manifest is None:
            continue
        try:
            item.row.size = format_bytes(sum(phone.file_sizes(item.location).values()))
        except PullError as error:
            item.row.note, item.row.problem = str(error), True
    report(render_table(rows, LIST_COLUMNS) if rows else empty_phone_message(phone))
    return exit_code_for(rows)


class UsageError(Exception):
    pass


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:  # argparse по умолчанию выходит с кодом 2, у нас неверный вызов = 64
        raise UsageError(message)


def _add_phone_options(command: argparse.ArgumentParser) -> None:
    """Общие для ``list`` и ``pull``: какой пакет, каким способом общаться с телефоном, адрес телефона."""
    command.add_argument("--package", default=DEFAULT_PACKAGE, help="dev.fasticamera (release) или dev.fasticamera.debug")
    command.add_argument(
        "--transport",
        choices=(TRANSPORT_AUTO, TRANSPORT_APP, TRANSPORT_DIRECT, TRANSPORT_ADB),
        default=TRANSPORT_AUTO,
        help="как общаться с телефоном: auto — приложение раздаёт сцены по сети (без adb), иначе прежний путь; "
        "app — только приложение (adb не нужен вовсе); direct — списки через adb, байты прямым TCP по Wi-Fi "
        "(нет адреса Wi-Fi — сам перейдёт на adb); adb — прежний канал adb (медленнее, но работает по кабелю)",
    )
    command.add_argument(
        "--host",
        default=None,
        metavar="АДРЕС[:ПОРТ]",
        help="адрес телефона с раздачей приложения (без него: запомненный адрес, затем перебор домашней подсети ПК); "
        "только для --transport auto|app",
    )


def build_parser() -> argparse.ArgumentParser:
    parser = _Parser(description="Перенос сцен и серий RAW с телефона на ПК")
    sub = parser.add_subparsers(dest="command", required=True, parser_class=_Parser)
    for name in ("list", "pull"):
        _add_phone_options(sub.add_parser(name))
    pull = sub.choices["pull"]
    pull.add_argument("--dest", type=Path, default=DEFAULT_DESTINATION)
    pull.add_argument("--last", action="store_true", help="только самая поздняя запись")
    pull.add_argument(
        "--name", "--series", dest="names", action="extend", nargs="+", default=[], help="только эти записи (имена каталогов)"
    )
    pull.add_argument("--include-unfinished", action="store_true", help="забрать и оборванную запись (с телефона не удаляется)")
    pull.add_argument("--keep-on-phone", action="store_true", help="не удалять запись на телефоне после переноса")
    pull.add_argument("--checker", type=Path, default=None, help="готовый raw-series-check (иначе cargo build)")
    pull.add_argument(
        "--streams",
        type=int,
        default=DEFAULT_STREAMS,
        help=f"сколько файлов качать одновременно, {MIN_STREAMS}..{MAX_STREAMS} (по умолчанию {DEFAULT_STREAMS})",
    )
    pull.add_argument(
        "--port-base",
        type=int,
        default=DEFAULT_PORT_BASE,
        help=f"первый порт на телефоне для прямого TCP (--transport direct); потоку k достаётся порт база+k "
        f"(по умолчанию {DEFAULT_PORT_BASE})",
    )
    probe = sub.add_parser("probe", help="замерить потолок канала ПК-телефон через приложение (adb не нужен)")
    probe.add_argument("--package", default=DEFAULT_PACKAGE, help="dev.fasticamera (release) или dev.fasticamera.debug")
    probe.add_argument("--host", default=None, metavar="АДРЕС[:ПОРТ]", help="адрес телефона (иначе поиск в сети)")
    probe.add_argument("--seconds", type=float, default=PROBE_DEFAULT_SECONDS, help="сколько мерить, с; первая секунда — разгон")
    probe.add_argument(
        "--streams",
        type=int,
        default=PROBE_DEFAULT_STREAMS,
        help=f"сколько потоков качать одновременно, {MIN_STREAMS}..{MAX_STREAMS} (по умолчанию {PROBE_DEFAULT_STREAMS})",
    )
    return parser


def validate_arguments(args: argparse.Namespace, services: AppServices) -> None:
    """Правила, которых не выразить в argparse; нарушение — ``UsageError`` (код 64)."""
    if args.command == "pull" and args.last and args.names:
        raise UsageError("--last и --name вместе не нужны: выберите одно")
    if args.command in ("pull", "probe") and not MIN_STREAMS <= args.streams <= MAX_STREAMS:
        raise UsageError(f"--streams: от {MIN_STREAMS} до {MAX_STREAMS}, получено {args.streams}")
    if args.command == "pull" and not 1024 <= args.port_base <= 65535 - MAX_STREAMS:
        raise UsageError(f"--port-base: от 1024 до {65535 - MAX_STREAMS}, получено {args.port_base}")
    if args.command == "probe" and args.seconds <= services.probe_warmup_seconds:
        raise UsageError(
            f"--seconds: больше {services.probe_warmup_seconds:g} (начало — разгон, не считается), получено {args.seconds:g}"
        )
    if args.command != "probe" and args.host and args.transport in (TRANSPORT_DIRECT, TRANSPORT_ADB):
        raise UsageError(f"--host нужен только для --transport {TRANSPORT_AUTO}|{TRANSPORT_APP}")
    try:
        explicit_host_of(args, services)
    except ValueError as error:
        raise UsageError(f"--host: {error}") from error


def run_adb_subprocess(command: list[str]) -> AdbResult:
    """Без таймаута: короткие команды adb отвечают сразу, а длинные скачивания идут через ``stream_adb_subprocess``."""
    try:
        completed = subprocess.run(command, capture_output=True, text=True, errors="replace")
    except OSError as error:
        return AdbResult(127, "", f"не удалось запустить adb: {error}")
    return AdbResult(completed.returncode, completed.stdout, completed.stderr)


def choose_crc_calculator(checker_binary: Path | None, report: Reporter) -> Crc32cCalculator:
    """Быстрый ``raw-series-crc32c`` рядом с проверяющим; нет его — Python (медленно) и строка об этом."""
    crc_binary = locate_crc_binary(checker_binary) if checker_binary is not None else None
    if crc_binary is not None:
        return BinaryCrc32c(crc_binary)
    report("счёт контрольных сумм на Python (~12 МБ/с): рядом с проверяющим нет raw-series-crc32c, соберите его вместе с ним")
    return crc32c_of_file


def run_pull(
    args: argparse.Namespace,
    backend: Backend,
    checker: Checker | None,
    crc32c: Crc32cCalculator | None,
    report: Reporter,
    clock: Clock,
) -> list[SeriesRow]:
    """Команда ``pull``: проверяющий и счёт сумм, транспорт, перенос выбранных записей."""
    checker_binary: Path | None = None
    if checker is None:
        repository_root = Path(__file__).resolve().parent.parent
        checker_binary = ensure_checker_binary(args.checker, repository_root)
        checker = make_binary_checker(checker_binary)
        crc32c = crc32c or choose_crc_calculator(checker_binary, report)
    options = PullOptions(
        package=args.package,
        destination=args.dest.expanduser(),
        include_unfinished=args.include_unfinished,
        keep_on_phone=args.keep_on_phone,
    )
    transfer = SeriesTransfer(
        backend.store, checker, options, report, backend.make_transport(), args.streams, clock, crc32c or crc32c_of_file
    )
    return transfer.run(Selection(names=args.names, last=args.last))


def main(
    argv: Sequence[str] | None = None,
    run_adb: AdbRunner = run_adb_subprocess,
    checker: Checker | None = None,
    environment: dict[str, str] | None = None,
    report: Reporter = print,
    stream_adb: AdbStreamer | None = None,
    clock: Clock = time.monotonic,
    launch_listener: ListenerLauncher = launch_adb_listener,
    app_services: AppServices | None = None,
    crc32c: Crc32cCalculator | None = None,
) -> int:
    env = dict(os.environ) if environment is None else environment
    services = app_services or AppServices(clock=clock)
    try:
        args = build_parser().parse_args(argv)
        validate_arguments(args, services)
    except UsageError as error:
        print(f"неверный вызов: {error}", file=sys.stderr)
        return EXIT_USAGE
    backend: Backend | None = None
    try:
        if args.command == "probe":
            return run_probe_command(args, services, report)
        backend = open_backend(args, run_adb, env, report, stream_adb, launch_listener, services)
        if args.command == "list":
            return run_list(backend.store, report)
        rows = run_pull(args, backend, checker, crc32c, report, clock)
    except KeyboardInterrupt:
        print(
            "прервано (Ctrl+C): скачанное сохранено во временном каталоге, повторите ту же команду — докачает",
            file=sys.stderr,
        )
        return EXIT_INTERRUPTED
    except (NoPhoneError, CheckerUnavailable) as error:
        print(f"ошибка: {error}", file=sys.stderr)
        return EXIT_NO_DEVICE_OR_TOOL
    except PullError as error:
        print(f"ошибка: {error}", file=sys.stderr)
        return EXIT_PROBLEMS
    except OSError as error:
        print(f"ошибка диска ПК: {error}", file=sys.stderr)
        return EXIT_PROBLEMS
    finally:
        if backend is not None:
            backend.close()
    report(render_table(rows) if rows else empty_phone_message(backend.store))
    return exit_code_for(rows)


if __name__ == "__main__":
    sys.exit(main())
