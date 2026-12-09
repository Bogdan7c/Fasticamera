//! Настройки приложения глазами экрана (решения 346–357): один владелец — приложение (`app-config`), экран только
//! **читает** последний снимок и шлёт намерения `Effect::Settings`.
//!
//! # Инварианты
//! * Экран настройки не хранит: значения страницы, сетка, уровень, шаг EV, слоты таймера, сторона кнопки белого и
//!   формат снимка берутся из [`SettingsView::snapshot`]. Свою копию значения экран не заводит.
//! * До первого снимка работают **умолчания из `ScreenConfig`** (`exposure`, `timer`, `white.button_side`,
//!   `capture.primary_format`): приложение присылает снимок при старте, но экран обязан жить и без него (тесты,
//!   сценарии, запуск без `app-config`). После снимка правда одна — снимок; конфиг экрана остаётся лишь запасом.
//! * Маршрут страницы ([`SettingsRoute`]) — состояние экрана (куда пользователь дошёл), а не настройка.

mod fallback;
pub(crate) mod memory;
mod route;
mod wish;

use std::sync::Arc;

use settings_contract::{Aid, FramingAids, SettingsSnapshot};

pub use fallback::FallbackValues;
pub use route::{BackOutcome, SettingsPage, SettingsRoute};
pub use wish::CameraActivityWish;

use crate::config::ScreenConfig;
use crate::exposure::ExposureConfig;
use crate::shutter::PrimaryFormat;
use crate::shutter::TimerConfig;
use crate::white_config::WhiteButtonSide;

/// Что экран знает о настройках приложения.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsView {
    snapshot: Option<Arc<SettingsSnapshot>>,
    fallback: FallbackValues,
    route: SettingsRoute,
    /// Сколько раз владелец отверг изменение (диагностика; значение на экране при отказе не меняется).
    rejected_changes: u32,
}

impl SettingsView {
    pub(crate) fn new(config: &ScreenConfig) -> Self {
        Self {
            snapshot: None,
            fallback: FallbackValues::of(config),
            route: SettingsRoute::default(),
            rejected_changes: 0,
        }
    }

    /// Последний снимок; `None` — приложение его ещё не прислало.
    pub fn snapshot(&self) -> Option<&Arc<SettingsSnapshot>> {
        self.snapshot.as_ref()
    }

    pub(crate) fn accept_snapshot(&mut self, snapshot: Arc<SettingsSnapshot>) {
        self.snapshot = Some(snapshot);
    }

    pub(crate) fn note_rejection(&mut self) {
        self.rejected_changes = self.rejected_changes.saturating_add(1);
    }

    /// Сколько изменений владелец отверг за жизнь экрана.
    pub fn rejected_changes(&self) -> u32 {
        self.rejected_changes
    }

    /// Маршрут страницы настроек (пуст — страница закрыта).
    pub fn route(&self) -> &SettingsRoute {
        &self.route
    }

    pub(crate) fn route_mut(&mut self) -> &mut SettingsRoute {
        &mut self.route
    }

    /// Сетка и уровень из снимка (до снимка — выключены).
    pub fn framing_aids(&self) -> FramingAids {
        self.snapshot
            .as_ref()
            .map_or_else(FramingAids::default, |snapshot| snapshot.settings.aids)
    }

    /// Включена ли сетка.
    pub fn grid_is_on(&self) -> bool {
        self.framing_aids().grid == Aid::On
    }

    /// Включён ли уровень.
    pub fn level_is_on(&self) -> bool {
        self.framing_aids().level == Aid::On
    }

    /// Шаг и пределы EV, действующие сейчас.
    pub fn exposure_config(&self) -> ExposureConfig {
        match &self.snapshot {
            Some(snapshot) => fallback::exposure_config_of(&snapshot.settings.exposure),
            None => self.fallback.exposure,
        }
    }

    /// Секунды трёх слотов таймера, действующие сейчас.
    pub fn timer_config(&self) -> TimerConfig {
        match &self.snapshot {
            Some(snapshot) => fallback::timer_config_of(snapshot.settings.timer),
            None => self.fallback.timer,
        }
    }

    /// Сторона кнопки белого, действующая сейчас.
    pub fn white_button_side(&self) -> WhiteButtonSide {
        match &self.snapshot {
            Some(snapshot) => fallback::white_side_of(snapshot.settings.white.button_side),
            None => self.fallback.white_button_side,
        }
    }

    /// Формат основной картинки следующего снимка.
    pub fn primary_format(&self) -> PrimaryFormat {
        match &self.snapshot {
            Some(snapshot) => fallback::primary_format_of(snapshot.settings.photo.format),
            None => self.fallback.primary_format,
        }
    }

    /// Действующие настройки видеорежима (до первого снимка — `VideoSettings::default()`).
    pub fn video(&self) -> settings_contract::VideoSettings {
        self.snapshot
            .as_ref()
            .map_or_else(settings_contract::VideoSettings::default, |snapshot| {
                snapshot.settings.video.clone()
            })
    }

    /// Чего экран хочет от камеры: пока страница открыта — паузы (решение 350).
    pub fn camera_activity_wish(&self) -> CameraActivityWish {
        if self.route.is_open() {
            CameraActivityWish::PausedForSettings
        } else {
            CameraActivityWish::Live
        }
    }
}
