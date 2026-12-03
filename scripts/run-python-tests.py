#!/usr/bin/env python3
"""Параллельный запуск Python-тестов из scripts/tests через ProcessPoolExecutor.

Каждый модуль `test_*.py` запускается отдельным `python3 -m unittest <module>` в своей
изолированной подпроцессной среде. Вывод упавших модулей печатается полностью без перемешивания,
а при провале хотя бы одного модуля (или пустом каталоге) возвращается код 1.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import time
from concurrent.futures import ProcessPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path

TESTS_RAN_PATTERN = re.compile(r"Ran (\d+) tests? in ")


@dataclass(frozen=True)
class ModuleResult:
    """Результат прогона одного тестового модуля."""

    module: str
    returncode: int
    elapsed_seconds: float
    test_count: int
    stdout: str
    stderr: str


def default_jobs(cpu_count: int | None = None) -> int:
    """Умеренный бюджет потоков (~75% ядер), чтобы не душить ПК."""
    env_override = os.environ.get("FASTICAMERA_CI_JOBS", "").strip()
    if env_override.isdigit() and int(env_override) >= 1:
        return int(env_override)
    cores = cpu_count if cpu_count is not None else (os.cpu_count() or 1)
    if cores <= 2:
        return max(1, cores)
    if cores <= 4:
        return cores - 1
    return max(1, (cores * 3) // 4)


def run_module(tests_dir: str, module_name: str) -> ModuleResult:
    """Запускает один модуль `unittest` и собирает его вывод и счётчик тестов."""
    started = time.monotonic()
    completed = subprocess.run(
        [sys.executable, "-m", "unittest", module_name],
        cwd=tests_dir,
        capture_output=True,
        text=True,
        check=False,
    )
    elapsed = time.monotonic() - started
    match = TESTS_RAN_PATTERN.search(completed.stderr)
    test_count = int(match.group(1)) if match else 0
    return ModuleResult(
        module=module_name,
        returncode=completed.returncode,
        elapsed_seconds=elapsed,
        test_count=test_count,
        stdout=completed.stdout,
        stderr=completed.stderr,
    )


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Параллельный запуск Python-тестов Fasticamera.")
    default_dir = Path(__file__).resolve().parent / "tests"
    parser.add_argument("--tests-dir", type=Path, default=default_dir, help="Каталог с test_*.py")
    parser.add_argument("--jobs", "-j", type=int, default=default_jobs(), help="Число воркеров")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    tests_dir = args.tests_dir.resolve()
    modules = sorted(path.stem for path in tests_dir.glob("test_*.py"))
    if not modules:
        print(f"ошибка: в {tests_dir} не найдено ни одного test_*.py", file=sys.stderr)
        return 1

    workers = max(1, min(args.jobs, len(modules)))
    started = time.monotonic()
    results_by_module: dict[str, ModuleResult] = {}

    with ProcessPoolExecutor(max_workers=workers) as pool:
        futures = {pool.submit(run_module, str(tests_dir), mod): mod for mod in modules}
        for future in as_completed(futures):
            result = future.result()
            results_by_module[result.module] = result

    wall_seconds = time.monotonic() - started
    failed = [results_by_module[mod] for mod in modules if results_by_module[mod].returncode != 0]
    total_tests = sum(res.test_count for res in results_by_module.values())

    for res in failed:
        print(f"\n=== FAIL: {res.module} ({res.elapsed_seconds:.2f}s, code={res.returncode}) ===", file=sys.stderr)
        if res.stdout:
            print(res.stdout, file=sys.stderr, end="" if res.stdout.endswith("\n") else "\n")
        if res.stderr:
            print(res.stderr, file=sys.stderr, end="" if res.stderr.endswith("\n") else "\n")

    passed_count = len(modules) - len(failed)
    print(
        f"Python-тесты: {passed_count}/{len(modules)} модулей ({total_tests} тестов) за {wall_seconds:.2f}s "
        f"[воркеров: {workers}]",
        file=sys.stderr,
    )
    if failed:
        failed_names = ", ".join(res.module for res in failed)
        print(f"ошибка: упали модули Python-тестов: {failed_names}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
