//! Совместимость режима стабилизации с форматом записи (решение владельца 10.12.2026, меняет `VD10`).
//!
//! # Правило
//! `Horizon` в `4K` держит горизонт на полном поле сенсора (`HorizonBehavior::Leveling`): обработка такого поля
//! стоит 17+ мс при бюджете кадра `16,7 мс` (`60 к/с`). Поэтому:
//! * `4K` на `50/60/120 к/с` — `Horizon` недоступен;
//! * `4K` на `24/30 к/с` — доступен;
//! * `1080p` и `720p` — доступен на любых частотах (там 360° Lock считается на малом квадрате поля).
//!
//! Остальные режимы (`Off`, `Standard`, `Action`) доступны всегда.
//!
//! # Кто чем владеет
//! Этот модуль — единственное место, где записано само правило и причина недоступности. Применяют его:
//! владелец настроек (`settings-contract`: отказ прямого выбора, переход на ближайший режим при смене формата),
//! экран (неактивный пункт с подписью) и взвод видеопути (защита на границе). Строк и `bool` в контракте нет:
//! причина — вариант перечисления.

use crate::{StabilizationMode, VideoFps, VideoResolution};

/// Почему режим стабилизации недоступен на выбранном формате.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StabilizationUnavailable {
    /// `Horizon` в `4K` на высокой частоте (`50/60/120 к/с`): полное поле сенсора не укладывается в кадр.
    HorizonNeeds30FpsOrLessIn4K,
}

impl StabilizationUnavailable {
    /// Ближайший доступный режим, на который переходит запрос с недоступного (решение владельца 10.12.2026:
    /// `Horizon → Standard`).
    pub const fn fallback_mode(self) -> StabilizationMode {
        match self {
            Self::HorizonNeeds30FpsOrLessIn4K => StabilizationMode::Standard,
        }
    }
}

/// Доступность режима стабилизации на формате записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StabilizationAvailability {
    /// Режим можно выбрать и записывать.
    Available,
    /// Режим недоступен по этой причине: пункт неактивен, прямой выбор отвергается.
    Unavailable(StabilizationUnavailable),
}

impl StabilizationAvailability {
    /// Режим доступен.
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }

    /// Причина недоступности; `None` — режим доступен.
    pub const fn unavailable_reason(self) -> Option<StabilizationUnavailable> {
        match self {
            Self::Available => None,
            Self::Unavailable(reason) => Some(reason),
        }
    }
}

/// Доступен ли режим `mode` при разрешении `resolution` и частоте `fps` (частота выбранного формата).
pub const fn stabilization_availability(
    mode: StabilizationMode,
    resolution: VideoResolution,
    fps: VideoFps,
) -> StabilizationAvailability {
    match (mode, resolution) {
        (StabilizationMode::Horizon, VideoResolution::Uhd4K) if fps.is_high_frame_rate() => {
            StabilizationAvailability::Unavailable(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K)
        }
        _ => StabilizationAvailability::Available,
    }
}

/// Ближайший доступный режим: сам `requested`, если он доступен, иначе замена по причине недоступности.
pub const fn nearest_available_stabilization(
    requested: StabilizationMode,
    resolution: VideoResolution,
    fps: VideoFps,
) -> StabilizationMode {
    match stabilization_availability(requested, resolution, fps) {
        StabilizationAvailability::Available => requested,
        StabilizationAvailability::Unavailable(reason) => reason.fallback_mode(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_RESOLUTIONS: [VideoResolution; 3] =
        [VideoResolution::Uhd4K, VideoResolution::P1080, VideoResolution::P720];
    const ALL_FPS: [VideoFps; 5] = [
        VideoFps::Fps24,
        VideoFps::Fps30,
        VideoFps::Fps50,
        VideoFps::Fps60,
        VideoFps::Fps120,
    ];

    /// Таблица «разрешение × частота → доступность Horizon»: недоступен только в `4K` выше `30 к/с`.
    #[test]
    fn horizon_is_unavailable_only_in_4k_above_30_fps() {
        let blocked = StabilizationAvailability::Unavailable(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K);
        for resolution in ALL_RESOLUTIONS {
            for fps in ALL_FPS {
                let expected = if resolution == VideoResolution::Uhd4K && fps.as_u32() > 30 {
                    blocked
                } else {
                    StabilizationAvailability::Available
                };
                assert_eq!(
                    stabilization_availability(StabilizationMode::Horizon, resolution, fps),
                    expected,
                    "Horizon: {resolution:?} {fps:?}"
                );
            }
        }
    }

    /// Границы правила зафиксированы явными значениями (а не выведены тем же условием, что в коде).
    #[test]
    fn horizon_boundaries_match_the_owner_decision() {
        let horizon = StabilizationMode::Horizon;
        assert!(stabilization_availability(horizon, VideoResolution::Uhd4K, VideoFps::Fps24).is_available());
        assert!(stabilization_availability(horizon, VideoResolution::Uhd4K, VideoFps::Fps30).is_available());
        assert!(!stabilization_availability(horizon, VideoResolution::Uhd4K, VideoFps::Fps50).is_available());
        assert!(!stabilization_availability(horizon, VideoResolution::Uhd4K, VideoFps::Fps60).is_available());
        assert!(stabilization_availability(horizon, VideoResolution::P1080, VideoFps::Fps60).is_available());
        assert!(stabilization_availability(horizon, VideoResolution::P720, VideoFps::Fps120).is_available());
    }

    /// Остальные режимы доступны на любом формате: правило не должно задеть `Off`, `Standard`, `Action`.
    #[test]
    fn other_modes_are_available_everywhere() {
        for mode in [
            StabilizationMode::Off,
            StabilizationMode::Standard,
            StabilizationMode::Action,
        ] {
            for resolution in ALL_RESOLUTIONS {
                for fps in ALL_FPS {
                    assert!(
                        stabilization_availability(mode, resolution, fps).is_available(),
                        "{mode:?} {resolution:?} {fps:?}"
                    );
                }
            }
        }
    }

    /// Недоступный `Horizon` заменяется на `Standard`; доступные режимы остаются как были.
    #[test]
    fn nearest_available_replaces_horizon_with_standard_and_keeps_the_rest() {
        assert_eq!(
            nearest_available_stabilization(StabilizationMode::Horizon, VideoResolution::Uhd4K, VideoFps::Fps60),
            StabilizationMode::Standard
        );
        assert_eq!(
            nearest_available_stabilization(StabilizationMode::Horizon, VideoResolution::Uhd4K, VideoFps::Fps30),
            StabilizationMode::Horizon
        );
        assert_eq!(
            nearest_available_stabilization(StabilizationMode::Action, VideoResolution::Uhd4K, VideoFps::Fps60),
            StabilizationMode::Action
        );
    }

    /// Причина доступна наружу как тип: `unavailable_reason` отличает «доступно» от «недоступно, потому что …».
    #[test]
    fn reason_is_exposed_as_a_type() {
        let blocked = stabilization_availability(StabilizationMode::Horizon, VideoResolution::Uhd4K, VideoFps::Fps50);
        assert_eq!(
            blocked.unavailable_reason(),
            Some(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K)
        );
        assert_eq!(StabilizationAvailability::Available.unavailable_reason(), None);
    }
}
