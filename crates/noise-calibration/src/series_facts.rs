//! Факты серии, нужные замеру: уровни, профиль телефона, ISO, тепловой статус.

use std::sync::Arc;

use camera_contract::frame_passport::{FrameCaptureMeta, NoiseProfile, StreamPassport};
use camera_contract::ids::CameraId;
use noise_model::{
    FrameNoiseFacts, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseModelSource, ProfilePlausibility,
    ProfileRejection,
};
use raw_series::{SeriesManifest, WrittenFrame};
use serde::Serialize;

use crate::levels::{ChannelLevels, LevelsSource};

/// Профиль телефона серии: итог разбора по `noise-model`, исходы различимы.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PhoneProfileStatus {
    /// Профиль есть и правдоподобен.
    Ready(NoiseModel),
    /// Ни в одном кадре серии профиля нет.
    Absent,
    /// Профиль есть, но не прошёл проверку правдоподобия.
    Rejected(ProfileRejection),
}

/// Профиль серии и его устойчивость по кадрам.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesProfile {
    /// Итог по профилю ПЕРВОГО кадра, у которого он есть.
    pub status: PhoneProfileStatus,
    /// Сколько разных профилей встретилось в кадрах (больше одного — сам по себе факт для отчёта).
    pub distinct_profiles: usize,
    /// Кадров без профиля (нет пары метаданных или HAL ключ не отдал).
    pub frames_without_profile: usize,
}

/// Факты серии, собранные по манифесту и журналу кадров.
#[derive(Debug, Clone)]
pub struct SeriesFacts {
    /// Сколько кадров записано.
    pub frame_count: u32,
    /// Различные ISO из метаданных кадров (по возрастанию).
    pub iso_values: Vec<u32>,
    /// Выдержка первого кадра с метаданными, нс.
    pub exposure_ns: Option<u64>,
    /// Тепловой статус платформы на старте серии.
    pub thermal_status: Option<String>,
    /// Уровни чёрного/белого, выбранные для нормировки.
    pub levels: ChannelLevels,
    /// Статический чёрный паспорта потока по позициям квадрата, DN.
    pub static_black: [f64; 4],
    /// Динамический чёрный (среднее по кадрам), если он есть у каждого кадра с метаданными.
    pub dynamic_black: Option<[f64; 4]>,
    /// Профиль телефона.
    pub profile: SeriesProfile,
    /// Паспорт потока (мозаика, виньетирование, геометрия).
    pub stream: Arc<StreamPassport>,
    /// Профиль шума первого кадра, у которого он есть (вход единого источника модели).
    pub first_phone_profile: Option<NoiseProfile>,
    /// Устройство из манифеста серии (`Build.MANUFACTURER Build.MODEL`).
    pub device: String,
    /// Время начала серии по часам телефона, мс от эпохи.
    pub started_wall_clock_millis: u64,
}

impl SeriesFacts {
    /// Собирает факты. Динамические уровни берутся, только если они есть у КАЖДОГО кадра с метаданными.
    pub fn collect(manifest: &SeriesManifest, stream: Arc<StreamPassport>, written: &[WrittenFrame]) -> Self {
        let details: Vec<_> = written
            .iter()
            .filter_map(|frame| frame.capture.details().copied())
            .collect();
        let mut iso_values: Vec<u32> = details.iter().filter_map(|d| d.result.sensitivity_iso).collect();
        iso_values.sort_unstable();
        iso_values.dedup();
        let exposure_ns = details
            .iter()
            .find_map(|d| d.result.exposure_time)
            .map(|time| u64::try_from(time.as_nanos()).unwrap_or(u64::MAX));
        let (levels, dynamic_black) = pick_levels(&stream, written);
        Self {
            frame_count: u32::try_from(written.len()).unwrap_or(u32::MAX),
            iso_values,
            exposure_ns,
            thermal_status: manifest
                .start_facts
                .thermal
                .as_ref()
                .map(|thermal| thermal.status.clone()),
            levels,
            static_black: stream.static_levels.black_level_pattern.map(f64::from),
            dynamic_black,
            profile: pick_profile(&stream.camera, written),
            first_phone_profile: first_profile(written),
            device: manifest.environment.device.clone(),
            started_wall_clock_millis: u64::try_from(manifest.started.wall_clock_millis).unwrap_or(0),
            stream,
        }
    }
}

/// Динамические уровни (среднее по кадрам), если есть у всех кадров; иначе статические.
fn pick_levels(stream: &StreamPassport, written: &[WrittenFrame]) -> (ChannelLevels, Option<[f64; 4]>) {
    let static_black = stream.static_levels.black_level_pattern.map(f64::from);
    let static_white = f64::from(stream.static_levels.white_level);
    let all_details: Vec<_> = written.iter().map(|frame| frame.capture.details()).collect();
    let dynamic_black: Option<Vec<[f32; 4]>> = all_details
        .iter()
        .map(|details| details.and_then(|d| d.color.dynamic_black_level))
        .collect();
    let dynamic_white: Option<Vec<u32>> = all_details
        .iter()
        .map(|details| details.and_then(|d| d.color.dynamic_white_level))
        .collect();
    match (dynamic_black, dynamic_white) {
        (Some(blacks), Some(whites)) if !blacks.is_empty() => {
            let count = blacks.len() as f64;
            let mut black = [0.0; 4];
            for frame_black in &blacks {
                for (slot, value) in black.iter_mut().zip(frame_black) {
                    *slot += f64::from(*value) / count;
                }
            }
            let white = whites.iter().map(|w| f64::from(*w)).sum::<f64>() / whites.len() as f64;
            (
                ChannelLevels {
                    black,
                    white,
                    source: LevelsSource::Dynamic,
                },
                Some(black),
            )
        }
        _ => (
            ChannelLevels {
                black: static_black,
                white: static_white,
                source: LevelsSource::Static,
            },
            None,
        ),
    }
}

/// Профиль первого кадра, у которого он есть, плюс число различных профилей.
fn first_profile(written: &[WrittenFrame]) -> Option<NoiseProfile> {
    written.iter().find_map(|frame| match frame.capture {
        FrameCaptureMeta::Paired(details) => details.color.noise_profile,
        FrameCaptureMeta::Missing { .. } => None,
    })
}

fn pick_profile(camera: &CameraId, written: &[WrittenFrame]) -> SeriesProfile {
    let profiles: Vec<Option<NoiseProfile>> = written
        .iter()
        .map(|frame| match frame.capture {
            FrameCaptureMeta::Paired(details) => details.color.noise_profile,
            FrameCaptureMeta::Missing { .. } => None,
        })
        .collect();
    let mut distinct: Vec<NoiseProfile> = Vec::new();
    for profile in profiles.iter().flatten() {
        if !distinct.contains(profile) {
            distinct.push(*profile);
        }
    }
    let frames_without_profile = profiles.iter().filter(|profile| profile.is_none()).count();
    // Единый источник модели (профиль телефона): тот же вход и те же исходы, что у любого потребителя.
    // ISO профилю телефона не нужен (он берётся из кадра), поэтому передаётся 0.
    let source = NoiseModelSource::PhoneProfile(ProfilePlausibility::default());
    let status = match source.resolve(&FrameNoiseFacts {
        camera,
        iso: 0,
        phone_profile: distinct.first(),
    }) {
        NoiseModelOutcome::Ready { model, .. } => PhoneProfileStatus::Ready(model),
        NoiseModelOutcome::Unavailable(NoModelReason::ProfileRejected(rejection)) => {
            PhoneProfileStatus::Rejected(rejection)
        }
        // Табличных исходов у источника-профиля не бывает; всё остальное — «профиля нет».
        NoiseModelOutcome::Unavailable(_) => PhoneProfileStatus::Absent,
    };
    SeriesProfile {
        status,
        distinct_profiles: distinct.len(),
        frames_without_profile,
    }
}

/// Профиль в виде для отчёта: коэффициенты по позициям квадрата.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ChannelCoefficients {
    /// Дробовой член `S`.
    pub shot: f64,
    /// Шум чтения `O`.
    pub read: f64,
}
