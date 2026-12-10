//! Короткие уведомления страницы `Settings → Video ›`: итог выбора папки/USB OTG и итог ввода числа.
//!
//! Состояние экрана хранит уведомление **типом**, а не готовой строкой: текст строится при сборке страницы из
//! таблицы текстов. Поэтому на экран не попадает чужая проза (причина отказа от платформы) и все слова остаются
//! в конфиге (`VideoFootnoteTexts`).

use settings_contract::VideoSettings;
use shell_contract::saf_storage::SafRejectionCause;

use super::slider::{ClampEdge, SliderTarget, SliderValue, fill_value};
use super::video_text::VideoSettingsText;

/// Почему выбранную в системном пикере папку не взяли местом записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SafNotice {
    /// Для `USB OTG` выбран каталог не на съёмном USB-накопителе.
    UsbDriveNotRemovable,
    /// Том выбранного каталога не подключён или не смонтирован.
    VolumeNotMounted,
    /// В каталоге нельзя создавать файлы (или это не каталог, или нет прав).
    FolderNotWritable,
    /// Проверка каталога не удалась или пикер не смог его отдать.
    FolderUnavailable,
}

impl SafNotice {
    /// Уведомление по типизированной причине отказа платформы (`SafRejectionCause`).
    pub const fn for_rejection(cause: SafRejectionCause) -> Self {
        match cause {
            SafRejectionCause::NotRemovableUsb => Self::UsbDriveNotRemovable,
            SafRejectionCause::VolumeNotMounted => Self::VolumeNotMounted,
            SafRejectionCause::NotWritable => Self::FolderNotWritable,
            SafRejectionCause::ProbeFailed => Self::FolderUnavailable,
        }
    }

    /// Текст уведомления под подстраницей места сохранения.
    pub fn text(self, text: &VideoSettingsText) -> &str {
        let footnotes = &text.footnotes;
        match self {
            Self::UsbDriveNotRemovable => &footnotes.storage_usb_not_removable,
            Self::VolumeNotMounted => &footnotes.storage_volume_not_mounted,
            Self::FolderNotWritable => &footnotes.storage_folder_not_writable,
            Self::FolderUnavailable => &footnotes.storage_folder_unavailable,
        }
    }
}

/// Итог ввода числа с клавиатуры, о котором надо сказать под строкой ползунка (решение 09.12.2026, пункт B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NumericNotice {
    /// Ползунок, под строкой которого показывается уведомление.
    pub target: SliderTarget,
    /// Что случилось с введённым числом.
    pub kind: NumericNoticeKind,
}

/// Что случилось с введённым числом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumericNoticeKind {
    /// Число было вне диапазона и прижато к границе `edge`; применено `applied`.
    Clamped {
        /// Граница, к которой прижали.
        edge: ClampEdge,
        /// Значение, которое ушло владельцу настроек.
        applied: SliderValue,
    },
    /// Введено не целое число: значение не менялось.
    NotANumber,
}

impl NumericNotice {
    /// Новый снимок сделал уведомление неактуальным: значение ползунка сдвинулось не по этому уведомлению.
    ///
    /// Уведомление описывает ввод с клавиатуры. Оно живёт, пока значение его ползунка остаётся таким, каким
    /// его оставил ввод. Поэтому уведомление гаснет, если значение ушло от прежнего снимка (ползунком, другой
    /// страницей, откатом владельца) и это не то значение, которое само уведомление привело в силу:
    /// * `Clamped` — снимок с прижатым значением `applied` приходит как ответ на сам ввод и уведомление не гасит;
    /// * `NotANumber` — значение не менялось вовсе, любой его сдвиг означает правку из другого источника.
    ///
    /// Снимок с тем же значением ползунка (чужая настройка, повторная доставка) уведомление не трогает.
    pub fn is_outdated_by(self, before: &VideoSettings, after: &VideoSettings) -> bool {
        let value_before = self.target.current_value(before);
        let value_after = self.target.current_value(after);
        if value_before == value_after {
            return false;
        }
        match self.kind {
            NumericNoticeKind::Clamped { applied, .. } => value_after != applied,
            NumericNoticeKind::NotANumber => true,
        }
    }

    /// Текст уведомления («Maximum 220 Mbps.», «Enter a whole number.»).
    pub fn text(self, text: &VideoSettingsText) -> String {
        let footnotes = &text.footnotes;
        match self.kind {
            NumericNoticeKind::Clamped { edge, applied } => {
                let template = match edge {
                    ClampEdge::Minimum => &footnotes.numeric_clamped_to_minimum,
                    ClampEdge::Maximum => &footnotes.numeric_clamped_to_maximum,
                };
                fill_value(template, &applied.value_text(&text.values))
            }
            NumericNoticeKind::NotANumber => footnotes.numeric_not_a_number.clone(),
        }
    }
}
