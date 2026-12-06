//! Настройки, которые каждый снимок берёт в план НА МОМЕНТ НАЖАТИЯ (сессия 16): качество кодеров, каталог в
//! галерее, зеркало фронтальной камеры, коррекция виньетирования снимка.
//!
//! # Владелец и шов
//! Владелец значений — настройки пользователя (сессия 16, `app-config`); этот модуль только ПЕРЕНОСИТ их к
//! сервису снимка. [`StillPlanSettingsSource`] — общая ячейка: настройки пишут в неё новое значение
//! ([`StillPlanSettingsSource::replace`]), сервис снимка читает его при каждом нажатии
//! ([`StillPlanSettingsSource::current`]) и кладёт в план. Значение, прочитанное при нажатии, живёт в плане до
//! конца снимка: смена настроек после нажатия уже снятый кадр не меняет.
//!
//! Значения по умолчанию равны прежнему поведению: качество 95/95, `DCIM/Camera`, без зеркала, коррекция из
//! секции рендера `viewfinder.lens_shading`.

use std::sync::{Arc, Mutex, PoisonError};

use still_contract::denoise::{DngOutputMode, StillDenoiseAlignment, StillDenoiseMode, StillDenoisePlan};
use still_contract::lens_shading::PlannedLensShading;
use still_contract::media_path::MediaRelativePath;
use still_contract::mirror::StillMirror;
use still_contract::quality::StillQuality;

/// Что снимок берёт из настроек в момент нажатия.
#[derive(Debug, Clone, PartialEq)]
pub struct StillPlanSettings {
    /// Качество кодеров HEIF и JPEG.
    pub quality: StillQuality,
    /// Каталог снимка в хранилище медиа (проверен типом).
    pub media_folder: MediaRelativePath,
    /// Зеркало снимка фронтальной камеры.
    pub mirror: StillMirror,
    /// Коррекция виньетирования снимка.
    pub lens_shading: PlannedLensShading,
    /// Режим DNG (`Untouched` по умолчанию / `Cleaned`).
    pub dng_mode: DngOutputMode,
    /// Настройки шумодава снимка (живой выбор видоискателя).
    pub denoise: StillDenoisePlan,
}

impl Default for StillPlanSettings {
    /// По умолчанию снимок использует `Bilateral3x3 + GyroAndImage` (`DN114`).
    fn default() -> Self {
        Self {
            quality: StillQuality::default(),
            media_folder: MediaRelativePath::default(),
            mirror: StillMirror::default(),
            lens_shading: PlannedLensShading::default(),
            dng_mode: DngOutputMode::Untouched,
            denoise: StillDenoisePlan {
                mode: StillDenoiseMode::Bilateral3x3,
                alignment: StillDenoiseAlignment::GyroAndImage,
                runup_frames: None,
                ..StillDenoisePlan::default()
            },
        }
    }
}

impl StillPlanSettings {
    /// Умолчания приложения с коррекцией виньетирования из секции рендера (`viewfinder.lens_shading`): пока
    /// пользователь не выбрал своё, снимок проявляется с той же коррекцией, что видоискатель.
    pub fn with_lens_shading_of(render: &render_loop::config::RenderLoopConfig) -> Self {
        Self {
            lens_shading: render.viewfinder.lens_shading.planned(),
            ..Self::default()
        }
    }
}

/// Общая ячейка настроек плана: пишет владелец настроек, читает сервис снимка. Клонирование даёт ещё одну ссылку
/// на ТУ ЖЕ ячейку.
#[derive(Debug, Clone, Default)]
pub struct StillPlanSettingsSource {
    cell: Arc<Mutex<StillPlanSettings>>,
}

impl StillPlanSettingsSource {
    /// Ячейка с начальными значениями.
    pub fn new(initial: StillPlanSettings) -> Self {
        Self {
            cell: Arc::new(Mutex::new(initial)),
        }
    }

    /// Значения для ближайшего нажатия (копия: дальнейшие замены её не меняют).
    pub fn current(&self) -> StillPlanSettings {
        self.cell.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Заменяет значения целиком (со следующего нажатия).
    pub fn replace(&self, settings: StillPlanSettings) {
        *self.cell.lock().unwrap_or_else(PoisonError::into_inner) = settings;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use still_contract::lens_shading::PlannedLensShading;
    use still_contract::quality::EncoderQuality;

    #[test]
    fn defaults_are_todays_behaviour() {
        let settings = StillPlanSettings::default();
        assert_eq!((settings.quality.heif.get(), settings.quality.jpeg.get()), (95, 95));
        assert_eq!(settings.media_folder.as_str(), "DCIM/Camera");
        assert_eq!(settings.mirror, StillMirror::AsSensor);
        assert_eq!(settings.lens_shading, PlannedLensShading::default());
    }

    #[test]
    fn a_clone_of_the_source_sees_the_replacement_and_a_taken_copy_does_not() {
        let owner = StillPlanSettingsSource::default();
        let reader = owner.clone();
        let taken = reader.current();
        owner.replace(StillPlanSettings {
            quality: StillQuality {
                heif: EncoderQuality::try_from(70).unwrap_or_default(),
                ..StillQuality::default()
            },
            ..StillPlanSettings::default()
        });
        assert_eq!(reader.current().quality.heif.get(), 70, "читатель видит замену");
        assert_eq!(taken.quality.heif.get(), 95, "уже взятая копия не меняется");
    }

    #[test]
    fn lens_shading_follows_the_render_config_section() {
        use render_loop::config::{LensShadingMode, RenderLoopConfig};
        let mut render = RenderLoopConfig::default();
        assert_eq!(
            StillPlanSettings::with_lens_shading_of(&render).lens_shading,
            PlannedLensShading::default()
        );
        render.viewfinder.lens_shading.mode = LensShadingMode::Disabled;
        assert_eq!(
            StillPlanSettings::with_lens_shading_of(&render).lens_shading,
            PlannedLensShading::Disabled
        );
    }
}
