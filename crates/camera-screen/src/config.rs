//! Конфиг экрана камеры: все числа поведения и раскладки в одном месте, с метками происхождения
//! (`[doc]` / `[measured]` / `[review]` / `[reverse]` / `[derived]` / `[estimate]`; оценки — «подгонка, не Apple»).
//!
//! Значения по умолчанию документируют источник рядом с полем (в конфиге раздела). Неизвестное поле
//! в JSON — ошибка (`deny_unknown_fields`), невалидное значение — ошибка [`ScreenConfig::validate`].

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::calibration::{CalibrationConfig, CalibrationConfigError};
use crate::exposure::{ExposureConfig, ExposureConfigError};
use crate::focus::{FocusConfig, FocusConfigError};
use crate::layout::{LayoutConfig, LayoutError};
use crate::level::{LevelConfig, LevelConfigError};
use crate::level_horizon::{HorizonLevelConfig, HorizonLevelConfigError};
use crate::settings_page::{SettingsPageConfig, SettingsPageConfigError};
use crate::shutter::{CaptureConfig, CaptureConfigError, TimerConfig, TimerConfigError};
use crate::tools::{ToolId, ToolSet, ToolSetError};
use crate::white_config::{WhiteConfigError, WhiteScreenConfig};
use crate::widgets_config::{WidgetConfigError, WidgetLayoutConfig};
use crate::zoom_config::{ZoomConfig, ZoomConfigError};

/// Наборы инструментов режимов Photo и Video как данные (М3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ToolsConfig {
    /// Значки над кадром режима `PHOTO` («Essentials»).
    pub essentials: Vec<ToolId>,
    /// Состав и порядок меню Controls режима `PHOTO`.
    pub controls_menu: Vec<ToolId>,
    /// Верхние значки статуса режима `VIDEO` (правая сторона над кадром).
    pub video_essentials: Vec<ToolId>,
    /// Состав и порядок меню Controls режима `VIDEO`.
    pub video_controls_menu: Vec<ToolId>,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            essentials: vec![ToolId::Flash, ToolId::Raw, ToolId::Timer, ToolId::Exposure],
            controls_menu: vec![
                ToolId::Flash,
                ToolId::Aspect,
                ToolId::Timer,
                ToolId::Exposure,
                ToolId::Raw,
                ToolId::Grid,
                ToolId::Level,
                // Быстрый выбор пресета (решение 201): пункт виден, только когда библиотека пресетов прислала факты.
                ToolId::Styles,
                // Вход на полную страницу настроек (решение 354): девятый круглый пункт, последним.
                ToolId::Settings,
            ],
            video_essentials: vec![ToolId::Torch, ToolId::DualCam, ToolId::Exposure],
            video_controls_menu: vec![
                ToolId::Torch,
                ToolId::Exposure,
                ToolId::Stabilization,
                ToolId::DualCam,
                ToolId::ViewAssist,
                ToolId::Grid,
                ToolId::Level,
                ToolId::Settings,
            ],
        }
    }
}

impl ToolsConfig {
    /// Проверенный набор инструментов режима `PHOTO`.
    pub fn tool_set(&self) -> Result<ToolSet, ToolSetError> {
        ToolSet::new(self.essentials.clone(), self.controls_menu.clone())
    }

    /// Проверенный набор инструментов режима `VIDEO`.
    pub fn video_tool_set(&self) -> Result<ToolSet, ToolSetError> {
        ToolSet::new(self.video_essentials.clone(), self.video_controls_menu.clone())
    }
}

/// Конфиг экрана.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ScreenConfig {
    pub layout: LayoutConfig,
    pub exposure: ExposureConfig,
    pub timer: TimerConfig,
    /// Ожидание итога снимка (аддитивно, пакет P5c).
    pub capture: CaptureConfig,
    pub focus: FocusConfig,
    pub level: LevelConfig,
    /// Дебаунс индикатора уровня в VIDEO Horizon: пороги входа/выхода «упёрлись в предел» и удержания.
    pub horizon_level: HorizonLevelConfig,
    pub tools: ToolsConfig,
    /// Раскладка и вид виджетов (аддитивно, пакет P5b).
    pub widgets: WidgetLayoutConfig,
    /// Зум, лента кнопок, колесо, переходы между камерами (сессия 13).
    pub zoom: ZoomConfig,
    /// Раздел калибровки: флаг режима, доли зон, оси вектороскопа, предел картинки прибора (14b).
    pub calibration: CalibrationConfig,
    /// Панель белого: кнопки света, шаги шкал, округление показа (white-balance 02).
    pub white: WhiteScreenConfig,
    /// Страница настроек: тексты (английские, данные) и списки вариантов (16, решения 355–357).
    pub settings_page: SettingsPageConfig,
}

/// Ошибка конфига экрана.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ScreenConfigError {
    #[error("раскладка: {0}")]
    Layout(#[from] LayoutError),
    #[error("экспозиция: {0}")]
    Exposure(#[from] ExposureConfigError),
    #[error("таймер: {0}")]
    Timer(#[from] TimerConfigError),
    #[error("снимок: {0}")]
    Capture(#[from] CaptureConfigError),
    #[error("индикатор фокуса: {0}")]
    Focus(#[from] FocusConfigError),
    #[error("уровень: {0}")]
    Level(#[from] LevelConfigError),
    #[error("уровень в Horizon: {0}")]
    HorizonLevel(#[from] HorizonLevelConfigError),
    #[error("инструменты: {0}")]
    Tools(#[from] ToolSetError),
    #[error("виджеты: {0}")]
    Widgets(#[from] WidgetConfigError),
    #[error("зум: {0}")]
    Zoom(#[from] ZoomConfigError),
    #[error("раздел калибровки: {0}")]
    Calibration(#[from] CalibrationConfigError),
    #[error("панель белого: {0}")]
    White(#[from] WhiteConfigError),
    #[error("страница настроек: {0}")]
    SettingsPage(#[from] SettingsPageConfigError),
}

impl ScreenConfig {
    /// Проверяет все разделы; первая найденная ошибка возвращается как есть.
    pub fn validate(&self) -> Result<(), ScreenConfigError> {
        self.layout.validate()?;
        self.exposure.validate()?;
        self.timer.validate()?;
        self.capture.validate()?;
        self.focus.validate()?;
        self.level.validate()?;
        self.horizon_level.validate()?;
        self.tools.tool_set()?;
        self.tools.video_tool_set()?;
        self.widgets.validate()?;
        self.zoom.validate()?;
        self.calibration.validate()?;
        self.white.validate()?;
        self.settings_page.validate()?;
        // Ряд «Phone» + кнопки света: все видны без прокрутки (сверка раскладки белого с её конфигом кнопок).
        self.widgets
            .white_card
            .check_buttons_fit(self.white.max_buttons_without_scroll, &self.widgets.card)
            .map_err(WidgetConfigError::from)?;
        Ok(())
    }
}
