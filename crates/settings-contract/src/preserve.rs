//! «Сохранять настройки» как в iOS (решение 348 + план `video` `VD19`, `A2`):
//! что камера помнит между запусками.
//!
//! Обычные настройки из `Settings` сохраняются всегда. `PreserveSettings` управляет только
//! быстрыми переключателями на экране съёмки: помнить их между запусками или сбрасывать
//! на умолчание из `Settings`. Для фото: `aspect`, `raw`, `exposure` по умолчанию `Reset`.
//! Для видео (`A2`): `video_format` по умолчанию **`Keep`**, остальные видео-переключатели
//! (`video_color`, `video_stabilization`, `video_audio`) — `Reset`.

use serde::{Deserialize, Serialize};
use video_contract::{
    AudioPipelineMode, StabilizationMode, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode,
};

use crate::quality::ExposureBiasEv;

/// Помнить ли значение между запусками.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preserve {
    /// Сбрасывать на умолчание при запуске.
    #[default]
    Reset,
    /// Помнить последнее выбранное значение между запусками.
    Keep,
}

/// Группа тумблеров «Сохранять …» для быстрых переключателей фото и видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PreserveSettings {
    /// Сохранять соотношение сторон в фото.
    pub aspect: Preserve,
    /// Сохранять режим RAW в фото.
    pub raw: Preserve,
    /// Сохранять поправку экспозиции.
    pub exposure: Preserve,
    /// Сохранять разрешение и FPS видео (`Keep` по умолчанию, решение `A2`).
    pub video_format: Preserve,
    /// Сохранять цветовой профиль и View Assist видео (`Reset` по умолчанию).
    pub video_color: Preserve,
    /// Сохранять режим стабилизации видео (`Reset` по умолчанию).
    pub video_stabilization: Preserve,
    /// Сохранять профиль аудиосистемы видео (`Reset` по умолчанию).
    pub video_audio: Preserve,
}

impl Default for PreserveSettings {
    fn default() -> Self {
        Self {
            aspect: Preserve::Reset,
            raw: Preserve::Reset,
            exposure: Preserve::Reset,
            video_format: Preserve::Keep,
            video_color: Preserve::Reset,
            video_stabilization: Preserve::Reset,
            video_audio: Preserve::Reset,
        }
    }
}

/// Соотношение сторон кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedAspect {
    /// 4:3 — умолчание.
    #[default]
    FourByThree,
    /// 16:9.
    SixteenByNine,
    /// 1:1.
    Square,
}

/// Режим RAW.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedRaw {
    /// Выкл — умолчание.
    #[default]
    Off,
    /// Вкл.
    On,
}

/// Текущее состояние фотосъёмки, которое МОЖЕТ запомниться (какие поля реально запомнятся —
/// решают фото-тумблеры [`PreserveSettings`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShootingMemory {
    /// Соотношение сторон.
    pub aspect: RememberedAspect,
    /// Режим RAW.
    pub raw: RememberedRaw,
    /// Поправка экспозиции.
    pub exposure_bias: ExposureBiasEv,
}

/// Что вернуть в фотокамеру при запуске: `None` — поле не сохранялось, берётся умолчание.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RestoredShooting {
    /// Соотношение сторон.
    pub aspect: Option<RememberedAspect>,
    /// Режим RAW.
    pub raw: Option<RememberedRaw>,
    /// Поправка экспозиции.
    pub exposure_bias: Option<ExposureBiasEv>,
}

/// Запомненный быстрый формат видео (`разрешение × FPS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RememberedVideoFormat {
    /// Разрешение.
    pub resolution: VideoResolution,
    /// Частота кадров.
    pub fps: VideoFps,
}

/// Запомненный быстрый цвет видео (`профиль × View Assist`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RememberedVideoColor {
    /// Цветовой профиль.
    pub color: VideoColorProfile,
    /// Режим предпросмотра для LOG.
    pub view_assist: ViewAssistMode,
}

/// Текущее состояние видеоэкрана, которое МОЖЕТ запомниться по видео-тумблерам [`PreserveSettings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoShootingMemory {
    /// Выбранный на верхней плашке формат.
    pub format: RememberedVideoFormat,
    /// Выбранный на плашке цвет / LOG View Assist.
    pub color: RememberedVideoColor,
    /// Режим стабилизации.
    pub stabilization: StabilizationMode,
    /// Профиль аудиосистемы.
    pub audio_pipeline: AudioPipelineMode,
}

/// Что вернуть в видеоэкран при запуске: `None` — поле не сохранялось, берётся значение из `VideoSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RestoredVideoShooting {
    /// Формат видео.
    pub format: Option<RememberedVideoFormat>,
    /// Цвет видео.
    pub color: Option<RememberedVideoColor>,
    /// Режим стабилизации.
    pub stabilization: Option<StabilizationMode>,
    /// Профиль аудиосистемы.
    pub audio_pipeline: Option<AudioPipelineMode>,
}
