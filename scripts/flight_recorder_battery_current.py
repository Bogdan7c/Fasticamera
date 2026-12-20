"""Записи ``battery_current`` (доприёмка sim-04): ток и напряжение батареи раз в секунду.

    {"t":..,"k":"battery_current","current_ua":-482000,"discharge_sign":"negative_when_discharging","voltage_mv":4011,
     "battery_temp_dc":312,"charging":"discharging","power_source":"unplugged"}

Зачем: сравнить расход батареи у RAW-сцены и обычного видео (1080p60, 4K60). ``dumpsys battery`` на OnePlus обновляет ток раз в 10–20 с
и для окон до 19 с негоден, поэтому приложение читает ``BatteryManager.CURRENT_NOW`` само, раз в секунду, пока журнал включён.

Поля записи (нет поля — «нет значения», а не ноль):

  * ``current_ua`` — ток, мкА, КАК ОТДАЛА ПЛАТФОРМА (знак вендора). Знак зависит от производителя: по документации Android разряд
    отрицательный, но многие инвертируют. Поэтому приложение знак не «исправляет»;
  * ``discharge_sign`` — соглашение о знаке, если оно задано конфигом (``negative_when_discharging`` / ``positive_when_discharging``);
  * ``voltage_mv``, ``battery_temp_dc`` (десятые °C), ``charging``, ``power_source``.

В выводе инструмента положительное число — РАЗРЯД (батарея отдаёт энергию), независимо от знака вендора. Знак берётся так:

  1. ``--discharge-sign`` в командной строке (если дан);
  2. иначе поле ``discharge_sign`` записей (приложение объявило его по конфигу);
  3. иначе определяется по показаниям на батарее тем же правилом большинства, что у приложения (``detect_discharge_sign``): отсчёты с
     ``power_source = unplugged`` и ``charging`` не ``charging`` с ненулевым током; нужно не меньше ``SIGN_MIN_SAMPLES`` отсчётов и доля
     большинства не меньше ``SIGN_AGREEMENT``. Порог 10, а не 20 как у приложения: записи журнала короче 20 с, а знак — свойство
     устройства, а не окна;
  4. иначе знак неизвестен: числа печатаются как отдала платформа, а сравнение окон помечено «нельзя».

Окна внутри одного журнала: «идёт запись» — от ``header.started_ns`` до конца журнала (``footer.ended_ns``), «записи нет» — всё, что
вне него: это только предыстория (по умолчанию 2 с до нажатия «Запись»), потому что журнал пишется на диск только во время записи.

Сравнивать окна нельзя, если в окне телефон был на внешнем питании или заряжался (ток батареи — разность зарядки и потребления),
источник питания неизвестен, отсчётов нет или знак не определён. Об этом пишется крупно, ``comparable = false``.
"""

from __future__ import annotations

import statistics
from collections import Counter
from dataclasses import dataclass

from flight_recorder_log import Journal, int_field, str_field

KIND = "battery_current"

NEGATIVE_WHEN_DISCHARGING = "negative_when_discharging"
POSITIVE_WHEN_DISCHARGING = "positive_when_discharging"
SIGN_WORDS = {
    NEGATIVE_WHEN_DISCHARGING: "разряд — отрицательный ток платформы",
    POSITIVE_WHEN_DISCHARGING: "разряд — положительный ток платформы",
}
# Слова командной строки ``--discharge-sign`` → слова записи.
SIGN_CLI_CHOICES = {"negative": NEGATIVE_WHEN_DISCHARGING, "positive": POSITIVE_WHEN_DISCHARGING}

POWER_UNPLUGGED = "unplugged"
POWER_UNKNOWN = "unknown"
CHARGING_NOW = "charging"

# Правило определения знака по показаниям на батарее (то же, что ``detect_discharge_sign`` приложения; порог меньше — см. модуль).
SIGN_MIN_SAMPLES = 10
SIGN_AGREEMENT = 0.95
# Меньше стольких отсчётов в окне — среднее печатается, но с пометкой «мало отсчётов».
FEW_SAMPLES = 5

WINDOW_RECORDING = "recording"
WINDOW_NO_RECORDING = "no_recording"

MICROAMPS_PER_MILLIAMP = 1000.0
MILLIWATT_DIVISOR = 1000.0  # мА × мВ = мкВт; в милливатты — делить на 1000
DECICELSIUS_PER_CELSIUS = 10
NS_PER_SECOND = 1e9
ROUND_DIGITS = 3


@dataclass(frozen=True)
class CurrentSample:
    """Один отсчёт: метка журнала ``t`` и поля записи (чего нет или что не того типа — ``None``)."""

    t: int
    current_ua: int | None
    declared_sign: str | None
    voltage_mv: int | None
    battery_temp_dc: int | None
    charging: str
    power_source: str


def current_samples(journal: Journal) -> list[CurrentSample]:
    """Записи ``battery_current`` в порядке времени."""
    samples = [
        CurrentSample(
            t=record["t"],
            current_ua=int_field(record, "current_ua"),
            declared_sign=str_field(record, "discharge_sign"),
            voltage_mv=int_field(record, "voltage_mv"),
            battery_temp_dc=int_field(record, "battery_temp_dc"),
            charging=str_field(record, "charging") or POWER_UNKNOWN,
            power_source=str_field(record, "power_source") or POWER_UNKNOWN,
        )
        for record in journal.records
        if record.get("k") == KIND
    ]
    return sorted(samples, key=lambda sample: sample.t)


# ---- знак ----


@dataclass(frozen=True)
class SignDecision:
    """Какое соглашение о знаке принято и откуда оно взято. ``convention = None`` — знак неизвестен (причина в ``method``)."""

    convention: str | None
    method: str
    warnings: tuple[str, ...] = ()


def _detected_sign(samples: list[CurrentSample]) -> tuple[str | None, str]:
    """Знак по показаниям на батарее: (соглашение или ``None``, пояснение). Правило — как ``detect_discharge_sign`` приложения."""
    usable = [
        sample.current_ua
        for sample in samples
        if sample.current_ua not in (None, 0) and sample.power_source == POWER_UNPLUGGED and sample.charging != CHARGING_NOW
    ]
    positive = sum(1 for value in usable if value > 0)
    negative = len(usable) - positive
    majority, opposing = (positive, negative) if positive >= negative else (negative, positive)
    convention = POSITIVE_WHEN_DISCHARGING if positive >= negative else NEGATIVE_WHEN_DISCHARGING
    evidence = f"{len(usable)} отсчётов на батарее с ненулевым током, против {opposing}"
    if opposing > 0 and majority < SIGN_AGREEMENT * len(usable):
        return None, f"показания на батарее не дают явного большинства ({evidence})"
    if len(usable) < SIGN_MIN_SAMPLES:
        return None, f"на батарее только {len(usable)} отсчётов с ненулевым током, нужно не меньше {SIGN_MIN_SAMPLES}"
    return convention, evidence


def decide_sign(samples: list[CurrentSample], forced: str | None) -> SignDecision:
    """Выбирает соглашение о знаке по порядку: командная строка, поле записей, определение по показаниям."""
    detected, evidence = _detected_sign(samples)
    declared = Counter(sample.declared_sign for sample in samples if sample.declared_sign is not None)
    if forced is not None:
        method, convention = "задан в командной строке (--discharge-sign)", forced
    elif len(declared) == 1 and next(iter(declared)) in SIGN_WORDS:
        method, convention = "объявлен приложением в записях (конфиг camera.scenarios.power.discharge_sign)", next(iter(declared))
    elif declared:
        return SignDecision(None, f"записи объявляют разное или неизвестное соглашение {dict(declared)}")
    elif detected is not None:
        return SignDecision(detected, f"определён по показаниям на батарее ({evidence})")
    else:
        return SignDecision(None, evidence)
    warnings = ()
    if detected is not None and detected != convention:
        warnings = (
            f"принятое соглашение ({convention}) расходится с показаниями на батарее ({evidence} говорят: {detected}): "
            "проверьте знак, иначе ток разряда будет с обратным знаком",
        )
    return SignDecision(convention, method, warnings)


# ---- окна ----


def _journal_end_ns(journal: Journal) -> int | None:
    """Конец записи: ``footer.ended_ns``, у оборванного журнала — последняя запись; нет ни того ни другого — ``None``."""
    ended = int_field(journal.footer or {}, "ended_ns")
    if ended is not None:
        return ended
    return max((record["t"] for record in journal.records), default=None)


def _split_windows(journal: Journal, samples: list[CurrentSample]) -> dict[str, list[CurrentSample]]:
    started, ended = journal.started_ns, _journal_end_ns(journal)
    windows: dict[str, list[CurrentSample]] = {WINDOW_RECORDING: [], WINDOW_NO_RECORDING: []}
    for sample in samples:
        outside = started is not None and (sample.t < started or (ended is not None and sample.t > ended))
        windows[WINDOW_NO_RECORDING if outside else WINDOW_RECORDING].append(sample)
    return windows


def _stats(values: list[float]) -> dict | None:
    if not values:
        return None
    return {
        "mean": round(statistics.fmean(values), ROUND_DIGITS),
        "median": round(statistics.median(values), ROUND_DIGITS),
        "min": round(min(values), ROUND_DIGITS),
        "max": round(max(values), ROUND_DIGITS),
        "n": len(values),
    }


def _blockers(samples: list[CurrentSample], sign: SignDecision) -> list[str]:
    """Почему окно сравнивать нельзя (пусто — можно)."""
    if not samples:
        return ["в окне нет отсчётов"]
    total = len(samples)
    charging = sum(1 for sample in samples if sample.charging == CHARGING_NOW)
    external = Counter(
        sample.power_source for sample in samples if sample.power_source not in (POWER_UNPLUGGED, POWER_UNKNOWN)
    )
    unknown = sum(1 for sample in samples if sample.power_source == POWER_UNKNOWN)
    blockers = []
    if charging or external:
        sources = ", ".join(f"{name} {count}" for name, count in sorted(external.items())) or "источник не назван"
        blockers.append(
            f"телефон был на зарядке или внешнем питании (заряд идёт в {charging} из {total} отсчётов; питание: {sources}): "
            "ток батареи — разность зарядки и потребления, расход приложения не виден"
        )
    if unknown:
        blockers.append(f"источник питания неизвестен в {unknown} из {total} отсчётов: нельзя доказать, что телефон на батарее")
    if sign.convention is None:
        blockers.append(f"знак тока не определён ({sign.method}): ток разряда посчитать нельзя")
    return blockers


def _window_section(samples: list[CurrentSample], sign: SignDecision, label: str) -> dict:
    factor = {NEGATIVE_WHEN_DISCHARGING: -1.0, POSITIVE_WHEN_DISCHARGING: 1.0}.get(sign.convention or "")
    raw_ma = [sample.current_ua / MICROAMPS_PER_MILLIAMP for sample in samples if sample.current_ua is not None]
    discharge_ma = None if factor is None else [factor * value for value in raw_ma]
    power_mw = None
    if factor is not None:
        power_mw = [
            factor * sample.current_ua / MICROAMPS_PER_MILLIAMP * sample.voltage_mv / MILLIWATT_DIVISOR
            for sample in samples
            if sample.current_ua is not None and sample.voltage_mv is not None
        ]
    span_s = round((samples[-1].t - samples[0].t) / NS_PER_SECOND, ROUND_DIGITS) if samples else None
    temperatures = [sample.battery_temp_dc / DECICELSIUS_PER_CELSIUS for sample in samples if sample.battery_temp_dc is not None]
    blockers = _blockers(samples, sign)
    notes = []
    if samples and len(samples) < FEW_SAMPLES:
        notes.append(f"мало отсчётов ({len(samples)}): среднее ненадёжно")
    missing = len(samples) - len(raw_ma)
    if missing:
        notes.append(f"в {missing} из {len(samples)} отсчётов платформа тока не дала (они в среднее не входят)")
    return {
        "label": label,
        "samples": len(samples),
        "span_s": span_s,
        "discharge_ma": None if discharge_ma is None else _stats(discharge_ma),
        "raw_platform_ma": _stats(raw_ma),
        "power_mw": None if power_mw is None else _stats(power_mw),
        "battery_temp_c": None if not temperatures else {"first": temperatures[0], "last": temperatures[-1]},
        "comparable": not blockers,
        "blockers": blockers,
        "notes": notes,
    }


def _recording_label(journal: Journal) -> str:
    return "идёт съёмка RAW-сцены" if journal.is_scene else "идёт запись видео"


def battery_current_summary(journal: Journal, forced_sign: str | None = None) -> dict | None:
    """Раздел ``battery_current`` сводки; ``None``, если в журнале нет ни одного отсчёта (старый журнал или чтение тока не подключено)."""
    samples = current_samples(journal)
    if not samples:
        return None
    sign = decide_sign(samples, forced_sign)
    windows = _split_windows(journal, samples)
    return {
        "samples": len(samples),
        "mode": "scene" if journal.is_scene else "video",
        "sign": {"convention": sign.convention, "method": sign.method},
        "warnings": list(sign.warnings),
        "windows": {
            WINDOW_RECORDING: _window_section(windows[WINDOW_RECORDING], sign, _recording_label(journal)),
            WINDOW_NO_RECORDING: _window_section(windows[WINDOW_NO_RECORDING], sign, "записи нет (предыстория до нажатия «Запись»)"),
        },
    }


# ---- текст ----


def _stat_text(stats: dict | None, unit: str) -> str:
    if stats is None:
        return "нет"
    return f"среднее {stats['mean']:.1f} {unit}, медиана {stats['median']:.1f}, мин {stats['min']:.1f}, макс {stats['max']:.1f}"


def _sign_text(sign: dict) -> str:
    if sign["convention"] is None:
        return f"знак разряда НЕ ОПРЕДЕЛЁН: {sign['method']}; ток ниже — как отдала платформа (укажите --discharge-sign в команде current)"
    return f"знак тока платформы: {SIGN_WORDS[sign['convention']]} ({sign['method']}); в выводе положительное число — РАЗРЯД"


def _window_lines(window: dict) -> list[str]:
    if window["samples"] == 0:
        return [f"  {window['label']}: отсчётов нет"]
    head = f"  {window['label']}: отсчётов {window['samples']} за {window['span_s']:.1f} с"
    if window["discharge_ma"] is not None:
        body = f"ток разряда: {_stat_text(window['discharge_ma'], 'мА')}"
        if window["power_mw"] is not None and window["power_mw"]["n"]:
            body += f"; мощность: среднее {window['power_mw']['mean']:.0f} мВт, медиана {window['power_mw']['median']:.0f}"
    else:
        body = f"ток платформы (знак вендора): {_stat_text(window['raw_platform_ma'], 'мА')}"
    lines = [f"{head}; {body}"]
    lines.extend(f"    замечание: {note}" for note in window["notes"])
    if window["blockers"]:
        lines.append("    СРАВНИВАТЬ НЕЛЬЗЯ:")
        lines.extend(f"      - {blocker}" for blocker in window["blockers"])
    return lines


def render_battery_current_lines(section: dict | None) -> list[str]:
    """Строки сводки; раздела нет — строк нет (журналы без отсчётов остаются как были)."""
    if section is None:
        return []
    lines = [f"Ток батареи (battery_current): отсчётов {section['samples']}; {_sign_text(section['sign'])}"]
    lines.extend(f"  ВНИМАНИЕ: {warning}" for warning in section["warnings"])
    for name in (WINDOW_RECORDING, WINDOW_NO_RECORDING):
        lines.extend(_window_lines(section["windows"][name]))
    return lines
