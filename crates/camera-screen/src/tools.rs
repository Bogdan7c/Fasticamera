//! М3 «инструменты как данные» (`docs/ios-camera/feature-map.md`): идентификаторы инструментов,
//! набор значков над кадром («Essentials») и состав меню Controls.
//!
//! Ряд значков и меню — **данные** (`Vec<ToolId>` из конфига), а не вёрстка «вручную»: так экран
//! «Edit / Reset to Essentials» из iOS 27 потом правит список, а не код виджета.

use thiserror::Error;

use look_contract::PresetId;

use settings_contract::Aid;
use video_contract::{DualCamToggle, StabilizationMode, TorchVideoMode, ViewAssistMode};

use crate::settings::{AspectRatio, FlashMode, RawCapture, TimerSetting};

/// Инструмент камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolId {
    /// Белое (white-balance 02, WB35): инструмент карточки `Submenu(White)`. Ни значка верхнего ряда, ни пункта меню
    /// Controls у него нет: карточку открывает отдельная кнопка рядом с затвором.
    White,
    /// Ручная выдержка + ISO (сессия 08e): инструмент карточки `Submenu(ManualExposure)`.
    /// Ни значка верхнего ряда, ни пункта меню Controls — карточку открывает капля выдержки у затвора.
    ManualExposure,
    Flash,
    Raw,
    Timer,
    Exposure,
    Aspect,
    Grid,
    Level,
    /// Место под Live Photos (бэклог). Не реализовано, конфиг его отвергает.
    Live,
    /// Быстрый выбор пресета вида (решения 187, 201): нижняя карточка с именами пресетов. Пункт доступен, только
    /// когда библиотека пресетов прислала факты о виде (`LookFacts`).
    Styles,
    /// Место под ночной режим (photo+). Не реализовано.
    Night,
    /// Фонарик видеорежима (Off / On / Auto).
    Torch,
    /// Двухкамерный режим `Dual-Cam` (видео 09).
    DualCam,
    /// Стабилизация видео (Off / Standard / Action / Horizon).
    Stabilization,
    /// View Assist для плоского Log-профиля (Flat / Rec.709).
    ViewAssist,
    /// Вход на полную страницу настроек (решение 354): круглый пункт шторки с шестерёнкой.
    Settings,
}

impl ToolId {
    /// Может ли инструмент стоять пунктом меню Controls. Белое — нет: его карточку открывает кнопка у затвора
    /// (WB35), а шторка Controls не меняется.
    pub const fn can_be_menu_item(self) -> bool {
        !matches!(self, ToolId::White | ToolId::ManualExposure)
    }

    /// Реализован ли инструмент в v1. Нереализованные нельзя положить в конфиг.
    pub const fn is_implemented(self) -> bool {
        !matches!(self, ToolId::Live | ToolId::Night)
    }

    /// Может ли инструмент стоять значком над кадром (`behavior.md` 2.2: вспышка, RAW, таймер, EV, фонарик, Dual-Cam).
    /// Остальные живут только в меню Controls (и при желании в верхнем поповере).
    pub const fn can_be_strip_icon(self) -> bool {
        matches!(
            self,
            ToolId::Flash | ToolId::Raw | ToolId::Timer | ToolId::Exposure | ToolId::Torch | ToolId::DualCam
        )
    }
}

/// Один вариант в подменю инструмента — «значение + к какому инструменту относится».
///
/// Тип связывает инструмент и его настройку: нельзя выбрать «таймер = 16:9».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOption {
    Flash(FlashMode),
    Raw(RawCapture),
    Timer(TimerSetting),
    Aspect(AspectRatio),
    /// Сетка: выбор уходит владельцу настроек (`Effect::Settings`), экран значение не хранит (решение 346).
    Grid(Aid),
    /// Уровень: то же.
    Level(Aid),
    /// Пресет в карточке Styles. Список вариантов динамический (берётся из `LookFacts::presets`), поэтому вариант
    /// несёт идентификатор пресета, а не значение настройки съёмки.
    Style(PresetId),
    /// Фонарик видеорежима.
    Torch(TorchVideoMode),
    /// Переключатель `Dual-Cam`.
    DualCam(DualCamToggle),
    /// Стабилизация видео.
    Stabilization(StabilizationMode),
    /// Превью LUT для Log-видео (`ViewAssistMode`).
    ViewAssist(ViewAssistMode),
}

impl ToolOption {
    /// Инструмент, чьему подменю принадлежит вариант.
    pub const fn tool(self) -> ToolId {
        match self {
            ToolOption::Flash(_) => ToolId::Flash,
            ToolOption::Raw(_) => ToolId::Raw,
            ToolOption::Timer(_) => ToolId::Timer,
            ToolOption::Aspect(_) => ToolId::Aspect,
            ToolOption::Grid(_) => ToolId::Grid,
            ToolOption::Level(_) => ToolId::Level,
            ToolOption::Style(_) => ToolId::Styles,
            ToolOption::Torch(_) => ToolId::Torch,
            ToolOption::DualCam(_) => ToolId::DualCam,
            ToolOption::Stabilization(_) => ToolId::Stabilization,
            ToolOption::ViewAssist(_) => ToolId::ViewAssist,
        }
    }
}

/// Почему набор инструментов не принят.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ToolSetError {
    #[error("инструмент {0:?} не реализован в v1 и не может стоять в наборе")]
    NotImplemented(ToolId),
    #[error("инструмент {0:?} повторяется в наборе")]
    Duplicate(ToolId),
    #[error("инструмент {0:?} нельзя ставить значком над кадром")]
    NotAStripIcon(ToolId),
    #[error("инструмент {0:?} нельзя ставить пунктом меню Controls")]
    NotAMenuItem(ToolId),
    #[error("меню Controls пусто")]
    EmptyMenu,
}

/// Набор инструментов режима: значки над кадром и состав меню Controls.
///
/// Конструктор проверяет данные — невалидный набор не существует.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSet {
    strip: Vec<ToolId>,
    menu: Vec<ToolId>,
}

impl ToolSet {
    /// Пустой набор: у режима нет ни значков, ни меню Controls (раздел калибровки живёт своим меню). Минует проверку
    /// «меню не пусто» осознанно: она защищает режимы с меню Controls, а не режимы без него.
    pub(crate) fn none() -> Self {
        Self {
            strip: Vec::new(),
            menu: Vec::new(),
        }
    }

    /// Проверенный набор. Значки над кадром могут быть пустыми (пользователь убрал всё), меню — нет.
    pub fn new(strip: Vec<ToolId>, menu: Vec<ToolId>) -> Result<Self, ToolSetError> {
        check_unique_and_implemented(&strip)?;
        check_unique_and_implemented(&menu)?;
        if let Some(tool) = strip.iter().find(|tool| !tool.can_be_strip_icon()) {
            return Err(ToolSetError::NotAStripIcon(*tool));
        }
        if let Some(tool) = menu.iter().find(|tool| !tool.can_be_menu_item()) {
            return Err(ToolSetError::NotAMenuItem(*tool));
        }
        if menu.is_empty() {
            return Err(ToolSetError::EmptyMenu);
        }
        Ok(Self { strip, menu })
    }

    /// Значки над кадром в порядке слева направо (до фильтра «таймер виден, только когда включён»).
    pub fn strip(&self) -> &[ToolId] {
        &self.strip
    }

    /// Пункты меню Controls в порядке сетки.
    pub fn menu(&self) -> &[ToolId] {
        &self.menu
    }

    /// Есть ли инструмент в меню Controls.
    pub fn menu_contains(&self, tool: ToolId) -> bool {
        self.menu.contains(&tool)
    }

    /// Есть ли инструмент среди значков над кадром.
    pub fn strip_contains(&self, tool: ToolId) -> bool {
        self.strip.contains(&tool)
    }
}

fn check_unique_and_implemented(tools: &[ToolId]) -> Result<(), ToolSetError> {
    for (index, tool) in tools.iter().enumerate() {
        if !tool.is_implemented() {
            return Err(ToolSetError::NotImplemented(*tool));
        }
        if tools[..index].contains(tool) {
            return Err(ToolSetError::Duplicate(*tool));
        }
    }
    Ok(())
}
