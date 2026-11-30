//! Запись таблицы шума устройства по измеренным подгонкам и её проверка чтением обратно.
//!
//! Формат файла принадлежит `noise-model` ([`DeviceNoiseTable::to_json`] и [`DeviceNoiseTable::parse`]);
//! здесь своей сериализации нет. В таблицу идут только группы «камера × ISO», у которых подгонка состоялась
//! по всем позициям квадрата и есть и тёмная точка, и яркие корзины (кривая, а не одна точка); остальные
//! перечисляются в отчёте с причиной.

use std::path::Path;

use camera_contract::ids::CameraId;
use noise_model::{
    CameraNoiseCurve, ChannelNoise, DeviceIdentity, DeviceNoiseTable, IsoPoint, QuadPosition, TableProvenance,
};
use serde::Serialize;

use crate::error::CalibrationError;
use crate::report::{FitReport, Report, TableEligibility, TableExclusion};

/// Имя инструмента в происхождении таблицы.
const TOOL_NAME: &str = "noise-calibrate";
/// Сессия плана, записываемая в происхождение таблицы, если CLI не задал свою (`--session`).
pub const DEFAULT_SESSION: &str = "denoise 03";

/// Что записано в таблицу и что нет.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TableFileReport {
    /// Куда записан файл.
    pub path: String,
    /// Группы, вошедшие в таблицу.
    pub written: Vec<TableGroupKey>,
    /// Группы, не вошедшие, с причиной.
    pub skipped: Vec<TableSkippedGroup>,
    /// Файл прочитан обратно через `DeviceNoiseTable::parse` и совпал с записанной таблицей.
    pub readback_verified: bool,
}

/// Камера и ISO группы.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableGroupKey {
    /// Камера.
    pub camera: String,
    /// ISO.
    pub iso: u32,
}

/// Группа, не попавшая в таблицу.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TableSkippedGroup {
    /// Группа.
    pub group: TableGroupKey,
    /// Причина.
    pub reason: TableExclusion,
}

fn table_error(message: impl Into<String>) -> CalibrationError {
    CalibrationError::Table {
        message: message.into(),
    }
}

/// Разбирает `Build.MANUFACTURER Build.MODEL` из манифеста: первое слово — производитель, остальное — модель.
pub fn device_identity(device: &str) -> Result<DeviceIdentity, CalibrationError> {
    match device.trim().split_once(' ') {
        Some((manufacturer, model)) if !manufacturer.is_empty() && !model.trim().is_empty() => Ok(DeviceIdentity {
            manufacturer: manufacturer.to_owned(),
            model: model.trim().to_owned(),
        }),
        _ => Err(table_error(format!(
            "устройство «{device}» из манифеста не разобрано на производителя и модель"
        ))),
    }
}

/// Устройство серий отчёта: у всех серий оно обязано совпадать.
pub fn common_device(report: &Report) -> Result<DeviceIdentity, CalibrationError> {
    let first = report
        .series
        .first()
        .ok_or_else(|| table_error("в отчёте нет серий"))?
        .device
        .clone();
    if let Some(other) = report.series.iter().find(|series| series.device != first) {
        return Err(table_error(format!(
            "серии сняты на разных устройствах: «{first}» ({}) и «{}» ({})",
            report.series[0].series_id, other.device, other.series_id
        )));
    }
    device_identity(&first)
}

/// Каналы группы по номеру позиции (`fit.position`, а не по порядку в списке): ровно 4 позиции, без повторов.
fn channels_by_position(
    group: &crate::report::GroupReport,
) -> Result<[ChannelNoise; QuadPosition::COUNT], CalibrationError> {
    let broken = |what: &str| {
        table_error(format!(
            "камера {}, ISO {}: {what} (ошибка отчёта)",
            group.camera, group.iso
        ))
    };
    if group.fits.len() != QuadPosition::COUNT {
        return Err(broken(&format!(
            "подгонок {}, а позиций квадрата {}",
            group.fits.len(),
            QuadPosition::COUNT
        )));
    }
    let mut channels: [Option<ChannelNoise>; QuadPosition::COUNT] = [None; QuadPosition::COUNT];
    for fit in &group.fits {
        let slot = channels
            .get_mut(usize::from(fit.position))
            .ok_or_else(|| broken(&format!("позиция {} вне квадрата 2×2", fit.position)))?;
        if slot.is_some() {
            return Err(broken(&format!("позиция {} повторяется", fit.position)));
        }
        let FitReport::Fitted(numbers) = &fit.measured else {
            return Err(broken("группа помечена годной, но подгонки нет"));
        };
        *slot = Some(ChannelNoise {
            shot: numbers.shot,
            read: numbers.read,
        });
    }
    let mut result = [ChannelNoise { shot: 0.0, read: 0.0 }; QuadPosition::COUNT];
    for (target, source) in result.iter_mut().zip(channels) {
        *target = source.ok_or_else(|| broken("позиция квадрата не покрыта подгонкой"))?;
    }
    Ok(result)
}

/// Устройство выбранных серий: у всех серий оно обязано совпадать (общая проверка и для записи таблицы, и для
/// ворот по таблице).
pub fn device_of_entries(
    series_root: &Path,
    entries: &[crate::index::SeriesEntry],
) -> Result<DeviceIdentity, CalibrationError> {
    let mut first: Option<(String, String)> = None;
    for entry in entries {
        let device = crate::loader::series_device(series_root, entry)?;
        match &first {
            None => first = Some((device, entry.series_id.clone())),
            Some((expected, expected_series)) if *expected != device => {
                return Err(table_error(format!(
                    "серии сняты на разных устройствах: «{expected}» ({expected_series}) и «{device}» ({})",
                    entry.series_id
                )));
            }
            Some(_) => {}
        }
    }
    let (device, _) = first.ok_or_else(|| table_error("нет серий"))?;
    device_identity(&device)
}

/// Собирает таблицу из подгонок отчёта и перечень пропущенных групп.
pub fn build_table(report: &Report, session: &str) -> Result<(DeviceNoiseTable, TableFileReport), CalibrationError> {
    let device = common_device(report)?;
    let mut curves: Vec<(String, Vec<IsoPoint>)> = Vec::new();
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let mut series_ids: Vec<String> = Vec::new();
    for group in &report.groups {
        let key = TableGroupKey {
            camera: group.camera.clone(),
            iso: group.iso,
        };
        match &group.table_eligibility {
            TableEligibility::Excluded { reason } => skipped.push(TableSkippedGroup {
                group: key,
                reason: *reason,
            }),
            TableEligibility::Eligible => {
                let channels = channels_by_position(group)?;
                let point = IsoPoint {
                    iso: group.iso,
                    channels,
                };
                match curves.iter_mut().find(|(camera, _)| *camera == group.camera) {
                    Some((_, points)) => points.push(point),
                    None => curves.push((group.camera.clone(), vec![point])),
                }
                series_ids.extend(group.series_ids.iter().cloned());
                written.push(key);
            }
        }
    }
    if written.is_empty() {
        return Err(table_error("ни одна группа не годится для таблицы"));
    }
    let mut cameras = Vec::new();
    for (camera, mut points) in curves {
        points.sort_by_key(|point| point.iso);
        let id = CameraId::new(camera).map_err(|error| table_error(error.to_string()))?;
        cameras.push(CameraNoiseCurve::new(id, points).map_err(|error| table_error(error.to_string()))?);
    }
    series_ids.sort();
    series_ids.dedup();
    let measured_on = report
        .series
        .iter()
        .filter(|series| series_ids.contains(&series.series_id))
        .map(|series| series.measured_on.clone())
        .max()
        .unwrap_or_default();
    let provenance = TableProvenance {
        tool: TOOL_NAME.to_owned(),
        session: session.to_owned(),
        measured_on,
        series: series_ids,
        gate_tolerance: report.settings.gate_tolerance,
    };
    let table = DeviceNoiseTable::new(device, provenance, cameras).map_err(|error| table_error(error.to_string()))?;
    let file_report = TableFileReport {
        path: String::new(),
        written,
        skipped,
        readback_verified: false,
    };
    Ok((table, file_report))
}

/// Записывает таблицу и сразу читает её обратно: файл должен разобраться и совпасть с записанной таблицей.
pub fn write_table_file(report: &Report, path: &Path, session: &str) -> Result<TableFileReport, CalibrationError> {
    let (table, mut file_report) = build_table(report, session)?;
    let json = table.to_json().map_err(|error| table_error(error.to_string()))?;
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| CalibrationError::OutputIo {
            path: parent.to_owned(),
            source,
        })?;
    }
    std::fs::write(path, &json).map_err(|source| CalibrationError::OutputIo {
        path: path.to_owned(),
        source,
    })?;
    let text = std::fs::read_to_string(path).map_err(|source| CalibrationError::OutputIo {
        path: path.to_owned(),
        source,
    })?;
    let parsed = DeviceNoiseTable::parse(&text, table.device())
        .map_err(|error| table_error(format!("записанный файл не читается обратно: {error}")))?;
    if parsed != table {
        return Err(table_error(
            "файл, прочитанный обратно, не совпал с записанной таблицей",
        ));
    }
    file_report.path = path.display().to_string();
    file_report.readback_verified = true;
    Ok(file_report)
}

/// Читает таблицу устройства для ворот «таблица против замера».
pub fn read_table_file(path: &Path, device: &DeviceIdentity) -> Result<DeviceNoiseTable, CalibrationError> {
    let text = std::fs::read_to_string(path).map_err(|source| CalibrationError::OutputIo {
        path: path.to_owned(),
        source,
    })?;
    DeviceNoiseTable::parse(&text, device).map_err(|error| table_error(error.to_string()))
}

/// Дата `ГГГГ-ММ-ДД` (UTC) по времени в миллисекундах от эпохи (алгоритм гражданской даты по дням от 1970-01-01).
pub fn civil_date(epoch_millis: u64) -> String {
    let days = (epoch_millis / 86_400_000) as i64;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
#[path = "table_export_tests.rs"]
mod tests;
