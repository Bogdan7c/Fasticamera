#!/usr/bin/env python3
"""Доказывает, что в сборке телефона НЕТ пошагового режима (`shell_contract::turns`, sim-10) и темпа по записи (sim-11).

    check-apk-composition.py АРТЕФАКТ БИНАРЬ_ПК

АРТЕФАКТ — `.so` или APK (проверяются все `lib/arm64-v8a/*.so`). БИНАРЬ_ПК — сборка того же кода под ПК, в которой
пошаговый режим есть: по ней видно, что проверка не пустая (метка, переименованная в коде, не даст молчаливое
«чисто»).

В APK таблица символов вырезана упаковщиком: там проверяются только строки, о чём печатается пометка. Символы
проверяются по `target/aarch64-linux-android/*/libfasticamera.so`.

Коды выхода: 0 — чисто, 1 — пошаговый режим нашёлся, 2 — проверить нельзя.
"""

from __future__ import annotations

import mmap
import struct
import sys
import zipfile
from dataclasses import dataclass
from pathlib import Path

EXIT_CLEAN, EXIT_FOUND, EXIT_UNCHECKABLE = 0, 1, 2

APK_LIBRARY_DIRECTORY = "lib/arm64-v8a/"
APPLICATION_LIBRARY = APK_LIBRARY_DIRECTORY + "libfasticamera.so"
ELF_SECTION_SYMBOL_TABLE = 2


@dataclass(frozen=True)
class Marker:
    """Примета пошагового режима."""

    text: str
    meaning: str
    #: Имя символа: в бинаре без таблицы символов его искать бессмысленно.
    is_symbol: bool
    #: Обязана быть в бинаре ПК. Иначе она ищется только в артефакте и непустоту проверки не доказывает.
    required_in_reference: bool


#: Единственный список примет. Что пропадает из кода — пропадает из бинаря ПК, и проверка отвечает кодом 2.
MARKERS = (
    Marker("5turns5table", "символы модуля turns::table (стол ходов)", True, True),
    Marker("5turns4seat", "символы модуля turns::seat (место потока)", True, True),
    Marker("создан потоком ", "имя места дочернего потока (turns/seat.rs)", False, True),
    # Темп «как на телефоне» (sim-11): телефон не придерживает ответы видеокарты и не выбрасывает кадры по записи.
    Marker("collect_scheduled_steps", "сбор ответов видеокарты по расписанию (render-loop, answer_pace.rs)", True, True),
    Marker("expect_viewfinder_overflow", "вытеснение кадра по записи (raw-frame-stream)", True, True),
    Marker("11replay_gate", "придержка указаний белой по записи (render-loop, white_balance/replay_gate.rs)", True, True),
    # Тексты ошибок водителя (turns/table.rs). Компоновщик выбрасывает их из бинаря, где ошибку никто не печатает,
    # поэтому в бинаре ПК они не обязательны.
    Marker("пошаговый водитель", "тексты ошибок водителя (turns/table.rs)", False, False),
)


class Uncheckable(Exception):
    """Проверить нельзя; текст называет причину."""


def has_symbol_table(image: bytes | mmap.mmap, name: str) -> bool:
    """Есть ли в ELF64 (little-endian) таблица символов `.symtab`."""
    if len(image) < 64 or image[:6] != b"\x7fELF\x02\x01":
        raise Uncheckable(f"{name}: не 64-битный ELF")
    section_offset = struct.unpack_from("<Q", image, 0x28)[0]
    entry_size, entry_count = struct.unpack_from("<HH", image, 0x3A)
    if section_offset + entry_size * entry_count > len(image):
        raise Uncheckable(f"{name}: таблица секций обрезана")
    return any(
        struct.unpack_from("<I", image, section_offset + index * entry_size + 4)[0] == ELF_SECTION_SYMBOL_TABLE
        for index in range(entry_count)
    )


def map_file(path: Path) -> mmap.mmap:
    try:
        with path.open("rb") as handle:
            return mmap.mmap(handle.fileno(), 0, access=mmap.ACCESS_READ)
    except (OSError, ValueError) as error:  # ValueError — пустой файл
        raise Uncheckable(f"{path}: не читается: {error}") from error


def libraries(artifact: Path):
    """Пары (имя, содержимое) нативных библиотек артефакта."""
    if artifact.suffix != ".apk":
        yield str(artifact), map_file(artifact)
        return
    try:
        with zipfile.ZipFile(artifact) as archive:
            names = [name for name in archive.namelist()
                     if name.startswith(APK_LIBRARY_DIRECTORY) and name.endswith(".so")]
            if APPLICATION_LIBRARY not in names:
                raise Uncheckable(f"{artifact}: в APK нет {APPLICATION_LIBRARY}")
            for name in names:
                yield f"{artifact}!{name}", archive.read(name)
    except (OSError, zipfile.BadZipFile) as error:
        raise Uncheckable(f"{artifact}: APK не читается: {error}") from error


def check(artifact: Path, reference: Path) -> int:
    reference_image = map_file(reference)
    if not has_symbol_table(reference_image, str(reference)):
        raise Uncheckable(f"{reference}: в бинаре ПК вырезаны символы, непустоту проверки показать нечем")
    missing = [marker for marker in MARKERS
               if marker.required_in_reference and reference_image.find(marker.text.encode()) < 0]
    if missing:
        names = ", ".join(f"«{marker.text}» ({marker.meaning})" for marker in missing)
        raise Uncheckable(f"{reference}: в бинаре ПК нет меток: {names}; обновите список MARKERS")

    found: list[str] = []
    for name, image in libraries(artifact):
        symbols = has_symbol_table(image, name)
        if not symbols:
            print(f"{name}: символы вырезаны — проверены только строки")
        for marker in MARKERS:
            if (symbols or not marker.is_symbol) and image.find(marker.text.encode()) >= 0:
                found.append(f"{name}: «{marker.text}» — {marker.meaning}")
    if found:
        print("В сборке телефона есть пошаговый режим:", *found, sep="\n  ", file=sys.stderr)
        return EXIT_FOUND
    print(f"{artifact}: пошагового режима нет")
    return EXIT_CLEAN


def main(arguments: list[str]) -> int:
    if len(arguments) != 2:
        print("использование: check-apk-composition.py АРТЕФАКТ(.so|.apk) БИНАРЬ_ПК", file=sys.stderr)
        return EXIT_UNCHECKABLE
    try:
        return check(Path(arguments[0]), Path(arguments[1]))
    except Uncheckable as error:
        print(f"проверить нельзя: {error}", file=sys.stderr)
        return EXIT_UNCHECKABLE


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
