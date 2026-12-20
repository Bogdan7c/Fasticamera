"""Настоящие бинари ``raw-series-check`` и ``raw-series-crc32c`` для тестов забора.

Порчу ``frames.bin`` ловит только настоящий проверяющий, а быстрый счёт сумм надо сверять с Python-эталоном и с
манифестом, поэтому тесты берут не подделки, а собранные бинари. Собираются (если не свежие) командой
``cargo build -p raw-series --bins`` в корне репозитория; сбой сборки — ГРОМКАЯ ошибка теста, а не тихий пропуск:
пропущенный тест ничего не доказывает.

Сборка идёт в СВОЙ каталог ``target/scripts-test-tools``: стадия ``scripts-test`` в ``ci-checks.sh`` работает рядом с
clippy и тестами Rust, и общий ``target/debug`` заставил бы их ждать замок друг друга.

Переменная ``RAW_SERIES_TOOLS_DIR`` (только для разработки) указывает на готовый каталог с обоими бинарями.
"""

from __future__ import annotations

import os
import subprocess
from dataclasses import dataclass
from functools import cache
from pathlib import Path

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent.parent
CHECKER_NAME = "raw-series-check"
CRC_NAME = "raw-series-crc32c"
# Отдельный каталог сборки этих бинарей (см. описание модуля); лежит внутри ``target/``, поэтому в git не попадает.
TOOLS_TARGET_DIRECTORY = REPOSITORY_ROOT / "target" / "scripts-test-tools"


@dataclass(frozen=True)
class RealTools:
    checker: Path
    crc32c: Path


@cache
def real_tools() -> RealTools:
    override = os.environ.get("RAW_SERIES_TOOLS_DIR")
    if override:
        directory = Path(override)
    else:
        completed = subprocess.run(
            ["cargo", "build", "-p", "raw-series", "--bins", "--locked"],
            cwd=REPOSITORY_ROOT,
            env={**os.environ, "CARGO_TARGET_DIR": str(TOOLS_TARGET_DIRECTORY)},
            capture_output=True,
            text=True,
            check=False,
        )
        if completed.returncode != 0:
            raise RuntimeError(f"не собрались бинари raw-series для тестов:\n{completed.stderr[-2000:]}")
        directory = TOOLS_TARGET_DIRECTORY / "debug"
    tools = RealTools(directory / CHECKER_NAME, directory / CRC_NAME)
    for binary in (tools.checker, tools.crc32c):
        if not binary.is_file():
            raise RuntimeError(f"нет бинаря {binary}")
    return tools
