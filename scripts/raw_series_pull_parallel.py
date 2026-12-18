"""Параллельное скачивание файлов одной записи: большие файлы первыми, ошибка одного не рвёт остальные."""

from __future__ import annotations

from concurrent.futures import Future, ThreadPoolExecutor, as_completed
from dataclasses import dataclass

from raw_series_pull_common import FileTransport, PullError
from raw_series_pull_download import FetchResult, ResumableFileDownloader
from raw_series_pull_manifest import FileSeal


@dataclass(frozen=True)
class FileJob:
    """Один файл записи: где он на телефоне, как называется, сколько весит и какая у него печать из манифеста."""

    remote_path: str
    name: str
    size: int
    seal: FileSeal | None


def order_largest_first(jobs: list[FileJob]) -> list[FileJob]:
    """Большие файлы раздаются работникам первыми: так хвост из мелочи не держит один поток, пока остальные простаивают."""
    return sorted(jobs, key=lambda job: (-job.size, job.name))


def fetch_files_in_parallel(
    downloader: ResumableFileDownloader, jobs: list[FileJob], streams: int, transport: FileTransport
) -> list[FetchResult]:
    """Скачивает все файлы пулом из ``streams`` потоков и возвращает результаты в порядке раздачи (большие первыми).

    Ошибка одного файла (``PullError``) не останавливает остальные: дожидаемся всех, их ``.part`` сохраняются, после
    чего поднимается первая ошибка. Любая другая ошибка (диск ПК) поднимается так же после ожидания остальных.
    Ctrl+C и прочие ``BaseException``: передачи отменяются через ``transport.cancel()``, ожидающие файлы снимаются
    с очереди, принятое остаётся в ``.part``.
    """
    ordered = order_largest_first(jobs)
    if not ordered:
        return []
    workers = max(1, min(streams, len(ordered)))
    executor = ThreadPoolExecutor(max_workers=workers, thread_name_prefix="pull")
    futures: list[Future[FetchResult]] = []
    try:
        futures = [
            executor.submit(downloader.fetch, job.remote_path, job.name, job.size, job.seal) for job in ordered
        ]
        for future in as_completed(futures):
            failure = future.exception()
            if failure is not None and not isinstance(failure, Exception):
                raise failure  # Ctrl+C и подобное: не ждём остальных, а отменяем их ниже
    except BaseException:
        transport.cancel()  # Ctrl+C: активные передачи выходят за доли секунды и убирают слушателей на телефоне
        executor.shutdown(wait=True, cancel_futures=True)
        raise
    executor.shutdown(wait=True)
    return _results_or_raise_first_error(futures)


def _results_or_raise_first_error(futures: list[Future[FetchResult]]) -> list[FetchResult]:
    failures = [future.exception() for future in futures if future.exception() is not None]
    if not failures:
        return [future.result() for future in futures]
    first = failures[0]
    if isinstance(first, PullError) and len(failures) > 1:
        raise PullError(f"{first} (файлов с ошибкой: {len(failures)}, остальные скачаны или сохранены в .part)") from first
    raise first
