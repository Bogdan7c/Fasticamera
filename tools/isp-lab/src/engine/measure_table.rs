//! Свёртка мер по кадрам в таблицу: среднее по измеренным кадрам для каждой меры каждой зоны.
//!
//! Чистая логика без GPU: на входе меры `denoise-metrics` по кадрам и отчёты мерцания «до» и «после», на выходе
//! [`MeasureTable`]. Если мера не определена ни в одном кадре, в таблице остаётся причина первого кадра, а не ноль.

use denoise_metrics::{FlickerReport, FrameMeasures, Measurement, ResidualNoise, Unavailable, Zone, ZoneMeasures};

use super::measure_api::{BlotchRow, FlickerRow, MeasureConditions, MeasureTable, NoiseRow, ShiftRow, ZoneRow};

/// Строит таблицу. `frames` — меры измеренных кадров по порядку; пустой список — таблицы нет (вызывающий не
/// должен вызывать без кадров, но пустой вход не паникует: все зоны «нет отсчётов»).
pub fn build_table(
    conditions: MeasureConditions,
    frames: &[FrameMeasures],
    flicker_before: &FlickerReport,
    flicker_after: &FlickerReport,
) -> MeasureTable {
    let zones = Zone::ALL.map(|zone| zone_row(zone, frames, flicker_before, flicker_after));
    MeasureTable::new(conditions, zones)
}

fn zone_row(
    zone: Zone,
    frames: &[FrameMeasures],
    flicker_before: &FlickerReport,
    flicker_after: &FlickerReport,
) -> Measurement<ZoneRow> {
    let measures: Vec<&ZoneMeasures> = frames.iter().filter_map(|frame| frame.zone(zone).as_value()).collect();
    let Some(first) = measures.first() else {
        return Measurement::Unavailable(Unavailable::NoSamples);
    };
    Measurement::Value(ZoneRow {
        quad_count: first.quad_count,
        reference_mean_luma: first.reference_mean_luma,
        luma_noise: noise_row(&measures, |zone| &zone.luma_noise),
        color_noise: noise_row(&measures, |zone| &zone.color_noise),
        texture_retention: mean_measurement(measures.iter().map(|zone| zone.texture_retention)),
        blotches: mean_blotches(&measures),
        luma_shift: shift_row(&measures, |zone| {
            (
                zone.mean_shift.luma.absolute,
                zone.mean_shift.luma.relative_to_zone_mean,
            )
        }),
        red_minus_green_shift: shift_row(&measures, |zone| {
            (
                zone.mean_shift.red_minus_green.absolute,
                zone.mean_shift.red_minus_green.relative_to_zone_mean,
            )
        }),
        blue_minus_green_shift: shift_row(&measures, |zone| {
            (
                zone.mean_shift.blue_minus_green.absolute,
                zone.mean_shift.blue_minus_green.relative_to_zone_mean,
            )
        }),
        flicker: flicker_row(zone, flicker_before, flicker_after),
    })
}

/// Среднее значений меры по кадрам; ни одного значения — причина первого кадра.
fn mean_measurement(outcomes: impl Iterator<Item = Measurement<f64>>) -> Measurement<f64> {
    let mut sum = 0.0;
    let mut count = 0_usize;
    let mut first_reason = None;
    for outcome in outcomes {
        match outcome {
            Measurement::Value(value) => {
                sum += value;
                count += 1;
            }
            Measurement::Unavailable(reason) => {
                first_reason.get_or_insert(reason);
            }
        }
    }
    if count > 0 {
        Measurement::Value(sum / count as f64)
    } else {
        Measurement::Unavailable(first_reason.unwrap_or(Unavailable::NoSamples))
    }
}

/// Среднее обычных чисел по кадрам.
fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0_usize), |(sum, count), value| (sum + value, count + 1));
    if count == 0 { 0.0 } else { sum / count as f64 }
}

fn noise_row(measures: &[&ZoneMeasures], pick: impl Fn(&ZoneMeasures) -> &ResidualNoise) -> NoiseRow {
    let before_rms = mean(measures.iter().map(|zone| pick(zone).before_rms));
    let after_rms = mean(measures.iter().map(|zone| pick(zone).after_rms));
    // Доля — отношение средних, а не среднее долей: кадры с почти нулевым «до» не должны раздувать результат.
    let remaining_share = if before_rms > 0.0 {
        Measurement::Value(after_rms / before_rms)
    } else {
        Measurement::Unavailable(Unavailable::NoNoiseBefore)
    };
    NoiseRow {
        before_rms,
        after_rms,
        reference_noise_rms: mean(measures.iter().map(|zone| pick(zone).reference_noise_rms)),
        remaining_share,
    }
}

fn mean_blotches(measures: &[&ZoneMeasures]) -> Measurement<BlotchRow> {
    let values: Vec<_> = measures
        .iter()
        .filter_map(|zone| zone.color_blotches.as_value())
        .collect();
    if values.is_empty() {
        let reason = measures
            .iter()
            .find_map(|zone| match zone.color_blotches {
                Measurement::Unavailable(reason) => Some(reason),
                Measurement::Value(_) => None,
            })
            .unwrap_or(Unavailable::NoFlatAreas);
        return Measurement::Unavailable(reason);
    }
    Measurement::Value(BlotchRow {
        before_rms: mean(values.iter().map(|blotch| blotch.before_rms)),
        after_rms: mean(values.iter().map(|blotch| blotch.after_rms)),
    })
}

fn shift_row(measures: &[&ZoneMeasures], pick: impl Fn(&ZoneMeasures) -> (f64, Measurement<f64>)) -> ShiftRow {
    ShiftRow {
        absolute: mean(measures.iter().map(|zone| pick(zone).0)),
        relative: mean_measurement(measures.iter().map(|zone| pick(zone).1)),
    }
}

fn flicker_row(zone: Zone, before: &FlickerReport, after: &FlickerReport) -> Measurement<FlickerRow> {
    match (before.zone(zone), after.zone(zone)) {
        (Measurement::Value(before_zone), Measurement::Value(after_zone)) => Measurement::Value(FlickerRow {
            before_luma: before_zone.luma_rms_change,
            after_luma: after_zone.luma_rms_change,
            before_color: before_zone.color_rms_change,
            after_color: after_zone.color_rms_change,
            luma_ratio: after.luma_change_ratio(before, zone),
        }),
        (Measurement::Unavailable(reason), _) | (_, Measurement::Unavailable(reason)) => {
            Measurement::Unavailable(*reason)
        }
    }
}

#[cfg(test)]
#[path = "measure_table_tests.rs"]
mod tests;
