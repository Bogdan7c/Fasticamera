//! Состав автоматики 3A, который собирает корень композиции и отдаёт движку.
//!
//! Движок не создаёт исполнителей сам: он получает их готовыми (вендорские по умолчанию,
//! в 08a — наш AE) вместе с ящиками и памятью белой. Так замена
//! исполнителя и подключение потока рендера не требуют правки движка.

use camera_contract::auto_exposure::{ExposureDirective, ExposureProposalChannel};
use camera_contract::three_a::{DirectiveSlot, FlickerProtectionSetting, LowLightPriority, MainsFrequency};

use std::sync::Arc;
use std::time::Duration;

use crate::config::ThreeAConfig;
use crate::flash_status::FlashStillObserver;
use crate::three_a_control::{ExposureController, FocusController};
use crate::three_a_own::RawStatsExposure;
use crate::three_a_vendor::{VendorExposure, VendorFocus};
use crate::white::WhiteWiring;

/// Исполнители 3A и подключения белой.
pub struct ThreeAWiring {
    pub exposure: Box<dyn ExposureController>,
    pub focus: Box<dyn FocusController>,
    /// Белая: ящик указаний рендеру, ящик ответов источника, память (план white-balance).
    pub white: WhiteWiring,
    /// Сюда движок кладёт указание нашему AE (где мерить, блокировка, что стоит в запросе);
    /// читает поток рендера (08a). С вендорским AE ящик просто никто не читает.
    pub exposure_directives: DirectiveSlot<ExposureDirective>,
    /// Наблюдатель итогов снимков со вспышкой (14d); по умолчанию его нет, и итог идёт только событием.
    pub flash_observer: Option<Arc<dyn FlashStillObserver>>,
    /// Защита от мерцания на старте (из конфига); дальше её меняет команда `SetFlickerProtection`.
    /// Движок единственный владелец текущего значения и сам передаёт его бэкенду перед запросом, поэтому
    /// корень композиции обязан поставить сюда то же, что лежит в конфиге: для вендорского AE — частоту сети
    /// из конфига Android (`with_flicker_protection`), для нашего AE `own` выводит значение сам.
    pub flicker: FlickerProtectionSetting,
    /// Политика частоты в темноте на старте (из конфига); дальше её меняет `SetLowLightPriority`.
    pub low_light_priority: LowLightPriority,
    /// Потолок авто-выдержки фото на старте (из конфига); дальше меняет `SetPhotoAutoMaxShutter`.
    pub photo_auto_max_shutter: Duration,
}

impl ThreeAWiring {
    /// Состав сессии 08: вендорский AF, **временный** вендорский AE, белая со своими пустыми ящиками.
    pub fn vendor(config: &ThreeAConfig) -> Self {
        Self {
            exposure: Box::new(VendorExposure),
            focus: Box::new(VendorFocus::new(config.focus_marker_grace_frames)),
            white: WhiteWiring::default(),
            exposure_directives: DirectiveSlot::new(),
            flash_observer: None,
            // Умолчание конфига Android: 50 Гц (решение 67); корень композиции уточняет `with_flicker_protection`.
            flicker: FlickerProtectionSetting::Protect(MainsFrequency::Hz50),
            low_light_priority: config.exposure.low_light_priority,
            photo_auto_max_shutter: Duration::from_millis(u64::from(config.exposure.photo_auto_max_shutter_ms)),
        }
    }

    /// Состав 08a: **наш** AE по статистике RAW и вендорский AF. `proposals` — ящик, в который
    /// пишет рендер; `mains` — частота сети по умолчанию (конфиг Android, решение 67).
    pub fn own(config: &ThreeAConfig, proposals: ExposureProposalChannel, mains: MainsFrequency) -> Self {
        Self::vendor(config)
            .with_controllers(
                Box::new(RawStatsExposure::new(config.exposure, proposals, mains)),
                Box::new(VendorFocus::new(config.focus_marker_grace_frames)),
            )
            .with_flicker_protection(config.exposure.flicker.setting_for(mains))
            .with_low_light_priority(config.exposure.low_light_priority)
            .with_photo_auto_max_shutter(Duration::from_millis(u64::from(
                config.exposure.photo_auto_max_shutter_ms,
            )))
    }

    /// Тот же состав, но с другой защитой от мерцания на старте (вендорский AE: частота сети из конфига).
    pub fn with_flicker_protection(mut self, setting: FlickerProtectionSetting) -> Self {
        self.flicker = setting;
        self
    }

    /// Тот же состав, но с другой политикой частоты в темноте на старте.
    pub fn with_low_light_priority(mut self, priority: LowLightPriority) -> Self {
        self.low_light_priority = priority;
        self
    }

    /// Тот же состав, но с другим потолком авто-выдержки фото на старте.
    pub fn with_photo_auto_max_shutter(mut self, max_shutter: Duration) -> Self {
        self.photo_auto_max_shutter = max_shutter;
        self
    }

    /// Тот же состав, но с ящиком указаний AE, который уже держит читатель (поток рендера).
    pub fn with_exposure_directive_slot(mut self, slot: DirectiveSlot<ExposureDirective>) -> Self {
        self.exposure_directives = slot;
        self
    }

    /// Тот же состав, но с наблюдателем итогов снимков со вспышкой (14d).
    pub fn with_flash_observer(mut self, observer: Arc<dyn FlashStillObserver>) -> Self {
        self.flash_observer = Some(observer);
        self
    }

    /// Тот же состав, но с ящиками и памятью белой, которые уже держит читатель (поток рендера).
    pub fn with_white(mut self, white: WhiteWiring) -> Self {
        self.white = white;
        self
    }

    /// Тот же состав, но с другими исполнителями (08a, тесты).
    pub fn with_controllers(mut self, exposure: Box<dyn ExposureController>, focus: Box<dyn FocusController>) -> Self {
        self.exposure = exposure;
        self.focus = focus;
        self
    }
}

impl std::fmt::Debug for ThreeAWiring {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ThreeAWiring")
    }
}
