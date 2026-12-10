//! Совместимость стабилизации с форматом записи на стороне владельца настроек (решение владельца 10.12.2026).
//!
//! Само правило («`Horizon` в `4K` — только до `30 к/с`») живёт в `video_contract::stabilization_rules`. Здесь
//! владелец значений применяет его к двум наборам, у каждого из которых есть собственный формат:
//! * живые значения ([`VideoSettings`]) — то, что записывает камера;
//! * умолчания `Settings → Video` ([`VideoQuickDefaults`]) — то, к чему вернётся запуск с `Preserve = Reset`.
//!
//! # Инвариант
//! В каждом из двух наборов `режим стабилизации` совместим с `разрешением × частотой` ЭТОГО ЖЕ набора. Его
//! держат все пути записи значений (`choose_video_live`, `choose_video_default`, `prepare_video_for_launch`), а
//! значит и чтение файла: старый файл с `4K60 + Horizon` при загрузке получает `Standard`.
//!
//! # Отказ и перевод
//! * Прямой выбор недоступного режима — отказ владельца ([`AppSettings::video_choice_unavailability`]): значение
//!   не меняется, экран говорит «недоступно» причиной-типом.
//! * Смена ФОРМАТА, после которой выбранный режим недоступен, — перевод на ближайший доступный (`Horizon →
//!   Standard`). Возврата нет: при возвращении на допустимый формат `Horizon` сам не включается (без скрытой
//!   памяти). О переводе экран узнаёт сравнением снимков ([`VideoSettings::stabilization_fallback_since`]).

use video_contract::{
    StabilizationAvailability, StabilizationMode, StabilizationUnavailable, nearest_available_stabilization,
    stabilization_availability,
};

use crate::settings::AppSettings;
use crate::video::VideoSettings;
use crate::video_quick::{VideoQuickChoice, VideoQuickDefaults};

/// Режим стабилизации заменён на ближайший доступный из-за смены формата.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StabilizationFallback {
    /// Режим, который был выбран до смены формата.
    pub from: StabilizationMode,
    /// Режим, на который перевели.
    pub to: StabilizationMode,
    /// Почему прежний режим стал недоступным.
    pub reason: StabilizationUnavailable,
}

impl VideoSettings {
    /// Доступность режима `mode` на ТЕКУЩЕМ живом формате (разрешение × частота).
    pub fn stabilization_availability(&self, mode: StabilizationMode) -> StabilizationAvailability {
        stabilization_availability(mode, self.resolution, self.fps)
    }

    /// Приводит режим стабилизации к доступному на текущем формате; без изменений, если он и так доступен.
    pub(crate) fn settle_stabilization(&mut self) {
        self.stabilization.mode = nearest_available_stabilization(self.stabilization.mode, self.resolution, self.fps);
    }

    /// Перевод режима, случившийся между снимком `previous` и этим значением: прежний режим стал недоступен на
    /// новом формате, а текущий — его замена. `None` — режим не менялся, или менялся не из-за формата (человек сам
    /// выбрал другой режим, формат не менялся).
    pub fn stabilization_fallback_since(&self, previous: &VideoSettings) -> Option<StabilizationFallback> {
        if self.stabilization.mode == previous.stabilization.mode {
            return None;
        }
        let reason = self
            .stabilization_availability(previous.stabilization.mode)
            .unavailable_reason()?;
        (self.stabilization.mode == reason.fallback_mode()).then_some(StabilizationFallback {
            from: previous.stabilization.mode,
            to: self.stabilization.mode,
            reason,
        })
    }
}

impl VideoQuickDefaults {
    /// Доступность режима `mode` на формате ЭТИХ умолчаний.
    pub fn stabilization_availability(&self, mode: StabilizationMode) -> StabilizationAvailability {
        stabilization_availability(mode, self.resolution, self.fps)
    }

    /// Приводит умолчание стабилизации к доступному на формате умолчаний.
    pub(crate) fn settle_stabilization(&mut self) {
        self.stabilization = nearest_available_stabilization(self.stabilization, self.resolution, self.fps);
    }
}

impl AppSettings {
    /// Приводит стабилизацию обоих наборов (живого и умолчаний) к их форматам. Идемпотентно.
    pub(crate) fn settle_video_stabilization(&mut self) {
        self.video.settle_stabilization();
        self.video_defaults.settle_stabilization();
    }

    /// Почему живой выбор `choice` недопустим на живом формате; `None` — допустим. Недоступен может быть только
    /// выбор режима стабилизации; остальные быстрые выборы формат не ограничивает (они сами его меняют).
    pub fn video_live_choice_unavailability(&self, choice: VideoQuickChoice) -> Option<StabilizationUnavailable> {
        match choice {
            VideoQuickChoice::Stabilization(mode) => self.video.stabilization_availability(mode).unavailable_reason(),
            VideoQuickChoice::Resolution(_)
            | VideoQuickChoice::Fps(_)
            | VideoQuickChoice::ColorMode(_)
            | VideoQuickChoice::ViewAssist(_) => None,
        }
    }

    /// То же для выбора умолчания из `Settings → Video`: сверяется с форматом умолчаний, а не живым.
    pub fn video_default_choice_unavailability(&self, choice: VideoQuickChoice) -> Option<StabilizationUnavailable> {
        match choice {
            VideoQuickChoice::Stabilization(mode) => self
                .video_defaults
                .stabilization_availability(mode)
                .unavailable_reason(),
            VideoQuickChoice::Resolution(_)
            | VideoQuickChoice::Fps(_)
            | VideoQuickChoice::ColorMode(_)
            | VideoQuickChoice::ViewAssist(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use video_contract::{VideoFps, VideoResolution};

    use super::*;

    fn video_at(resolution: VideoResolution, fps: VideoFps, mode: StabilizationMode) -> VideoSettings {
        let mut video = VideoSettings {
            resolution,
            fps,
            ..VideoSettings::default()
        };
        video.stabilization.mode = mode;
        video
    }

    #[test]
    fn fallback_is_reported_only_when_the_format_took_the_mode_away() {
        let before = video_at(VideoResolution::Uhd4K, VideoFps::Fps30, StabilizationMode::Horizon);
        let after_format_change = video_at(VideoResolution::Uhd4K, VideoFps::Fps60, StabilizationMode::Standard);
        assert_eq!(
            after_format_change.stabilization_fallback_since(&before),
            Some(StabilizationFallback {
                from: StabilizationMode::Horizon,
                to: StabilizationMode::Standard,
                reason: StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K,
            })
        );
    }

    #[test]
    fn a_manual_mode_change_on_a_blocked_format_is_not_a_fallback() {
        // Формат 4K60 и до, и после: Horizon на нём недоступен, человек выбрал Action — это не перевод.
        let before = video_at(VideoResolution::Uhd4K, VideoFps::Fps60, StabilizationMode::Standard);
        let after = video_at(VideoResolution::Uhd4K, VideoFps::Fps60, StabilizationMode::Action);
        assert_eq!(after.stabilization_fallback_since(&before), None);
    }

    #[test]
    fn unchanged_mode_is_not_a_fallback() {
        let video = video_at(VideoResolution::Uhd4K, VideoFps::Fps60, StabilizationMode::Standard);
        assert_eq!(video.stabilization_fallback_since(&video.clone()), None);
    }
}
