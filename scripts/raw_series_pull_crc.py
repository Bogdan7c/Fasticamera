"""Счёт CRC32C файла: быстрый Rust-бинарь процессом и запасная версия на чистом Python.

Зачем бинарь: Python считает ~12 МБ/с и держит GIL, а в настоящей сцене 202 МБ файлов с печатью в манифесте — ~16 с
рядом с приёмом. Процесс ``raw-series-crc32c`` (на ``raw_series::crc32c``, тот же счёт, что у проверяющего) идёт
мимо GIL и в разы быстрее. Python-версия остаётся запасной (бинаря нет рядом с проверяющим) и эталоном для сверки
в тестах. Сбой бинаря — ошибка с причиной, а не тихий откат на медленный путь.
"""

from __future__ import annotations

import re
import subprocess
from collections.abc import Callable
from pathlib import Path

from raw_series_pull_common import PullError
from raw_series_pull_config import CRC_BINARY_NAME, STREAM_CHUNK_BYTES

# Считает CRC32C файла: восемь цифр ``0-9a-f`` (как в ``files[].crc32c`` манифеста).
Crc32cCalculator = Callable[[Path], str]

# CRC32C (полином Кастаньоли, отражённый вид) — как в ``raw_series::crc32c``; ``zlib.crc32`` — другой полином.
_CRC32C_POLYNOMIAL_REFLECTED = 0x82F63B78
_CRC32C_INITIAL = 0xFFFFFFFF
_HEX_SUM = re.compile(r"^[0-9a-f]{8}$")


def _build_crc32c_table() -> tuple[int, ...]:
    table = []
    for byte_value in range(256):
        remainder = byte_value
        for _ in range(8):
            remainder = (remainder >> 1) ^ _CRC32C_POLYNOMIAL_REFLECTED if remainder & 1 else remainder >> 1
        table.append(remainder)
    return tuple(table)


_CRC32C_TABLE = _build_crc32c_table()


def crc32c_of_file(path: Path) -> str:
    """CRC32C всех байтов файла на чистом Python (медленно: ~12 МБ/с): запасной путь и эталон тестов."""
    state = _CRC32C_INITIAL
    table = _CRC32C_TABLE
    with path.open("rb") as stream:
        while chunk := stream.read(STREAM_CHUNK_BYTES):
            for byte_value in chunk:
                state = table[(state ^ byte_value) & 0xFF] ^ (state >> 8)
    return f"{state ^ 0xFFFFFFFF:08x}"


class BinaryCrc32c:
    """Счёт суммы внешним процессом ``raw-series-crc32c <файл>``: одна строка из восьми цифр в stdout."""

    def __init__(self, binary: Path) -> None:
        self._binary = binary

    def __call__(self, path: Path) -> str:
        completed = subprocess.run([str(self._binary), str(path)], capture_output=True, text=True, errors="replace", check=False)
        answer = completed.stdout.strip()
        if completed.returncode != 0 or not _HEX_SUM.fullmatch(answer):
            reason = completed.stderr.strip() or answer or f"код {completed.returncode}"
            raise PullError(f"{CRC_BINARY_NAME} не посчитал сумму {path.name}: {reason}")
        return answer


def locate_crc_binary(checker_binary: Path) -> Path | None:
    """Бинарь счёта лежит рядом с проверяющим (их собирает одна команда); нет — ``None`` (останется Python)."""
    candidate = checker_binary.parent / CRC_BINARY_NAME
    return candidate if candidate.is_file() else None
