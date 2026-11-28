//! Снимок настроек для потребителей: неизменяемая копия со счётчиком поколения.

use crate::settings::AppSettings;
use crate::white::{WhiteFollowSpeed, WhiteOnReturn};

/// Номер поколения значений настроек: растёт на единицу при каждом принятом изменении.
/// Потребитель сравнивает номер и перечитывает значения только при смене.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SettingsGeneration(u64);

impl SettingsGeneration {
    /// Поколение сразу после открытия.
    pub const INITIAL: Self = Self(0);

    /// Следующее поколение.
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Число для логов и тестов.
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Почему записи на диск запрещены (файл не трогаем, чтобы ничего не затереть).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveRefusal {
    /// Файл записан более новой версией приложения: не затираем (решение 346, тест «файл новее»).
    NewerSchema {
        /// Версия схемы в файле.
        found: u32,
        /// Максимальная версия, которую понимаем мы.
        supported: u32,
    },
    /// Испорченный файл не удалось убрать в карантин.
    QuarantineFailed,
    /// Файл существует, но прочитать его не удалось.
    ReadFailed,
}

/// Живут ли изменения на диске.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistenceState {
    /// Изменения пишутся в файл.
    Saved,
    /// Запись запрещена: изменения живут только в этом запуске.
    SavesRefused(SaveRefusal),
    /// Режим «только память» (файла нет по конфигу или не запустился поток записи).
    InMemoryOnly,
}

/// Событие, о котором экран может сообщить человеку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsWarning {
    /// Испорченный файл убран в сторону под этим именем, работаем на умолчаниях.
    CorruptFileSetAside {
        /// Имя файла-карантина (без каталога).
        quarantined_as: String,
    },
    /// Файл новее нашей версии: оставлен нетронутым, работаем на умолчаниях.
    NewerSchemaKeptUntouched {
        /// Версия в файле.
        found: u32,
        /// Наша версия.
        supported: u32,
    },
    /// Последняя запись на диск не удалась (прежний файл цел).
    SaveFailed {
        /// Причина текстом.
        reason: String,
    },
    /// Из прежнего `white.json` перенесён выбор белого (информационно). `None` — поле там не было.
    LegacyWhiteImported {
        /// Перенесённое правило возврата.
        on_return: Option<WhiteOnReturn>,
        /// Перенесённая скорость слежения.
        follow_speed: Option<WhiteFollowSpeed>,
    },
}

/// Неизменяемое состояние настроек. Дёшево делится через `Arc`.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsSnapshot {
    /// Поколение значений (предупреждения номер не меняют).
    pub generation: SettingsGeneration,
    /// Значения.
    pub settings: AppSettings,
    /// Состояние записи на диск.
    pub persistence: PersistenceState,
    /// Предупреждения для экрана.
    pub warnings: Vec<SettingsWarning>,
}
