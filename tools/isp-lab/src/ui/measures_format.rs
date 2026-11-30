//! Русские подписи таблицы мер: строки, ячейки по зонам яркости и подсказки. Чистые функции без egui — проверяются
//! тестами без экрана.
//!
//! Значения шума и сдвигов — в процентах белого (линейные значения мозаики до тона и вида: 1 % — одна сотая диапазона
//! чёрный…белый). Доли («осталось», «сохранено») — в процентах от «до» и от эталона.

use denoise_metrics::{Measurement, Unavailable, Zone};

use crate::engine::api::SeriesSummary;
use crate::engine::measure_api::{
    FlickerRow, MeasurePhase, MeasureProgress, MeasureTable, MeasuresState, NoiseRow, ShiftRow, ZoneRow,
};

use super::format::{decimal, plural};

/// Одна строка таблицы: подпись, подсказка и по ячейке на каждую зону яркости (порядок `Zone::ALL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MeasureLine {
    /// Подпись строки.
    pub(super) label: &'static str,
    /// Что значит мера (при наведении).
    pub(super) hint: &'static str,
    /// Ячейки по зонам.
    pub(super) cells: [String; denoise_metrics::ZONE_COUNT],
}

/// Название зоны яркости.
pub(super) fn zone_title(zone: Zone) -> &'static str {
    match zone {
        Zone::DeepShadows => "Глубокие тени",
        Zone::Shadows => "Тени",
        Zone::Midtones => "Середина",
        Zone::Highlights => "Света",
    }
}

/// Почему меры нет — словами.
pub(super) fn unavailable_text(reason: Unavailable) -> &'static str {
    match reason {
        Unavailable::NoSamples => "нет отсчётов",
        Unavailable::NoReferenceTexture => "в эталоне нет фактуры",
        Unavailable::NoNoiseBefore => "шума «до» нет",
        Unavailable::NoFlatAreas => "нет ровных участков",
        Unavailable::ReferenceMeanNearZero => "среднее эталона ≈ 0",
    }
}

/// Значение в процентах белого: `0,84 %`.
fn percent_of_white(value: f64) -> String {
    format!("{} %", decimal(value * 100.0, 2))
}

/// Доля в процентах: `62 %`.
fn share_percent(value: f64) -> String {
    format!("{} %", decimal(value * 100.0, 0))
}

/// Число с явным знаком: `+0,04 %`, `−0,12 %`.
fn signed_percent_of_white(value: f64) -> String {
    let sign = if value < 0.0 { '−' } else { '+' };
    format!("{sign}{} %", decimal(value.abs() * 100.0, 2))
}

fn or_reason<T>(measurement: &Measurement<T>, show: impl FnOnce(&T) -> String) -> String {
    match measurement {
        Measurement::Value(value) => show(value),
        Measurement::Unavailable(reason) => unavailable_text(*reason).to_owned(),
    }
}

fn noise_pair(row: &NoiseRow) -> String {
    format!(
        "{} » {}",
        percent_of_white(row.before_rms),
        percent_of_white(row.after_rms)
    )
}

fn shift_text(shift: &ShiftRow) -> String {
    let relative = match &shift.relative {
        Measurement::Value(value) => format!(" ({} от среднего)", signed_share(*value)),
        Measurement::Unavailable(_) => String::new(),
    };
    format!("{}{relative}", signed_percent_of_white(shift.absolute))
}

fn signed_share(value: f64) -> String {
    let sign = if value < 0.0 { '−' } else { '+' };
    format!("{sign}{} %", decimal(value.abs() * 100.0, 1))
}

fn flicker_text(row: &FlickerRow) -> String {
    let ratio = or_reason(&row.luma_ratio, |ratio| format!(", ×{}", decimal(*ratio, 2)));
    format!(
        "{} » {}{}",
        percent_of_white(row.before_luma),
        percent_of_white(row.after_luma),
        // Причина без числа читается после запятой как пояснение; число — как «×0,52».
        if ratio.starts_with(", ×") {
            ratio
        } else {
            format!(", {ratio}")
        }
    )
}

/// Строки таблицы по таблице мер.
pub(super) fn measure_lines(table: &MeasureTable) -> Vec<MeasureLine> {
    let cells = |show: &dyn Fn(&ZoneRow) -> String| -> [String; denoise_metrics::ZONE_COUNT] {
        Zone::ALL.map(|zone| or_reason(table.zone(zone), |row| show(row)))
    };
    vec![
        MeasureLine {
            label: "Шум яркости: до » после",
            hint: "Разброс яркости кадра вокруг эталона «чистого кадра» (без шума самого эталона), \
                   в процентах белого. Меньше — тише.",
            cells: cells(&|row| noise_pair(&row.luma_noise)),
        },
        MeasureLine {
            label: "Осталось шума яркости",
            hint: "Шум «после» к шуму «до». 100 % — шумодав ничего не убрал, 0 % — убрал весь шум.",
            cells: cells(&|row| or_reason(&row.luma_noise.remaining_share, |share| share_percent(*share))),
        },
        MeasureLine {
            label: "Шум цвета: до » после",
            hint: "То же для цветных разностей R−G и B−G: цветные крапинки на ровном месте.",
            cells: cells(&|row| noise_pair(&row.color_noise)),
        },
        MeasureLine {
            label: "Осталось цветного шума",
            hint: "Цветной шум «после» к «до».",
            cells: cells(&|row| or_reason(&row.color_noise.remaining_share, |share| share_percent(*share))),
        },
        MeasureLine {
            label: "Фактура сохранена",
            hint: "Какая доля мелких деталей эталона (ткань, листва) осталась после шумодава. \
                   100 % — все на месте, ниже — шумодав их стирает. Сверяйте с видом «что убрано».",
            cells: cells(&|row| or_reason(&row.texture_retention, |share| share_percent(*share))),
        },
        MeasureLine {
            label: "Цветные пятна: до » после",
            hint: "Медленные колебания цвета на ровных тёмных участках: цветные пятна на стене или небе, \
                   в процентах белого.",
            cells: cells(&|row| {
                or_reason(&row.blotches, |blotch| {
                    format!(
                        "{} » {}",
                        percent_of_white(blotch.before_rms),
                        percent_of_white(blotch.after_rms)
                    )
                })
            }),
        },
        MeasureLine {
            label: "Сдвиг яркости",
            hint: "Среднее «после» минус эталон. Шумодав не должен менять яркость: сдвиг в тенях — тёмные \
                   места светлеют или чернеют. В скобках — доля от среднего зоны.",
            cells: cells(&|row| shift_text(&row.luma_shift)),
        },
        MeasureLine {
            label: "Сдвиг цвета R−G",
            hint: "Сдвиг среднего красного относительно зелёного: цветной оттенок, который шумодав внёс в зону.",
            cells: cells(&|row| shift_text(&row.red_minus_green_shift)),
        },
        MeasureLine {
            label: "Сдвиг цвета B−G",
            hint: "Сдвиг среднего синего относительно зелёного.",
            cells: cells(&|row| shift_text(&row.blue_minus_green_shift)),
        },
        MeasureLine {
            label: "Мерцание яркости: до » после",
            hint: "Насколько яркость пикселя меняется от кадра к кадру на неподвижной сцене. После «×» — во сколько \
                   раз изменилось. Меньше — спокойнее картинка.",
            cells: cells(&|row| or_reason(&row.flicker, flicker_text)),
        },
    ]
}

/// Заголовок колонки зоны: название, число квадратов и среднее эталона.
pub(super) fn zone_header(table: &MeasureTable, zone: Zone) -> String {
    match table.zone(zone) {
        Measurement::Value(row) => format!(
            "{}\n{} {} · среднее {}",
            zone_title(zone),
            row.quad_count,
            plural(row.quad_count as u64, "квадрат", "квадрата", "квадратов"),
            percent_of_white(row.reference_mean_luma),
        ),
        Measurement::Unavailable(reason) => format!("{}\n{}", zone_title(zone), unavailable_text(*reason)),
    }
}

/// Условия расчёта одной строкой («по 6 кадрам, эталон из 6, 3 пары для мерцания, 41 мс на кадр»).
pub(super) fn conditions_line(table: &MeasureTable) -> String {
    let gaps = if table.gaps_in_measured_frames > 0 {
        format!(
            "; в измеренных кадрах {} {} записи",
            table.gaps_in_measured_frames,
            plural(table.gaps_in_measured_frames as u64, "пропуск", "пропуска", "пропусков")
        )
    } else {
        String::new()
    };
    format!(
        "Измерено {} {}, эталон из {} {}, пар для мерцания: {}; {} мс на кадр{gaps}",
        table.measured_frames,
        plural(table.measured_frames as u64, "кадр", "кадра", "кадров"),
        table.reference_frames,
        plural(table.reference_frames as u64, "кадра", "кадров", "кадров"),
        table.flicker_pairs,
        decimal(table.milliseconds_per_measured_frame, 0),
    )
}

/// Ход работы словами: «Эталон: кадр 3 из 6».
pub(super) fn progress_text(progress: MeasureProgress) -> String {
    let part = match progress.phase {
        MeasurePhase::Reference => "Эталон",
        MeasurePhase::Measuring => "Меряем",
    };
    format!("{part}: {} из {}", progress.done, progress.total)
}

/// Доля готового для полосы хода (0…1).
pub(super) fn progress_fraction(progress: MeasureProgress) -> f32 {
    // Эталон и измерение — две равные по числу кадров части одной полосы: сначала левая половина, потом правая.
    if progress.total == 0 {
        return 0.0;
    }
    let part = progress.done as f32 / progress.total as f32;
    match progress.phase {
        MeasurePhase::Reference => part * 0.5,
        MeasurePhase::Measuring => 0.5 + part * 0.5,
    }
}

/// Строка состояния мер для окна (без таблицы). `None` — показывать нечего.
pub(super) fn state_text(state: &MeasuresState) -> Option<String> {
    match state {
        MeasuresState::Idle | MeasuresState::Finished(_) => None,
        MeasuresState::Running(progress) => Some(progress_text(*progress)),
        MeasuresState::Interrupted(progress) => Some(format!(
            "Расчёт прерван ({}): таблицы нет, запустите заново",
            progress_text(*progress).to_lowercase()
        )),
        MeasuresState::Failed(reason) => Some(format!("Меры не посчитаны: {reason}")),
    }
}

/// Можно ли запускать расчёт: нужна открытая серия.
pub(super) fn can_start(series: Option<&SeriesSummary>) -> bool {
    series.is_some()
}

#[cfg(test)]
#[path = "measures_format_tests.rs"]
mod tests;
