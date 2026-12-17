#!/usr/bin/env python3
"""Перенос серий и сцен RAW с телефона на ПК: сверка размеров, проверка бинарём, удаление на телефоне после проверки.

Запись бывает двух видов (поле ``version`` манифеста ``series.json``): серия (версия 1) и сцена (версия 2).
Каталог и порядок переноса у них одинаковые; различается только разбор манифеста для таблицы. Запись неизвестной
версии не переносится и не удаляется с телефона. Ниже в тексте «серия» означает запись любого поддержанного вида.

    python3 scripts/raw_series_pull.py list [--package dev.fasticamera.rec]
    python3 scripts/raw_series_pull.py pull [--dest ~/fasticamera-captures/raw-series] [--series ID ...]
                                           [--include-unfinished] [--keep-on-phone] [--checker путь]

Порядок для каждой серии (удаление на телефоне — только в самом конце и только если всё прошло):
  1. прочитать ``series.json`` на телефоне; серия с итогом ``in_progress`` пропускается (флаг ``--include-unfinished``);
  2. скачать во временный каталог ``<dest>/.incoming`` (``adb pull``), чтобы на месте назначения не лежало полсерии;
  3. сверить размер каждого файла на телефоне и на ПК;
  4. проверить серию бинарём ``raw-series-check`` (ЕДИНСТВЕННЫЙ источник правды о годности, логика не дублируется);
  5. годна — переложить в ``<dest>/<id>`` и удалить каталог серии на телефоне (если не ``--keep-on-phone``).

Коды выхода: 0 — все серии годны и перенесены (или пропущены осознанно); 1 — были проблемы (негодная серия,
не сошлись размеры, мало места, ошибка adb); 2 — нет устройства или инструмента проверки; 64 — неверный вызов.
Никаких ``uninstall`` и ``pm clear``: они стирают каталог с ещё не перенесёнными сериями.
"""

from __future__ import annotations

import argparse
from typing import NoReturn
import json
import os
import re
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path

from device_thermal_log import AdbResult, AdbRunner, ThermalLogError, find_device_serial

EXIT_OK = 0
EXIT_PROBLEMS = 1
EXIT_NO_DEVICE_OR_TOOL = 2
EXIT_USAGE = 64

DEFAULT_PACKAGE = "dev.fasticamera.rec"
# Подкаталог внутри ``getExternalFilesDir`` приложения, куда рекордер кладёт серии (по одному каталогу на серию).
SERIES_SUBDIRECTORY = "raw-series"
SERIES_MANIFEST_NAME = "series.json"
# Состояние итога серии, при котором она ещё пишется или оборвана (поле ``outcome.state`` манифеста).
STATE_IN_PROGRESS = "in_progress"
# Состояние итога закрытой сцены; причина конца лежит в ``outcome.ending.kind``.
STATE_ENDED = "ended"
# Версии формата записи (поле ``version`` манифеста) и их названия для таблицы.
FORMAT_VERSION_SERIES = 1
FORMAT_VERSION_SCENE = 2
RECORD_KIND_BY_VERSION = {FORMAT_VERSION_SERIES: "серия", FORMAT_VERSION_SCENE: "сцена"}
# У сцены понятия «пропуск» нет (первая потеря кончает сцену): в колонке пропусков стоит прочерк.
NO_SKIPS_CONCEPT = "—"
# Причины конца сцены (``outcome.ending.kind``) словами для человека.
SCENE_ENDING_TEXT = {
    "stopped": "остановлена",
    "size_limit": "остановлена пределом объёма",
    "out_of_space": "кончилось место на накопителе",
    "write_failed": "накопитель отказал при записи",
    "camera_interrupted": "камера перестала отдавать кадры",
    "recorder_lost": "рекордер потерял кадр",
}
# Подробности причин: поток и причина потери кадра рекордером, причина обрыва камеры.
SCENE_STREAM_TEXT = {"main": "основной поток", "secondary": "вторая камера"}
SKIP_REASON_TEXT = {
    "queue_overflow": "очередь записи переполнена",
    "buffer_read_failed": "буфер кадра не прочитан",
    "write_failed": "запись кадра не удалась",
    "out_of_space": "не хватило места",
}
CAMERA_CAUSE_TEXT = {
    "camera_switched": "смена камеры",
    "stream_restarted": "перезапуск потока",
    "camera_disconnected": "камеру забрало другое приложение или она отключилась",
}
# Запас свободного места сверх размера серий: чтобы ПК не упёрся в ноль.
DISK_RESERVE_BYTES = 2 * 1024**3
# Идентификатор серии — имя каталога; допускаем только безопасные символы (в команду ``rm -r`` идёт он).
SERIES_ID_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
# Временный каталог внутри места назначения: сюда скачиваем, и только годное переносим на место.
INCOMING_DIRECTORY_NAME = ".incoming"
CHECKER_BINARY_RELATIVE = Path("target/release/raw-series-check")
CHECKER_BUILD_COMMAND = ["cargo", "build", "--release", "-p", "raw-series", "--bin", "raw-series-check"]

# Код ``raw-series-check``: 0 — годна. Остальные (1 — проблемы, 2 — не читается) годными не считаются.
CHECKER_EXIT_USABLE = 0


@dataclass(frozen=True)
class CheckerVerdict:
    """Ответ проверяющего бинаря: код выхода и JSON из stdout (как есть)."""

    exit_code: int
    report_text: str


Checker = Callable[[Path], CheckerVerdict]
"""Проверка каталога серии на ПК. В тестах подставляется фейк; настоящая — ``make_binary_checker``."""

Reporter = Callable[[str], None]


class CheckerUnavailable(RuntimeError):
    """Нет проверяющего бинаря (не собрался или ``--checker`` указывает в пустоту): код выхода 2."""


class PullError(RuntimeError):
    """Серию нельзя обработать дальше (причина — в тексте, попадает в таблицу итога)."""


@dataclass
class SeriesRow:
    """Строка итоговой таблицы по одной серии."""

    series_id: str
    kind: str = "?"
    frames: str = "?"
    skipped: str = "?"
    outcome: str = "?"
    valid: str = "нет данных"
    transferred: str = "нет"
    deleted_on_phone: str = "нет"
    note: str = ""
    problem: bool = False
    supported: bool = True  # ложь — версия формата неизвестна: запись не переносится и не удаляется
    unfinished: bool = False  # запись ещё пишется или оборвана: решает состояние манифеста, а не текст исхода


@dataclass
class PullOptions:
    package: str = DEFAULT_PACKAGE
    destination: Path = field(default_factory=lambda: Path.home() / "fasticamera-captures" / "raw-series")
    include_unfinished: bool = False
    keep_on_phone: bool = False
    only_series: Sequence[str] = ()


class PhoneSeries:
    """Все обращения к серии на телефоне через adb. Владеет путями, чтобы ``rm -r`` не получил чужой путь."""

    def __init__(self, run_adb: AdbRunner, serial: str, package: str) -> None:
        self._run_adb = run_adb
        self._serial = serial
        self.root = f"/sdcard/Android/data/{package}/files/{SERIES_SUBDIRECTORY}"

    def _adb(self, *arguments: str) -> AdbResult:
        return self._run_adb(["adb", "-s", self._serial, *arguments])

    def directory_of(self, series_id: str) -> str:
        if not SERIES_ID_PATTERN.fullmatch(series_id):
            raise PullError(f"недопустимое имя серии {series_id!r}")
        return f"{self.root}/{series_id}"

    def list_series_ids(self) -> list[str]:
        result = self._adb("shell", "ls", "-1", self.root)
        if result.returncode != 0:
            raise PullError(f"не удалось прочитать {self.root}: {result.stderr.strip() or result.stdout.strip()}")
        return sorted(line.strip() for line in result.stdout.splitlines() if line.strip())

    def read_manifest(self, series_id: str) -> dict:
        result = self._adb("shell", "cat", f"{self.directory_of(series_id)}/{SERIES_MANIFEST_NAME}")
        if result.returncode != 0:
            raise PullError(f"нет {SERIES_MANIFEST_NAME}: {result.stderr.strip() or result.stdout.strip()}")
        try:
            manifest = json.loads(result.stdout)
        except json.JSONDecodeError as error:
            raise PullError(f"{SERIES_MANIFEST_NAME} не читается: {error}") from error
        if not isinstance(manifest, dict):
            raise PullError(f"{SERIES_MANIFEST_NAME} не объект JSON")
        return manifest

    def file_sizes(self, series_id: str) -> dict[str, int]:
        """Размеры файлов каталога серии: имя файла → байты."""
        directory = self.directory_of(series_id)
        result = self._adb("shell", f"stat -c '%s %n' {directory}/*")
        if result.returncode != 0:
            raise PullError(f"не удалось узнать размеры файлов: {result.stderr.strip() or result.stdout.strip()}")
        sizes: dict[str, int] = {}
        for line in result.stdout.splitlines():
            size_text, _, path = line.strip().partition(" ")
            if size_text.isdigit() and path:
                sizes[path.rsplit("/", 1)[-1]] = int(size_text)
        if not sizes:
            raise PullError("каталог серии на телефоне пуст")
        return sizes

    def pull(self, series_id: str, into_directory: Path) -> None:
        """Скачивает серию в ``into_directory/<id>`` (каталог ``into_directory`` уже существует)."""
        result = self._adb("pull", self.directory_of(series_id), str(into_directory))
        if result.returncode != 0:
            raise PullError(f"adb pull не удался: {result.stderr.strip() or result.stdout.strip()}")

    def delete(self, series_id: str) -> None:
        result = self._adb("shell", "rm", "-r", self.directory_of(series_id))
        if result.returncode != 0:
            raise PullError(f"серия перенесена, но удалить на телефоне не удалось: {result.stderr.strip()}")


def local_file_sizes(directory: Path) -> dict[str, int]:
    return {entry.name: entry.stat().st_size for entry in directory.iterdir() if entry.is_file()}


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


def object_or_empty(value: object) -> dict:
    """Вложенный объект манифеста; всё, что не объект JSON (нет поля, число), читается как пустой."""
    return value if isinstance(value, dict) else {}


def describe_scene_ending(ending: dict) -> str:
    """Причина конца закрытой сцены по-русски; подробности (поток, причина) — в скобках, если манифест их хранит."""
    kind = ending.get("kind")
    text = SCENE_ENDING_TEXT.get(kind, f"неизвестная причина конца ({kind})")
    details = describe_ending_details(kind, ending)
    return f"{text} ({details})" if details else text


def describe_ending_details(kind: object, ending: dict) -> str:
    """Подробности причины: у потери рекордера — поток, номер кадра и причина; у отказа накопителя — сообщение."""
    if kind == "write_failed":
        return str(ending.get("message", ""))
    if kind == "camera_interrupted":
        cause = object_or_empty(ending.get("cause"))
        return str(cause.get("message") or CAMERA_CAUSE_TEXT.get(cause.get("kind"), cause.get("kind", "")))
    if kind != "recorder_lost":
        return ""
    stream = SCENE_STREAM_TEXT.get(ending.get("stream"), str(ending.get("stream", "?")))
    sequence = ending.get("sequence")
    frame = f"кадр №{sequence}" if sequence is not None else "кадр не опознан"
    reason = SKIP_REASON_TEXT.get(ending.get("reason"), str(ending.get("reason", "?")))
    return f"{stream}, {frame}: {reason}"


def apply_series_manifest(row: SeriesRow, manifest: dict) -> None:
    """Серия (версия 1): кадров, пропусков по причинам, исход как в манифесте."""
    counters = object_or_empty(manifest.get("counters"))
    row.frames = str(counters.get("written", "?"))
    skipped = counters.get("skipped", {})
    row.skipped = str(sum(skipped.values())) if isinstance(skipped, dict) else "?"
    row.outcome = str(object_or_empty(manifest.get("outcome")).get("state", "?"))


def apply_scene_manifest(row: SeriesRow, manifest: dict) -> None:
    """Сцена (версия 2): кадров, причина конца словами, потери камеры (если были); пропусков у сцены нет."""
    counters = object_or_empty(manifest.get("counters"))
    row.frames = str(counters.get("written", "?"))
    row.skipped = NO_SKIPS_CONCEPT
    outcome = object_or_empty(manifest.get("outcome"))
    state = outcome.get("state", "?")
    row.outcome = describe_scene_ending(object_or_empty(outcome.get("ending"))) if state == STATE_ENDED else str(state)
    camera_lost = counters.get("camera_lost_frames", 0)
    if camera_lost:
        row.outcome += f"; потери камеры: {camera_lost}"


def apply_manifest_to_row(row: SeriesRow, manifest: dict) -> None:
    """Достаёт из манифеста поля для таблицы; по ``version`` выбирает разбор серии или сцены.

    Неизвестная версия — не догадка о формате, а честный отказ: запись помечается неподдержанной и проблемной.
    """
    version = manifest.get("version")
    row.kind = RECORD_KIND_BY_VERSION.get(version, f"версия {version}")
    row.unfinished = object_or_empty(manifest.get("outcome")).get("state") == STATE_IN_PROGRESS
    if version == FORMAT_VERSION_SERIES:
        apply_series_manifest(row, manifest)
    elif version == FORMAT_VERSION_SCENE:
        apply_scene_manifest(row, manifest)
    else:
        # Где у неизвестной версии лежит исход, не известно: судить о ней нечем.
        row.supported, row.problem = False, True
        row.outcome = f"версия {version} не поддерживается этим сценарием"


def format_bytes(count: float) -> str:
    return f"{count / 1024**3:.2f} ГБ" if count >= 1024**3 else f"{count / 1024**2:.1f} МБ"


class SeriesTransfer:
    """Перенос серий: оркестрация шагов. Ввод-вывод (adb, файлы, проверка) приходит снаружи."""

    def __init__(self, phone: PhoneSeries, checker: Checker, options: PullOptions, report: Reporter) -> None:
        self._phone = phone
        self._checker = checker
        self._options = options
        self._report = report

    def run(self) -> list[SeriesRow]:
        series_ids = self._phone.list_series_ids()
        if self._options.only_series:
            unknown = [name for name in self._options.only_series if name not in series_ids]
            if unknown:
                raise PullError(f"на телефоне нет серий: {', '.join(unknown)}")
            series_ids = [name for name in series_ids if name in self._options.only_series]
        rows: list[SeriesRow] = []
        plans: list[tuple[SeriesRow, dict[str, int], bool]] = []
        for series_id in series_ids:
            row = SeriesRow(series_id)
            rows.append(row)
            try:
                plan = self._plan(row)
            except PullError as error:
                self._fail(row, str(error))
                continue
            if plan is not None:
                plans.append((row, *plan))
        self._ensure_free_space([sizes for _, sizes, needs_pull in plans if needs_pull])
        for row, sizes, needs_pull in plans:
            try:
                self._transfer(row, sizes, needs_pull)
            except PullError as error:
                self._fail(row, str(error))
        return rows

    @staticmethod
    def _fail(row: SeriesRow, message: str) -> None:
        row.note = message
        row.problem = True

    def _plan(self, row: SeriesRow) -> tuple[dict[str, int], bool] | None:
        """Решает, что делать с серией: ``None`` — пропустить; иначе (размеры на телефоне, нужно ли качать)."""
        manifest = self._phone.read_manifest(row.series_id)
        apply_manifest_to_row(row, manifest)
        if not row.supported:
            row.note = "не перенесена и не удалена на телефоне"
            return None
        if row.unfinished and not self._options.include_unfinished:
            row.note = "пропущена: ещё пишется или оборвана (нужен --include-unfinished)"
            return None
        sizes = self._phone.file_sizes(row.series_id)
        return sizes, not (self._options.destination / row.series_id).exists()

    def _ensure_free_space(self, size_tables: list[dict[str, int]]) -> None:
        """Останавливает перенос ДО первого pull, если на ПК не хватает места (с запасом)."""
        needed = sum(sum(table.values()) for table in size_tables)
        if needed == 0:
            return
        self._options.destination.mkdir(parents=True, exist_ok=True)
        free = shutil.disk_usage(self._options.destination).free
        if free < needed + DISK_RESERVE_BYTES:
            raise PullError(
                f"на ПК мало места: нужно {format_bytes(needed)} + запас {format_bytes(DISK_RESERVE_BYTES)}, "
                f"свободно {format_bytes(free)}"
            )

    def _transfer(self, row: SeriesRow, phone_sizes: dict[str, int], needs_pull: bool) -> None:
        destination = self._options.destination / row.series_id
        if needs_pull:
            candidate = self._download(row, phone_sizes)
        else:
            candidate = destination
            row.note = "уже на ПК"
            mismatch = describe_size_mismatch(phone_sizes, local_file_sizes(candidate))
            if mismatch:
                raise PullError(f"каталог на ПК уже есть, но отличается от телефона ({mismatch}); не перезаписан")
        verdict = self._checker(candidate)
        if verdict.exit_code != CHECKER_EXIT_USABLE:
            row.valid = "нет" if verdict.exit_code == 1 else "не читается"
            if needs_pull:
                self._place(candidate, destination)
                row.transferred = "да (негодная, лежит на ПК)"
            raise PullError(f"проверка вернула код {verdict.exit_code}; на телефоне НЕ удалена: {verdict.report_text.strip()[:300]}")
        row.valid = "да"
        if needs_pull:
            self._place(candidate, destination)
        row.transferred = "да"
        if self._options.keep_on_phone:
            row.note = (row.note + "; " if row.note else "") + "оставлена на телефоне (--keep-on-phone)"
            return
        self._phone.delete(row.series_id)
        row.deleted_on_phone = "да"

    def _download(self, row: SeriesRow, phone_sizes: dict[str, int]) -> Path:
        """Скачивает серию во временный каталог и сверяет размеры; возвращает путь скачанной серии."""
        incoming = self._options.destination / INCOMING_DIRECTORY_NAME
        shutil.rmtree(incoming, ignore_errors=True)  # остаток прерванного прошлого переноса
        incoming.mkdir(parents=True)
        total = sum(phone_sizes.values())
        self._report(f"{row.series_id}: качаю {format_bytes(total)}...")
        started = time.monotonic()
        try:
            self._phone.pull(row.series_id, incoming)
            elapsed = max(time.monotonic() - started, 1e-6)
            self._report(f"{row.series_id}: скачано за {elapsed:.0f} с, {format_bytes(total / elapsed)}/с")
            pulled = incoming / row.series_id
            mismatch = describe_size_mismatch(phone_sizes, local_file_sizes(pulled) if pulled.is_dir() else {})
            if mismatch:
                raise PullError(f"размеры не сошлись ({mismatch}); на телефоне НЕ удалена")
        except PullError:
            shutil.rmtree(incoming, ignore_errors=True)
            raise
        return pulled

    def _place(self, downloaded: Path, destination: Path) -> None:
        downloaded.rename(destination)
        shutil.rmtree(self._options.destination / INCOMING_DIRECTORY_NAME, ignore_errors=True)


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


def render_table(rows: Sequence[SeriesRow]) -> str:
    headers = ("запись", "вид", "кадров", "пропусков", "исход", "годна", "перенесена", "удалена на тел.", "примечание")
    body = [
        (r.series_id, r.kind, r.frames, r.skipped, r.outcome, r.valid, r.transferred, r.deleted_on_phone, r.note)
        for r in rows
    ]
    widths = [max(len(str(cell)) for cell in column) for column in zip(headers, *body)]
    lines = ["  ".join(str(cell).ljust(width) for cell, width in zip(line, widths)).rstrip() for line in [headers, *body]]
    return "\n".join(lines)


def exit_code_for(rows: Sequence[SeriesRow]) -> int:
    return EXIT_PROBLEMS if any(row.problem for row in rows) else EXIT_OK


def run_list(phone: PhoneSeries, report: Reporter) -> int:
    """Показывает записи на телефоне: вид, кадры, исход и размер (ничего не качает и не удаляет)."""
    rows: list[SeriesRow] = []
    for series_id in phone.list_series_ids():
        row = SeriesRow(series_id)
        rows.append(row)
        try:
            apply_manifest_to_row(row, phone.read_manifest(series_id))
            row.note = format_bytes(sum(phone.file_sizes(series_id).values()))
        except PullError as error:
            row.note, row.problem = str(error), True
    report(render_table(rows) if rows else f"на телефоне нет серий ({phone.root})")
    return exit_code_for(rows)


class UsageError(Exception):
    pass


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:  # argparse по умолчанию выходит с кодом 2, у нас неверный вызов = 64
        raise UsageError(message)


def build_parser() -> argparse.ArgumentParser:
    parser = _Parser(description="Перенос серий RAW с телефона на ПК")
    sub = parser.add_subparsers(dest="command", required=True, parser_class=_Parser)
    for name in ("list", "pull"):
        command = sub.add_parser(name)
        command.add_argument("--package", default=DEFAULT_PACKAGE)
    pull = sub.choices["pull"]
    pull.add_argument("--dest", type=Path, default=PullOptions().destination)
    pull.add_argument("--series", action="append", default=[], help="только эти серии (можно несколько раз)")
    pull.add_argument("--include-unfinished", action="store_true")
    pull.add_argument("--keep-on-phone", action="store_true", help="не удалять серию на телефоне после переноса")
    pull.add_argument("--checker", type=Path, default=None, help="готовый raw-series-check (иначе cargo build)")
    return parser


def run_adb_subprocess(command: list[str]) -> AdbResult:
    """Без таймаута: ``adb pull`` серии на гигабайты идёт минуты. Нет adb — код 127."""
    try:
        completed = subprocess.run(command, capture_output=True, text=True, errors="replace")
    except OSError as error:
        return AdbResult(127, "", f"не удалось запустить adb: {error}")
    return AdbResult(completed.returncode, completed.stdout, completed.stderr)


def main(
    argv: Sequence[str] | None = None,
    run_adb: AdbRunner = run_adb_subprocess,
    checker: Checker | None = None,
    environment: dict[str, str] | None = None,
    report: Reporter = print,
) -> int:
    env = dict(os.environ) if environment is None else environment
    try:
        args = build_parser().parse_args(argv)
    except UsageError as error:
        print(f"неверный вызов: {error}", file=sys.stderr)
        return EXIT_USAGE
    try:
        serial = find_device_serial(run_adb, env)
    except ThermalLogError as error:
        print(f"ошибка: {error}", file=sys.stderr)
        return EXIT_NO_DEVICE_OR_TOOL
    phone = PhoneSeries(run_adb, serial, args.package)
    try:
        if args.command == "list":
            return run_list(phone, report)
        if checker is None:
            repository_root = Path(__file__).resolve().parent.parent
            checker = make_binary_checker(ensure_checker_binary(args.checker, repository_root))
        options = PullOptions(
            package=args.package,
            destination=args.dest.expanduser(),
            include_unfinished=args.include_unfinished,
            keep_on_phone=args.keep_on_phone,
            only_series=args.series,
        )
        rows = SeriesTransfer(phone, checker, options, report).run()
    except CheckerUnavailable as error:
        print(f"ошибка: {error}", file=sys.stderr)
        return EXIT_NO_DEVICE_OR_TOOL
    except PullError as error:
        print(f"ошибка: {error}", file=sys.stderr)
        return EXIT_PROBLEMS
    report(render_table(rows) if rows else f"на телефоне нет серий ({phone.root})")
    return exit_code_for(rows)


if __name__ == "__main__":
    sys.exit(main())
