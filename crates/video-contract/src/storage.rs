//! Хранилище записи, USB OTG, пороги свободного места и задел `VA7` (контейнер и сегментация).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Максимальная длина SAF URI в байтах.
pub const MAX_URI_REF_LEN: usize = 2048;

/// Жёсткий порог автостопа записи (1 ГиБ = `1_073_741_824` байт, решение `A4`).
pub const HARD_STOP_FREE_SPACE_BYTES: u64 = 1_073_741_824;

/// Минимальный размер сегмента для задела `VA7` (16 МиБ).
pub const MIN_SEGMENT_SIZE_BYTES: u64 = 16 * 1024 * 1024;

/// Ошибка создания [`UriRef`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UriRefError {
    /// Пустой URI или одни пробелы.
    #[error("URI не должен быть пустым")]
    Empty,
    /// Слишком длинный URI.
    #[error("длина URI ({len} байт) превышает лимит {MAX_URI_REF_LEN} байт")]
    TooLong {
        /// Фактическая длина.
        len: usize,
    },
    /// Управляющие символы в строке.
    #[error("URI содержит недопустимые управляющие символы")]
    ControlCharacters,
}

/// Проверенная ссылка на дерево документов Android SAF (`DocumentFile` tree URI).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UriRef(String);

impl UriRef {
    /// Возвращает строковое представление URI.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UriRef {
    type Error = UriRefError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() {
            return Err(UriRefError::Empty);
        }
        if value.len() > MAX_URI_REF_LEN {
            return Err(UriRefError::TooLong { len: value.len() });
        }
        if value.chars().any(char::is_control) {
            return Err(UriRefError::ControlCharacters);
        }
        Ok(Self(value))
    }
}

impl From<UriRef> for String {
    fn from(value: UriRef) -> Self {
        value.0
    }
}

/// Место сохранения видеофайла (`VD15`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageDestination {
    /// Штатная папка `DCIM/Camera` через MediaStore — умолчание.
    #[default]
    DefaultMediaStore,
    /// Произвольная папка во внутреннем хранилище или SD через SAF.
    CustomSafFolder(UriRef),
    /// Внешний накопитель USB OTG напрямую через SAF `ParcelFileDescriptor`.
    /// Если накопитель отключён — запись не стартует (`VD15`, инвариант 4).
    UsbOtgSaf(UriRef),
}

/// Порог предупреждения о малом свободном месте на носителе (решение `A4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowSpaceWarningThreshold {
    /// 2 ГиБ.
    Gb2,
    /// 5 ГиБ — умолчание (`A4`).
    #[default]
    Gb5,
    /// 10 ГиБ.
    Gb10,
}

impl LowSpaceWarningThreshold {
    /// Все варианты порога предупреждения.
    pub const ALL: [Self; 3] = [Self::Gb2, Self::Gb5, Self::Gb10];

    /// Порог в гибибайтах (`2`, `5`, `10`).
    pub const fn gibibytes(self) -> u64 {
        match self {
            Self::Gb2 => 2,
            Self::Gb5 => 5,
            Self::Gb10 => 10,
        }
    }

    /// Порог предупреждения в байтах.
    pub const fn as_bytes(self) -> u64 {
        self.gibibytes() * 1_073_741_824
    }

    /// Оценивает свободное место относительно фиксированного автостопа (1 ГиБ) и выбранного порога предупреждения.
    pub const fn evaluate_free_space(self, free_bytes: u64) -> SpaceStatus {
        if free_bytes <= HARD_STOP_FREE_SPACE_BYTES {
            SpaceStatus::BelowHardStop
        } else if free_bytes <= self.as_bytes() {
            SpaceStatus::LowWarning
        } else {
            SpaceStatus::Ok
        }
    }
}

/// Текущая оценка свободного места для записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpaceStatus {
    /// Места достаточно.
    Ok,
    /// Достигнут настроенный порог предупреждения (но выше 1 ГиБ).
    LowWarning,
    /// Достигнут жёсткий порог автостопа (`≤ 1 ГиБ`): старт запрещён / текущая запись финализируется.
    BelowHardStop,
}

/// Формат медиаконтейнера (`VD11` + задел `VA7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerFormat {
    /// Стандартный `.mp4` (`AAC` звук) — умолчание.
    #[default]
    Mp4,
    /// QuickTime `.mov` (наш чистый Rust-муксер с несжатым `WAV/LPCM` звуком).
    Mov,
    /// Задел `VA7`: отказоустойчивый фрагментированный `fMP4` (потоковый сброс `moof/mdat`).
    FragmentedMp4,
}

/// Ошибка создания [`SegmentMaxBytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("размер сегмента должен быть не меньше {MIN_SEGMENT_SIZE_BYTES} байт, получено {value}")]
pub struct SegmentSizeError {
    /// Отклонённое значение.
    pub value: u64,
}

/// Максимальный размер одного сегмента при авторазбиении (задел `VA7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct SegmentMaxBytes(u64);

impl SegmentMaxBytes {
    /// Создаёт проверенный лимит размера сегмента (например, 4 ГиБ − запас под FAT32).
    pub const fn new_bytes(value: u64) -> Result<Self, SegmentSizeError> {
        if value >= MIN_SEGMENT_SIZE_BYTES {
            Ok(Self(value))
        } else {
            Err(SegmentSizeError { value })
        }
    }

    /// Возвращает лимит в байтах.
    pub const fn as_bytes(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for SegmentMaxBytes {
    type Error = SegmentSizeError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new_bytes(value)
    }
}

impl From<SegmentMaxBytes> for u64 {
    fn from(value: SegmentMaxBytes) -> Self {
        value.0
    }
}

/// Политика сегментации файла для будущего отказоустойчивого муксера (`VA7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentPolicy {
    /// Один непрерывный файл (текущий план `video`) — умолчание.
    #[default]
    SingleFile,
    /// Автоматическое разбиение файла при достижении лимита (например, под FAT32) — задел `VA7`.
    SplitBySizeBytes {
        /// Максимальный размер одного сегмента.
        max_bytes: SegmentMaxBytes,
    },
}
