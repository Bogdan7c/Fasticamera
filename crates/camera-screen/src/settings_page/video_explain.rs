//! «Что реально получит запись» для подписей страницы `Settings → Video ›`.
//!
//! # Какие значения описывает страница
//! Страница показывает **умолчания** быстрых видео-переключателей (решение владельца 09.12.2026, пункт A):
//! разрешение, FPS, цвет, View Assist и режим стабилизации берутся из `AppSettings::video_defaults`, а не из живого
//! выбора экрана VIDEO. Всё, что от них зависит (видимость строк HDR/View Assist/Sensitivity, замок кодека, срез
//! битрейта, откат «Соцсетей», поведение `Horizon`), тоже считается от умолчаний — одна страница, один источник.
//! Не-быстрые настройки (кодек, битрейт, звук, стабилизация кроме режима) у умолчаний и живого значения общие.
//!
//! Правила не повторяются здесь: объяснение строит `video_contract::explain_video_profile` — тот же расчёт,
//! что у записи, поэтому подпись не может разойтись с кодером.

use settings_contract::{AppSettings, VideoSettings};
use video_contract::{
    VideoCameraRole, VideoCaptureKind, VideoProfileExplanation, VideoProfileRequest, explain_video_profile,
};

use super::pages::PageInputs;

/// Видео-настройки, какими их видит страница: общие поля из живого снимка, быстрые — из умолчаний `Settings`.
pub(super) fn video_as_defaults(settings: &AppSettings) -> VideoSettings {
    let defaults = &settings.video_defaults;
    let mut video = settings.video.clone();
    video.resolution = defaults.resolution;
    video.fps = defaults.fps;
    video.color = defaults.color;
    video.view_assist = defaults.view_assist;
    video.stabilization.mode = defaults.stabilization;
    video
}

/// Запрос профиля обычной записи основной задней камерой с этими настройками.
///
/// Страница описывает умолчания режима, а не текущую камеру: фронталка и `Dual-Cam` честно откатывают FPS сами
/// (это видно на экране VIDEO), здесь — то, что получит основная камера.
fn main_camera_request(video: &VideoSettings) -> VideoProfileRequest {
    VideoProfileRequest {
        camera: VideoCameraRole::MainRear,
        capture_kind: VideoCaptureKind::Standard,
        resolution: video.resolution,
        fps: video.fps,
        codec: video.codec,
        color: video.color,
        view_assist: video.view_assist,
        bitrate_preset: video.bitrate_preset,
        stabilization: video.stabilization.mode,
        audio_format: video.audio.format,
        audio_pipeline: video.audio.pipeline,
    }
}

/// Объяснение профиля для показанных на странице видео-настроек (см. [`video_as_defaults`]).
pub(super) fn explain_page_video(inputs: &PageInputs<'_>, video: &VideoSettings) -> VideoProfileExplanation {
    explain_video_profile(&main_camera_request(video), &inputs.config.video_device_limits)
}
