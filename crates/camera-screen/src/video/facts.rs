//! Снимок фактов видеозаписи, хранилища и задела `VA6`, поступающий экрану от приложения.

use camera_contract::ids::LensFacing;
use settings_contract::VideoSettings;
use video_contract::{
    RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability, StorageDestination, TorchVideoMode,
    VideoAssistantFlags, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode,
};

use super::display::{color_badge_label, format_remaining_time, fps_label, resolution_short_label};

/// Снимок состояния видеоподсистемы и хранилища для экрана.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoFacts {
    /// Текущее состояние видеорекордера (`Idle / Recording / Paused / Stopping / Failed`).
    pub recording_state: RecordingState,
    /// Длительность активной записи без времени паузы, мкс.
    pub recorded_duration_us: u64,
    /// Доступность выбранного носителя (`MediaStore / SAF / USB OTG`).
    pub storage_availability: Option<StorageAvailability>,
    /// Живая оценка оставшегося места и времени записи по текущему битрейту.
    pub space_estimate: Option<RecordingSpaceEstimate>,
    /// Идёт ли фотосъёмка без остановки записи.
    pub video_still_in_flight: bool,
    /// Флаги видео-помощников (`VA6`: MF / зебра / фокус-пикинг).
    pub assistant_overlays: VideoAssistantFlags,
    /// Фактический режим фонарика видео (если сообщён).
    pub active_torch: Option<TorchVideoMode>,
}

/// Визуальный уровень плашки остатка памяти / носителя (`A2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageBadge {
    /// Места достаточно (`42m` или `USB · 1h 20m`).
    Normal(String),
    /// Порог предупреждения (`SpaceStatus::LowWarning` — подсвечивается жёлтым).
    Warning(String),
    /// Носитель недоступен или достигнут порог автостопа (`USB OFF` — красный; старт запрещён).
    Error(String),
}

impl StorageBadge {
    /// Текст плашки.
    pub fn text(&self) -> &str {
        match self {
            Self::Normal(text) | Self::Warning(text) | Self::Error(text) => text,
        }
    }
}

/// Итоговое представление верхней панели видео с учётом честного отката фронтальной камеры и Dual-Cam (`VD3`, `A2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTopSummary {
    /// Эффективное разрешение записи.
    pub effective_resolution: VideoResolution,
    /// Эффективная частота кадров (для фронталки `50/60 → 30`, для Dual-Cam `4K60 → 4K30`).
    pub effective_fps: VideoFps,
    /// Исходно выбранная пользователем частота, если она честно ограничена текущей камерой/режимом.
    pub fps_clamped_from: Option<VideoFps>,
    /// Короткая подпись формата (`"4K · 60"`, `"HD · 30"`).
    pub format_label: String,
    /// Тег цвета (`Some("HDR")`, `Some("LOG")` или `None`).
    pub color_tag: Option<&'static str>,
    /// Включён ли `View Assist` в режиме `LOG`.
    pub view_assist_active: bool,
    /// Плашка остатка времени / статуса USB.
    pub storage_badge: Option<StorageBadge>,
    /// Можно ли стартовать новую запись при текущей доступности хранилища (`VD15`).
    pub can_start_recording: bool,
}

/// Вычисляет эффективные параметры верхней плашки видео (`VD3`, `VD15`, `A1`, `A2`).
pub fn summarize_video_bar(video: &VideoSettings, facing: LensFacing, facts: &VideoFacts) -> VideoTopSummary {
    let (effective_fps, fps_clamped_from) = resolve_effective_fps(video, facing);
    let format_label = format!(
        "{} · {}",
        resolution_short_label(video.resolution),
        fps_label(effective_fps)
    );
    let color_tag = color_badge_label(video.color);
    let view_assist_active =
        video.color == VideoColorProfile::LogAcescct && video.view_assist == ViewAssistMode::Rec709Preview;
    let (storage_badge, can_start_recording) = summarize_storage(video, facts);
    VideoTopSummary {
        effective_resolution: video.resolution,
        effective_fps,
        fps_clamped_from,
        format_label,
        color_tag,
        view_assist_active,
        storage_badge,
        can_start_recording,
    }
}

/// Честный откат FPS на фронтальной камере (`VD3`: потолок 30 fps) и в Dual-Cam (`4K30`, решение 09.12.2026).
pub fn resolve_effective_fps(video: &VideoSettings, facing: LensFacing) -> (VideoFps, Option<VideoFps>) {
    if facing == LensFacing::Front && video.fps.as_u32() > 30 {
        return (VideoFps::Fps30, Some(video.fps));
    }
    if video.dual_cam.enabled.is_enabled() && video.resolution == VideoResolution::Uhd4K && video.fps.as_u32() > 30 {
        return (VideoFps::Fps30, Some(video.fps));
    }
    (video.fps, None)
}

fn summarize_storage(video: &VideoSettings, facts: &VideoFacts) -> (Option<StorageBadge>, bool) {
    let usb_configured = matches!(video.storage, StorageDestination::UsbOtgSaf(_));
    let mut is_usb = usb_configured;
    match &facts.storage_availability {
        Some(StorageAvailability::ExternalStorageUnavailable { .. }) => {
            return (Some(StorageBadge::Error("USB OFF".to_owned())), false);
        }
        Some(StorageAvailability::CustomFolderUnavailable { .. }) => {
            return (Some(StorageBadge::Error("NO DIR".to_owned())), false);
        }
        Some(StorageAvailability::InsufficientSpace { .. }) => {
            return (Some(StorageBadge::Error("FULL".to_owned())), false);
        }
        Some(StorageAvailability::Ready { is_removable_usb, .. }) => {
            is_usb = *is_removable_usb || usb_configured;
        }
        None => {}
    }

    let Some(estimate) = facts.space_estimate else {
        let badge = is_usb.then(|| StorageBadge::Normal("USB".to_owned()));
        return (badge, true);
    };
    let text = format_remaining_time(estimate.remaining_seconds, is_usb);
    match estimate.status {
        SpaceStatus::Ok => (Some(StorageBadge::Normal(text)), true),
        SpaceStatus::LowWarning => (Some(StorageBadge::Warning(text)), true),
        SpaceStatus::BelowHardStop => (Some(StorageBadge::Error(text)), false),
    }
}
