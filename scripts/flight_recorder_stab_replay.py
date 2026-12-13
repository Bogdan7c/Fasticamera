"""Команда ``stab-replay``: тонкая обёртка над Rust-инструментом ``stab-replay`` (crate ``crates/stab-replay``).

Повтор стабилизатора на ПК по журналу делает сам crate (те же вызовы, что были на телефоне, и сверка с записанным);
обёртка только: проверяет, что crate есть, а в журнале включён слой ``stabilization``, запускает

    cargo run --release -p stab-replay -- <журнал> [--instance N] [--json] [--tolerances ...] [--spec-override F] [--frames-out F] [--warm-up-ms N] [--no-memory-restore]

и возвращает его код выхода как свой (0 — совпало, 1 — не совпало, 2 — журнал непригоден). Вывод идёт напрямую
в терминал (сборка cargo долгая, прогресс должен быть виден). Нет crate — честное сообщение и код 2 (как «нет инструмента»).
Запуск команды вынесен в ``CommandRunner``: тест подменяет его и проверяет собранную команду и проброс кода выхода.
"""

from __future__ import annotations

import argparse
import json
import subprocess
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import TextIO

import flight_recorder_config as config
from flight_recorder_stab import LAYER_OFF_NOTE, STAB_LAYER_NAME

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent
CRATE_MANIFEST = Path("crates") / "stab-replay" / "Cargo.toml"
CARGO_PACKAGE = "stab-replay"
TOLERANCE_KEYWORDS = frozenset({"phone", "exact"})  # значения --tolerances, которые crate понимает без файла

# Запуск внешней команды из каталога репозитория; возвращает код выхода. Вывод идёт в терминал напрямую.
CommandRunner = Callable[[Sequence[str], Path], int]


def run_command_subprocess(command: Sequence[str], working_directory: Path) -> int:
    return subprocess.run(list(command), cwd=working_directory, check=False).returncode


def add_replay_arguments(parser: argparse.ArgumentParser) -> None:
    """Аргументы команды ``stab-replay``; каждый пробрасывается crate-у как есть."""
    parser.add_argument("journal", type=Path)
    parser.add_argument("--instance", type=int, default=None, help="номер экземпляра стабилизатора (иначе crate решает сам)")
    parser.add_argument("--json", action="store_true", help="вывод crate-а в JSON")
    parser.add_argument("--tolerances", default=None, help="допуски сверки: phone | exact | файл JSON (как у crate-а)")
    parser.add_argument("--spec-override", type=Path, default=None, help="файл JSON с подменой настроек стабилизатора (тюнинг)")
    parser.add_argument("--frames-out", type=Path, default=None, help="куда crate запишет покадровый результат (JSON Lines)")
    parser.add_argument("--warm-up-ms", type=int, default=None, help="прошлое окно прогрева повтора, мс (crate: по умолчанию 800)")
    parser.add_argument("--no-memory-restore", action="store_true", help="не возвращать долгую память из журнала (отладка)")


def replay_command(args: argparse.Namespace, journal_path: Path) -> list[str]:
    """Команда cargo: журнал и ровно те необязательные аргументы, что заданы."""
    command = ["cargo", "run", "--release", "-p", CARGO_PACKAGE, "--", str(journal_path)]
    if args.instance is not None:
        command += ["--instance", str(args.instance)]
    if args.json:
        command.append("--json")
    if args.tolerances is not None:
        # phone/exact — слова crate-а; всё остальное — файл допусков, а cargo запускается из корня репозитория: путь абсолютный.
        is_keyword = args.tolerances in TOLERANCE_KEYWORDS
        command += ["--tolerances", args.tolerances if is_keyword else str(Path(args.tolerances).expanduser().resolve())]
    if args.spec_override is not None:
        command += ["--spec-override", str(args.spec_override.expanduser().resolve())]
    if args.frames_out is not None:
        command += ["--frames-out", str(args.frames_out.expanduser().resolve())]
    if args.warm_up_ms is not None:
        command += ["--warm-up-ms", str(args.warm_up_ms)]
    if args.no_memory_restore:
        command.append("--no-memory-restore")
    return command


def _layers_of_header(path: Path) -> list | None:
    """``header.layers`` по первой строке журнала (журнал целиком читать незачем); не читается — ``None``."""
    try:
        with path.open(encoding="utf-8", errors="replace") as handle:
            header = json.loads(handle.readline())
    except (OSError, json.JSONDecodeError):
        return None
    layers = header.get("layers") if isinstance(header, dict) else None
    return layers if isinstance(layers, list) else None


def run_stab_replay(args: argparse.Namespace, err: TextIO, run_command: CommandRunner, repository_root: Path = REPOSITORY_ROOT) -> int:
    journal_path = args.journal.expanduser().resolve()
    layers = _layers_of_header(journal_path)
    if layers is None:
        print(f"ошибка: журнал {journal_path} не читается или в нём нет заголовка со списком слоёв", file=err)
        return config.EXIT_UNREADABLE
    if STAB_LAYER_NAME not in layers:
        print(f"ошибка: {LAYER_OFF_NOTE}", file=err)
        return config.EXIT_UNREADABLE
    if not (repository_root / CRATE_MANIFEST).is_file():
        print(f"ошибка: нет crate {CARGO_PACKAGE} ({CRATE_MANIFEST} не найден): повтор стабилизатора на ПК недоступен", file=err)
        return config.EXIT_UNREADABLE
    command = replay_command(args, journal_path)
    try:
        return run_command(command, repository_root)
    except FileNotFoundError:
        print(f"ошибка: не удалось запустить {command[0]} (нет в PATH)", file=err)
        return config.EXIT_UNREADABLE
