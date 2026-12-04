//! Факты ручной выдержки и ISO, приходящие экрану от движка (сессия 08e).
//!
//! Экран не владеет пределами сенсора и фактической экспозицией — он только читает их из снимка
//! [`ManualExposureFacts`] и показывает пользователю режим (`AUTO / S / ISO / M`), живые значения
//! и допустимые шкалы активной камеры.

use camera_contract::control::{Control, ExposureTime, Iso};

/// Режим ручной/полуавтоматической экспозиции, вычисляемый по состоянию обеих осей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManualExposureMode {
    /// Обе оси на автомате (`AUTO`).
    Auto,
    /// Выдержка задана вручную, ISO ведёт автомат (`S`).
    ShutterPriority,
    /// ISO задан вручную, выдержку ведёт автомат (`ISO`).
    IsoPriority,
    /// Обе оси заданы вручную (`M`): компенсация EV не действует, ползунок солнца скрыт.
    Manual,
}

impl ManualExposureMode {
    /// Задана ли вручную хотя бы одна ось (окрашивает каплю/капсулу в жёлтый цвет).
    pub const fn is_manual_any(self) -> bool {
        !matches!(self, Self::Auto)
    }

    /// Заданы ли вручную обе оси (`M`).
    pub const fn is_fully_manual(self) -> bool {
        matches!(self, Self::Manual)
    }

    /// Короткая подпись режима для капли и карточки (все символы входят в `bake.json`).
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::ShutterPriority => "S",
            Self::IsoPriority => "ISO",
            Self::Manual => "M",
        }
    }
}

/// Допустимые пределы активной камеры для ручной выдержки (с учётом потолка превью) и ISO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualExposureRanges {
    pub min_shutter: ExposureTime,
    pub max_shutter: ExposureTime,
    pub min_iso: Iso,
    pub max_iso: Iso,
}

impl ManualExposureRanges {
    /// Зажимает выдержку в допустимый диапазон активной камеры.
    pub fn clamp_shutter(self, shutter: ExposureTime) -> ExposureTime {
        if self.min_shutter > self.max_shutter {
            return self.min_shutter;
        }
        shutter.clamp(self.min_shutter, self.max_shutter)
    }

    /// Зажимает ISO в допустимый диапазон активной камеры.
    pub fn clamp_iso(self, iso: Iso) -> Iso {
        if self.min_iso > self.max_iso {
            return self.min_iso;
        }
        iso.clamp(self.min_iso, self.max_iso)
    }

    /// Можно ли двигать шкалу выдержки (диапазон строго непустой).
    pub fn has_shutter_span(self) -> bool {
        self.min_shutter < self.max_shutter
    }

    /// Можно ли двигать шкалу ISO (диапазон строго непустой).
    pub fn has_iso_span(self) -> bool {
        self.min_iso < self.max_iso
    }
}

/// Поддерживает ли активная камера ручное управление сенсором.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ManualExposureSupport {
    #[default]
    Unavailable,
    Supported(ManualExposureRanges),
}

/// Снимок состояния выдержки и ISO, достаточный для капли, карточки «Выдержка + ISO»,
/// капсулы `CALIBRATE` и скрытия ползунка EV в режиме `M`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualExposureFacts {
    /// Желаемое/заданное управление выдержкой (`Auto` или `Manual`).
    pub shutter_control: Control<ExposureTime>,
    /// Желаемое/заданное управление ISO (`Auto` или `Manual`).
    pub iso_control: Control<Iso>,
    /// Последнее фактически применённое значение выдержки из результата кадра HAL.
    pub live_shutter: Option<ExposureTime>,
    /// Последнее фактически применённое значение ISO из результата кадра HAL.
    pub live_iso: Option<Iso>,
    /// Диапазоны активной камеры (с учётом потолка превью / видео).
    pub support: ManualExposureSupport,
}

impl ManualExposureFacts {
    /// Начальное состояние до первого снимка движка: полный `AUTO`, диапазоны неизвестны.
    pub const STARTING: Self = Self {
        shutter_control: Control::Auto,
        iso_control: Control::Auto,
        live_shutter: None,
        live_iso: None,
        support: ManualExposureSupport::Unavailable,
    };

    /// Текущий режим экспозиции (`AUTO / S / ISO / M`).
    pub fn mode(&self) -> ManualExposureMode {
        match (self.shutter_control, self.iso_control) {
            (Control::Auto, Control::Auto) => ManualExposureMode::Auto,
            (Control::Manual(_), Control::Auto) => ManualExposureMode::ShutterPriority,
            (Control::Auto, Control::Manual(_)) => ManualExposureMode::IsoPriority,
            (Control::Manual(_), Control::Manual(_)) => ManualExposureMode::Manual,
        }
    }

    /// Полностью ли ручной режим `M`.
    pub fn is_fully_manual(&self) -> bool {
        self.mode().is_fully_manual()
    }

    /// Поддерживаемые диапазоны активной камеры, если доступны.
    pub fn supported_ranges(&self) -> Option<ManualExposureRanges> {
        match self.support {
            ManualExposureSupport::Supported(ranges) => Some(ranges),
            ManualExposureSupport::Unavailable => None,
        }
    }

    /// Выдержка для отображения: ручное значение (поджатое в диапазон активной камеры)
    /// либо последнее живое значение автоэкспозиции.
    pub fn displayed_shutter(&self) -> Option<ExposureTime> {
        match self.shutter_control {
            Control::Manual(shutter) => Some(match self.support {
                ManualExposureSupport::Supported(ranges) => ranges.clamp_shutter(shutter),
                ManualExposureSupport::Unavailable => shutter,
            }),
            Control::Auto => self.live_shutter,
        }
    }

    /// ISO для отображения: ручное значение (поджатое в диапазон активной камеры)
    /// либо последнее живое значение автоэкспозиции.
    pub fn displayed_iso(&self) -> Option<Iso> {
        match self.iso_control {
            Control::Manual(iso) => Some(match self.support {
                ManualExposureSupport::Supported(ranges) => ranges.clamp_iso(iso),
                ManualExposureSupport::Unavailable => iso,
            }),
            Control::Auto => self.live_iso,
        }
    }
}

impl Default for ManualExposureFacts {
    fn default() -> Self {
        Self::STARTING
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn shutter_ms(ms: u64) -> ExposureTime {
        ExposureTime::new(Duration::from_millis(ms)).expect("выдержка")
    }

    fn iso(val: u32) -> Iso {
        Iso::new(val).expect("ISO")
    }

    #[test]
    fn mode_reflects_every_combination_of_shutter_and_iso_controls() {
        let mut facts = ManualExposureFacts::STARTING;
        assert_eq!(facts.mode(), ManualExposureMode::Auto);
        assert!(!facts.mode().is_manual_any());
        assert!(!facts.is_fully_manual());

        facts.shutter_control = Control::Manual(shutter_ms(50));
        assert_eq!(facts.mode(), ManualExposureMode::ShutterPriority);
        assert_eq!(facts.mode().short_label(), "S");
        assert!(facts.mode().is_manual_any());
        assert!(!facts.is_fully_manual());

        facts.iso_control = Control::Manual(iso(400));
        assert_eq!(facts.mode(), ManualExposureMode::Manual);
        assert_eq!(facts.mode().short_label(), "M");
        assert!(facts.mode().is_manual_any());
        assert!(facts.is_fully_manual());

        facts.shutter_control = Control::Auto;
        assert_eq!(facts.mode(), ManualExposureMode::IsoPriority);
        assert_eq!(facts.mode().short_label(), "ISO");
        assert!(facts.mode().is_manual_any());
        assert!(!facts.is_fully_manual());
    }

    #[test]
    fn displayed_values_clamp_manual_values_to_active_camera_range() {
        let facts = ManualExposureFacts {
            shutter_control: Control::Manual(shutter_ms(1_000)),
            iso_control: Control::Manual(iso(6_400)),
            live_shutter: Some(shutter_ms(16)),
            live_iso: Some(iso(100)),
            support: ManualExposureSupport::Supported(ManualExposureRanges {
                min_shutter: shutter_ms(1),
                max_shutter: shutter_ms(600),
                min_iso: iso(100),
                max_iso: iso(1_600),
            }),
        };
        assert_eq!(facts.displayed_shutter(), Some(shutter_ms(600)));
        assert_eq!(facts.displayed_iso(), Some(iso(1_600)));
    }
}
