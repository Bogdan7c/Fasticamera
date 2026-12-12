"""Команда ``reconcile``: сверка пакетов видеофайла с журналом один к одному.

Сверяем два списка времён в мкс относительно начала файла: пакеты дорожки (ffprobe) и записи
``muxer_packet`` с ``track=video`` и ``outcome=written`` (``file_pts_us``). Числа равны, времена совпадают
в допуске (контейнер хранит время в своих тиках; сам допуск зависит от муксера из заголовка журнала), у каждой
пары совпадает размер пакета в байтах (личность пакета), у каждого пакета есть подача, а для ``kind=live`` ещё и
``camera_frame`` и ``video_step`` (кадр камеры → шаг → подача → пакет в файле).
"""

from __future__ import annotations

from dataclasses import dataclass
from statistics import median

from flight_recorder_config import Thresholds, pts_tolerance_for
from flight_recorder_log import Journal, int_field
from flight_recorder_timeline import LINK_AMBIGUOUS, LINK_NO_SUBMIT, Timeline
from flight_recorder_video import VideoPacketTime


@dataclass(frozen=True)
class JournalPacketTime:
    """Видеопакет по записи ``muxer_packet`` журнала: время в файле и размер (``None`` — в записи его нет)."""

    pts_us: int
    size_bytes: int | None


def _journal_packets(timeline: Timeline) -> list[JournalPacketTime]:
    """Записанные видеопакеты журнала по возрастанию времени в файле."""
    packets = [JournalPacketTime(int(packet["file_pts_us"]), int_field(packet, "size_bytes")) for packet in timeline.video_packets]
    return sorted(packets, key=lambda packet: packet.pts_us)


def _pair_by_time(
    journal_packets: list[JournalPacketTime], file_packets: list[VideoPacketTime], tolerance_us: int
) -> tuple[list[tuple[JournalPacketTime, VideoPacketTime]], list[JournalPacketTime], list[VideoPacketTime]]:
    """Сливает два списка, отсортированных по времени: (пары, только в журнале, только в файле).

    Одно расхождение (лишний или потерянный пакет) не сдвигает остальные пары: слияние по времени, а не по индексу.
    """
    pairs: list[tuple[JournalPacketTime, VideoPacketTime]] = []
    journal_only: list[JournalPacketTime] = []
    file_only: list[VideoPacketTime] = []
    journal_index = file_index = 0
    while journal_index < len(journal_packets) and file_index < len(file_packets):
        journal_packet, file_packet = journal_packets[journal_index], file_packets[file_index]
        if abs(journal_packet.pts_us - file_packet.pts_us) <= tolerance_us:
            pairs.append((journal_packet, file_packet))
            journal_index += 1
            file_index += 1
        elif journal_packet.pts_us < file_packet.pts_us:
            journal_only.append(journal_packet)
            journal_index += 1
        else:
            file_only.append(file_packet)
            file_index += 1
    journal_only.extend(journal_packets[journal_index:])
    file_only.extend(file_packets[file_index:])
    return pairs, journal_only, file_only


def _size_problems(pairs: list[tuple[JournalPacketTime, VideoPacketTime]]) -> list[dict]:
    """Пара совпала по времени, но это может быть чужой пакет: размеры в байтах у настоящей пары равны точно."""
    problems = []
    for journal_packet, file_packet in pairs:
        if journal_packet.size_bytes is None:
            problems.append(
                {
                    "problem": "size_missing",
                    "pts_us": journal_packet.pts_us,
                    "file_size_bytes": file_packet.size_bytes,
                    "text": f"в записи журнала нет size_bytes: пакет файла pts={file_packet.pts_us} мкс ({file_packet.size_bytes} байт) по размеру не проверить",
                }
            )
        elif journal_packet.size_bytes != file_packet.size_bytes:
            problems.append(
                {
                    "problem": "size_mismatch",
                    "pts_us": journal_packet.pts_us,
                    "journal_size_bytes": journal_packet.size_bytes,
                    "file_size_bytes": file_packet.size_bytes,
                    "text": f"размер пакета не сходится: в журнале {journal_packet.size_bytes} байт, в файле {file_packet.size_bytes} байт "
                    f"(время совпало, пакет другой)",
                }
            )
    return problems


def _constant_shift_us(journal_pts: list[int], file_pts: list[int], tolerance_us: int) -> int | None:
    """Если числа равны и ВСЕ пакеты сдвинуты на одно и то же время (больше допуска) — вернёт сдвиг."""
    if len(journal_pts) != len(file_pts) or not journal_pts:
        return None
    shifts = [j - f for j, f in zip(journal_pts, file_pts)]
    typical = int(median(shifts))
    if abs(typical) > tolerance_us and all(abs(shift - typical) <= tolerance_us for shift in shifts):
        return typical
    return None


def _missing_links(timeline: Timeline) -> list[dict]:
    problems = []
    for link in timeline.packet_links:
        packet = link.packet
        base = {"file_pts_us": packet["file_pts_us"], "raw_pts_us": packet["raw_pts_us"]}
        if link.status == LINK_NO_SUBMIT:
            problems.append({**base, "problem": "no_submit", "text": "у пакета нет подачи в кодер"})
        elif link.status == LINK_AMBIGUOUS:
            problems.append({**base, "problem": "ambiguous_submit", "text": f"пакет подходит к {len(link.candidates)} подачам (неоднозначно)"})
        elif link.submit is not None and link.submit.get("kind") == "live":
            problems.extend(_live_chain_problems(timeline, link.submit, base))
    return problems


def _live_chain_problems(timeline: Timeline, submit: dict, base: dict) -> list[dict]:
    sensor_ns = int_field(submit, "sensor_ns")
    frame = None if sensor_ns is None else timeline.frame(sensor_ns)
    found = []
    if frame is None or frame.camera_frame is None:
        found.append({**base, "problem": "no_camera_frame", "sensor_ns": sensor_ns, "text": "у живого пакета нет записи camera_frame"})
    if frame is None or not frame.video_steps:
        found.append({**base, "problem": "no_video_step", "sensor_ns": sensor_ns, "text": "у живого пакета нет записи video_step"})
    return found


def reconcile(journal: Journal, timeline: Timeline, file_packets: list[VideoPacketTime], thresholds: Thresholds) -> dict:
    """Результат сверки: словарь с ``ok`` и перечнем расхождений (полным; печать обрезает потребитель)."""
    tolerance = pts_tolerance_for(journal.header, thresholds)
    journal_packets = _journal_packets(timeline)
    journal_pts = [packet.pts_us for packet in journal_packets]
    file_pts = [packet.pts_us for packet in file_packets]
    pairs, journal_only, file_only = _pair_by_time(journal_packets, file_packets, tolerance.tolerance_us)
    shift = _constant_shift_us(journal_pts, file_pts, tolerance.tolerance_us)
    mismatches: list[dict] = []
    if shift is not None:
        mismatches.append(
            {
                "problem": "constant_shift",
                "shift_us": shift,
                "text": f"все {len(journal_pts)} пакетов журнала сдвинуты относительно файла на {shift} мкс "
                "(начало отсчёта файла не совпало с журналом?)",
            }
        )
    else:
        mismatches.extend(
            {"problem": "journal_only", "pts_us": packet.pts_us, "text": f"в журнале есть пакет file_pts_us={packet.pts_us}, в файле его нет"}
            for packet in journal_only
        )
        mismatches.extend(
            {"problem": "file_only", "pts_us": packet.pts_us, "text": f"в файле есть пакет pts={packet.pts_us} мкс, записи в журнале нет"}
            for packet in file_only
        )
    if shift is None:  # при общем сдвиге времени пары «по времени» случайны, сравнивать по ним размеры бессмысленно
        mismatches.extend(_size_problems(pairs))
    links = _missing_links(timeline)
    warnings = list(journal.warnings)
    if tolerance.warning is not None:
        warnings.append(tolerance.warning)
    return {
        "journal_packets": len(journal_pts),
        "file_packets": len(file_pts),
        "matched": len(pairs),
        "max_delta_us": max((abs(j.pts_us - f.pts_us) for j, f in pairs), default=0),
        "tolerance_us": tolerance.tolerance_us,
        "muxer_backend": tolerance.muxer_backend,
        "mismatches": mismatches,
        "link_problems": links,
        "warnings": warnings,
        "ok": not mismatches and not links and len(journal_pts) == len(file_pts),
    }


def render_reconcile_text(result: dict, limit: int) -> str:
    backend = result["muxer_backend"] or "не указан"
    head = (
        f"Пакетов: в журнале {result['journal_packets']}, в файле {result['file_packets']}; "
        f"совпало по времени {result['matched']} (макс. отклонение {result['max_delta_us']} мкс, "
        f"допуск {result['tolerance_us']} мкс для муксера {backend})"
    )
    lines = [head, "СОШЛОСЬ: один к одному" if result["ok"] else "РАСХОЖДЕНИЯ:"]
    problems = [*result["mismatches"], *result["link_problems"]]
    for problem in problems[:limit]:
        where = problem.get("file_pts_us", problem.get("pts_us"))
        prefix = f"  pts={where}: " if where is not None else "  "
        lines.append(prefix + problem["text"])
    if len(problems) > limit:
        lines.append(f"  ... и ещё {len(problems) - limit} (все — в --json)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in result["warnings"])
    return "\n".join(lines)
