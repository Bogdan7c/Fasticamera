//! «Что выбрано и что реально применится» — объяснение видеопрофиля для экрана.
//!
//! Подписи в интерфейсе не должны врать: ручной битрейт `220` на `1080p24` упирается в потолок
//! устройства, пресет «Соцсети» на `4K/HDR/LOG` превращается в `Standard`, «Горизонт» на `4K`
//! работает как выравнивание, а не полный `360°`. Экран спрашивает это здесь, а не повторяет
//! правила у себя: объяснение строится из того же [`resolve_video_profile`] и того же расчёта
//! битрейта, что и запись, поэтому разойтись с кодером не может.

use crate::bitrate::{
    BitrateLimitOutcome, BitratePreset, BitratePresetOutcome, VideoBitrateKbps, VideoDeviceLimits, plan_bitrate,
};
use crate::resolve::{VideoProfileRequest, resolve_video_profile};
use crate::stabilization::{HorizonBehavior, StabilizationMode};

/// Битрейт: выбранный пресет, действующий пресет, желаемое и применённое значение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BitrateExplanation {
    /// Пресет, который выбрал пользователь.
    pub selected_preset: BitratePreset,
    /// Работает ли выбранный пресет на этом режиме или его заменил другой (и почему).
    pub preset: BitratePresetOutcome,
    /// Битрейт, который просит действующий пресет (для ручного — введённое число).
    pub requested_kbps: VideoBitrateKbps,
    /// Битрейт, который реально получит кодер.
    pub applied_kbps: VideoBitrateKbps,
    /// Безопасный потолок устройства на этом режиме.
    pub device_cap_kbps: VideoBitrateKbps,
    /// Срезал ли потолок устройства желаемый битрейт.
    pub limit: BitrateLimitOutcome,
}

/// Стабилизация горизонта: выбранный режим и то, как он реально работает на этом разрешении.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HorizonExplanation {
    /// Режим стабилизации, который выбрал пользователь.
    pub selected: StabilizationMode,
    /// Как реально удерживается горизонт (`Horizon` на `4K` — [`HorizonBehavior::Leveling`]).
    pub effective: HorizonBehavior,
}

/// Объяснение видеопрофиля для подписей экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VideoProfileExplanation {
    /// Битрейт.
    pub bitrate: BitrateExplanation,
    /// Горизонт.
    pub horizon: HorizonExplanation,
}

/// Объясняет, что из выбранного реально применится к записи с этим запросом.
pub fn explain_video_profile(request: &VideoProfileRequest, limits: &VideoDeviceLimits) -> VideoProfileExplanation {
    // Частоту, кодек и цвет берём из настоящего резолвера: битрейт зависит от уже скорректированных значений.
    let resolved = resolve_video_profile(request, limits);
    let plan = plan_bitrate(
        request.bitrate_preset,
        resolved.resolution,
        resolved.output_fps,
        resolved.codec,
        resolved.color,
        limits,
    );
    VideoProfileExplanation {
        bitrate: BitrateExplanation {
            selected_preset: request.bitrate_preset,
            preset: plan.preset_outcome,
            requested_kbps: plan.desired_kbps,
            applied_kbps: plan.applied_kbps(),
            device_cap_kbps: plan.device_cap_kbps,
            limit: plan.limit_outcome(),
        },
        horizon: HorizonExplanation {
            selected: request.stabilization,
            effective: resolved.horizon_behavior,
        },
    }
}
