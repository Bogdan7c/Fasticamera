"""Нагрев и питание (основа, FR24): запись ``power_sample`` и дополнения заголовка (``power_at_start``, ``performance_hint``).

Показание ``power_sample`` приходит с монитора нагрева (≈ раз в 2 с): статус нагрева, запас по нагреву,
температура батареи (десятые °C), зарядка, источник питания, заряд. Модуль сворачивает показания в диапазоны для
``summary`` и ``time`` и печатает их одной строкой. Журналы без этих записей (до сессии 02) — «нет данных», не ошибка.
"""

from __future__ import annotations

from collections import Counter

from flight_recorder_log import int_field, str_field

DECICELSIUS_PER_CELSIUS = 10  # battery_temp_dc — десятые доли градуса


def _number(record: dict, name: str) -> float | None:
    """Число поля (целое или дробное, не ``bool``) или ``None``."""
    value = record.get(name)
    return None if isinstance(value, bool) or not isinstance(value, (int, float)) else float(value)


def _range_of(values: list[float]) -> dict | None:
    return {"min": min(values), "max": max(values)} if values else None


def power_range(samples: list[dict]) -> dict:
    """Диапазоны по показаниям: статусы нагрева, запас, температура батареи (°C), зарядка, источник, заряд."""
    ordered = sorted(samples, key=lambda sample: sample["t"])
    headroom = [v for s in ordered if (v := _number(s, "headroom")) is not None]
    temps = [v / DECICELSIUS_PER_CELSIUS for s in ordered if (v := _number(s, "battery_temp_dc")) is not None]
    levels = [v for s in ordered if (v := int_field(s, "battery_level_pct")) is not None]
    return {
        "samples": len(ordered),
        "thermal_status": dict(Counter(str_field(s, "thermal_status") or "?" for s in ordered)),
        "thermal_first": str_field(ordered[0], "thermal_status") if ordered else None,
        "thermal_last": str_field(ordered[-1], "thermal_status") if ordered else None,
        "headroom": _range_of(headroom),
        "battery_temp_c": _range_of(temps),
        "charging": dict(Counter(str_field(s, "charging") or "?" for s in ordered)),
        "power_source": dict(Counter(str_field(s, "power_source") or "?" for s in ordered)),
        "battery_level_pct": {"first": levels[0], "last": levels[-1]} if levels else None,
    }


def power_at_start(header: dict) -> dict | None:
    """``header.power_at_start`` (зарядка и батарея на старте записи); у журналов до сессии 02 его нет."""
    value = header.get("power_at_start")
    return value if isinstance(value, dict) else None


def performance_hint_mode(header: dict) -> str | None:
    """Режим подсказки системе из заголовка: ``"выключена"``, ``"шаг видео, цель <доля> периода"``; нет поля — ``None``."""
    value = header.get("performance_hint")
    if not isinstance(value, dict):
        return None
    mode = str_field(value, "mode")
    if mode == "off":
        return "выключена"
    if mode == "video_step":
        fraction = _number(value, "target_fraction")
        return "шаг видео" + ("" if fraction is None else f", цель {fraction:g} периода кадра")
    return f"неизвестный режим {mode!r}"


def _counts_text(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _range_text(value: dict | None, unit: str = "", digits: int = 2) -> str:
    if value is None:
        return "нет"
    return f"{value['min']:.{digits}f}..{value['max']:.{digits}f}{unit}"


def render_power_lines(power: dict) -> list[str]:
    """Строки про нагрев и питание за отрезок (``power_range``); пусто — одна строка «нет показаний»."""
    if not power["samples"]:
        return ["Нагрев и питание: показаний power_sample нет (журнал старше сессии 02 или запись короче опроса)"]
    level = power["battery_level_pct"]
    level_text = "нет" if level is None else f"{level['first']}% -> {level['last']}%"
    return [
        f"Нагрев: статус {_counts_text(power['thermal_status'])} (первый {power['thermal_first']}, последний {power['thermal_last']}); "
        f"запас {_range_text(power['headroom'])}; показаний {power['samples']}",
        f"Батарея: температура {_range_text(power['battery_temp_c'], ' °C', 1)}, заряд {level_text}; "
        f"зарядка {_counts_text(power['charging'])}; источник {_counts_text(power['power_source'])}",
    ]


def render_power_at_start(start: dict | None) -> str:
    """Строка про зарядку на старте записи (``header.power_at_start``, см. ``power_at_start``); ``None`` — поля нет."""
    if start is None:
        return "Зарядка на старте: н/д (в заголовке нет power_at_start)"
    temp = _number(start, "battery_temp_dc")
    temp_text = "н/д" if temp is None else f"{temp / DECICELSIUS_PER_CELSIUS:.1f} °C"
    level = int_field(start, "battery_level_pct")
    return (
        f"Зарядка на старте: {start.get('charging', '?')}, источник {start.get('power_source', '?')}, "
        f"батарея {temp_text}, заряд {'н/д' if level is None else f'{level}%'}"
    )
