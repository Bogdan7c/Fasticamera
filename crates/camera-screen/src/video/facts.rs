//! Снимок фактов видеозаписи, хранилища и задела `VA6`, поступающий экрану от приложения.

use camera_contract::ids::LensFacing;
use settings_contract::VideoSettings;
use video_contract::{
    RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability, StorageDestination, TorchVideoMode,
    VideoAssistantFlags, VideoCameraRole, VideoCaptureFacing, VideoColorProfile, VideoDeviceLimits, VideoFps,
    VideoResolution, ViewAssistMode, clamp_camera_fps,
};

use super::contract::VideoAlert;
use super::display::{color_badge_label, format_remaining_time, fps_label, resolution_short_label};
use super::raw_scene::{RawSceneFacts, RawSceneReadiness};

/// Снимок состояния видеоподсистемы и хранилища для экрана.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoFacts {
    /// Текущее состояние видеорекордера (`Idle / Recording / Paused / Stopping / Failed`).
    pub recording_state: RecordingState,
    /// Длительность активной записи без времени паузы, мкс.
    pub recorded_duration_us: u64,
    /// Последняя проверка носителя вместе с местом записи, для которого она сделана (`MediaStore / SAF / USB OTG`).
    ///
    /// Читать через [`Self::storage_availability_for`]: проверка другого места (пользователь только что сменил
    /// папку, а служба ещё не догнала) к текущему месту не относится — экран показывает «проверяется».
    pub storage: Option<CheckedStorage>,
    /// Живая оценка оставшегося места и времени записи по текущему битрейту. В покое относится к тому же месту,
    /// что и [`Self::storage`]; читать через [`Self::space_estimate_for`].
    pub space_estimate: Option<RecordingSpaceEstimate>,
    /// Идёт ли фотосъёмка без остановки записи.
    pub video_still_in_flight: bool,
    /// Флаги видео-помощников (`VA6`: MF / зебра / фокус-пикинг).
    pub assistant_overlays: VideoAssistantFlags,
    /// Фактический режим фонарика видео (если сообщён).
    pub active_torch: Option<TorchVideoMode>,
    /// Что снимет кнопка записи, пока запись не идёт: обычное видео или RAW-сцену (`sim-04`). Заполняет драйвер
    /// записи; умолчание — обычное видео, старое поведение экрана не меняется.
    pub raw_scene_readiness: RawSceneReadiness,
    /// Факты идущей RAW-сцены: `Some`, пока сцена идёт (разгон или полезная часть), иначе `None`.
    pub raw_scene: Option<RawSceneFacts>,
}

/// Итог проверки носителя и место записи, для которого он получен.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedStorage {
    /// Место записи, которое проверяли.
    pub destination: StorageDestination,
    /// Что показала проверка.
    pub availability: StorageAvailability,
}

impl VideoFacts {
    /// Доступность носителя для `destination`; `None` — проверки этого места ещё нет (показывать «проверяется»).
    pub fn storage_availability_for(&self, destination: &StorageDestination) -> Option<&StorageAvailability> {
        self.storage
            .as_ref()
            .filter(|checked| checked.destination == *destination)
            .map(|checked| &checked.availability)
    }

    /// Оценка места для `destination`. Во время записи оценку даёт сам рекордер — она про носитель записи и верна
    /// всегда; в покое оценка — часть проверки носителя и годится только для того же места записи.
    pub fn space_estimate_for(&self, destination: &StorageDestination) -> Option<RecordingSpaceEstimate> {
        let recording_active = matches!(
            self.recording_state,
            RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
        );
        let checked_here = self
            .storage
            .as_ref()
            .is_some_and(|checked| checked.destination == *destination);
        if recording_active || checked_here {
            self.space_estimate
        } else {
            None
        }
    }

    /// Носитель текущего места записи недоступен (USB отключён / папка потеряна).
    pub fn is_storage_unavailable_for(&self, destination: &StorageDestination) -> bool {
        matches!(
            self.storage_availability_for(destination),
            Some(
                StorageAvailability::ExternalStorageUnavailable { .. }
                    | StorageAvailability::CustomFolderUnavailable { .. }
            )
        )
    }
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
    /// Эффективная частота кадров (для фронталки `50/60 → 30`, для Dual-Cam `50/60/120 → 30` при любом разрешении).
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
    /// Можно ли стартовать новую запись при текущей доступности хранилища (`VD15`), а если нельзя — почему.
    pub start_readiness: VideoStartReadiness,
}

/// Готовность носителя к старту записи по последней проверке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoStartReadiness {
    /// Носитель готов (или это штатный `DCIM`, где окончательно решает проверка при старте).
    Ready,
    /// Старт запрещён; причина — тема баннера.
    Blocked(VideoAlert),
}

impl VideoTopSummary {
    /// Можно ли стартовать запись прямо сейчас.
    pub const fn can_start_recording(&self) -> bool {
        matches!(self.start_readiness, VideoStartReadiness::Ready)
    }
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
    let (storage_badge, start_readiness) = summarize_storage(video, facts);
    VideoTopSummary {
        effective_resolution: video.resolution,
        effective_fps,
        fps_clamped_from,
        format_label,
        color_tag,
        view_assist_active,
        storage_badge,
        start_readiness,
    }
}

/// Пределы устройства, по которым экран считает честный откат FPS.
///
/// Это тот же профиль, что использует драйвер видео в приложении (`camera_screen_service_video.rs` передаёт
/// `VideoDeviceLimits::oneplus_cph2447()`), поэтому подпись на плашке совпадает с реальной частотой файла.
/// Следующим шагом пределы можно передавать экрану в [`VideoFacts`] вместо этой константы.
const SCREEN_VIDEO_DEVICE_LIMITS: VideoDeviceLimits = VideoDeviceLimits::oneplus_cph2447();

/// Честный откат FPS для текущей камеры: фронталка (`VD3`, потолок 30 fps) и Dual-Cam (только `24/30 fps`
/// при любом разрешении, решение 09.12.2026).
///
/// Возвращает эффективную частоту и исходный выбор пользователя, если он был снижен. Само правило живёт в
/// `video_contract::clamp_camera_fps` — экран лишь сопоставляет настройки с ролью камеры.
pub fn resolve_effective_fps(video: &VideoSettings, facing: LensFacing) -> (VideoFps, Option<VideoFps>) {
    let camera = VideoCameraRole::for_video_capture(video.dual_cam.enabled, video_capture_facing(facing));
    let clamp = clamp_camera_fps(camera, video.fps, &SCREEN_VIDEO_DEVICE_LIMITS);
    (clamp.effective(), clamp.limited_from())
}

/// Сторона камеры для видеоконтракта: внешняя камера пишет как задняя.
const fn video_capture_facing(facing: LensFacing) -> VideoCaptureFacing {
    match facing {
        LensFacing::Front => VideoCaptureFacing::Front,
        LensFacing::Back | LensFacing::External => VideoCaptureFacing::Rear,
    }
}

/// Бейдж носителя и готовность к старту.
///
/// Готовность вычисляется ТОЛЬКО из текущей доступности носителя (никакого «залипшего» сбоя прошлого старта).
/// Неизвестная доступность USB OTG — «проверяется»: стартовать вслепую на USB нельзя; штатный `DCIM` при
/// неизвестной доступности разрешён — окончательно решит проверка при старте.
fn summarize_storage(video: &VideoSettings, facts: &VideoFacts) -> (Option<StorageBadge>, VideoStartReadiness) {
    let usb_configured = matches!(video.storage, StorageDestination::UsbOtgSaf(_));
    let mut is_usb = usb_configured;
    let blocked = |text: &str, alert: VideoAlert| {
        (
            Some(StorageBadge::Error(text.to_owned())),
            VideoStartReadiness::Blocked(alert),
        )
    };
    match facts.storage_availability_for(&video.storage) {
        Some(StorageAvailability::ExternalStorageUnavailable { .. }) => {
            return blocked("USB OFF", VideoAlert::UsbStorageMissing);
        }
        Some(StorageAvailability::CustomFolderUnavailable { .. }) => {
            return blocked("NO DIR", VideoAlert::FolderUnavailable);
        }
        Some(StorageAvailability::InsufficientSpace { .. }) => {
            return blocked("FULL", VideoAlert::StorageFull);
        }
        Some(StorageAvailability::Ready { is_removable_usb, .. }) => {
            is_usb = *is_removable_usb || usb_configured;
        }
        None if usb_configured => {
            return (
                Some(StorageBadge::Normal("USB …".to_owned())),
                VideoStartReadiness::Blocked(VideoAlert::StorageChecking),
            );
        }
        None => {}
    }

    let Some(estimate) = facts.space_estimate_for(&video.storage) else {
        let badge = is_usb.then(|| StorageBadge::Normal("USB".to_owned()));
        return (badge, VideoStartReadiness::Ready);
    };
    let text = format_remaining_time(estimate.remaining_seconds, is_usb);
    match estimate.status {
        SpaceStatus::Ok => (Some(StorageBadge::Normal(text)), VideoStartReadiness::Ready),
        SpaceStatus::LowWarning => (Some(StorageBadge::Warning(text)), VideoStartReadiness::Ready),
        SpaceStatus::BelowHardStop => (
            Some(StorageBadge::Error(text)),
            VideoStartReadiness::Blocked(VideoAlert::StorageFull),
        ),
    }
}

#[cfg(test)]
mod tests {
    use video_contract::DualCamToggle;

    use super::*;

    /// Настройки видео с заданным разрешением, частотой и состоянием Dual-Cam.
    fn video_settings(resolution: VideoResolution, fps: VideoFps, dual_cam: DualCamToggle) -> VideoSettings {
        let mut video = VideoSettings {
            resolution,
            fps,
            ..VideoSettings::default()
        };
        video.dual_cam.enabled = dual_cam;
        video
    }

    #[test]
    fn dual_cam_clamps_1080p60_and_720p60_to_30_with_pill_indication() {
        for (resolution, short_label) in [(VideoResolution::P1080, "HD"), (VideoResolution::P720, "720p")] {
            let video = video_settings(resolution, VideoFps::Fps60, DualCamToggle::On);
            let summary = summarize_video_bar(&video, LensFacing::Back, &VideoFacts::default());
            assert_eq!(summary.effective_fps, VideoFps::Fps30, "{resolution:?}");
            assert_eq!(summary.fps_clamped_from, Some(VideoFps::Fps60), "{resolution:?}");
            assert_eq!(summary.format_label, format!("{short_label} · 30"));
        }
    }

    #[test]
    fn dual_cam_keeps_4k24_and_4k30_unchanged() {
        for fps in [VideoFps::Fps24, VideoFps::Fps30] {
            let video = video_settings(VideoResolution::Uhd4K, fps, DualCamToggle::On);
            let summary = summarize_video_bar(&video, LensFacing::Back, &VideoFacts::default());
            assert_eq!(summary.effective_fps, fps);
            assert_eq!(summary.fps_clamped_from, None);
            assert_eq!(summary.format_label, format!("4K · {}", fps_label(fps)));
        }
    }

    #[test]
    fn front_camera_still_clamps_60_to_30_and_rear_keeps_60() {
        let video = video_settings(VideoResolution::Uhd4K, VideoFps::Fps60, DualCamToggle::Off);

        let front = summarize_video_bar(&video, LensFacing::Front, &VideoFacts::default());
        assert_eq!(front.effective_fps, VideoFps::Fps30);
        assert_eq!(front.fps_clamped_from, Some(VideoFps::Fps60));
        assert_eq!(front.format_label, "4K · 30");

        let rear = summarize_video_bar(&video, LensFacing::Back, &VideoFacts::default());
        assert_eq!(rear.effective_fps, VideoFps::Fps60);
        assert_eq!(rear.fps_clamped_from, None);
        assert_eq!(rear.format_label, "4K · 60");
    }

    #[test]
    fn dual_cam_wins_over_front_facing_and_keeps_24() {
        let video = video_settings(VideoResolution::P1080, VideoFps::Fps24, DualCamToggle::On);
        assert_eq!(
            resolve_effective_fps(&video, LensFacing::Front),
            (VideoFps::Fps24, None)
        );
        let video_50 = video_settings(VideoResolution::P1080, VideoFps::Fps50, DualCamToggle::On);
        assert_eq!(
            resolve_effective_fps(&video_50, LensFacing::Front),
            (VideoFps::Fps30, Some(VideoFps::Fps50))
        );
    }
}
