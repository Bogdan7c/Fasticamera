//! Ошибки повтора: всё, из-за чего журнал нельзя повторять вообще (код выхода 2).
//!
//! Различие «не совпало» (код 1) и «вход неполон» (код 2) — это не ошибки, а исходы отчёта
//! (см. [`crate::verdict`]). Здесь только то, из-за чего отчёта не будет совсем.

use thiserror::Error;

use crate::frame_input::InputBuildError;

/// Что нашлось в поле `schema` заголовка журнала, когда оно непригодно.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaFound {
    /// В заголовке нет поля `schema` совсем.
    Missing,
    /// Поле есть, но значение вне 1…`newest_known`.
    Version(u32),
}

impl std::fmt::Display for SchemaFound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => formatter.write_str("в заголовке нет поля schema"),
            Self::Version(version) => write!(formatter, "{version}"),
        }
    }
}

/// Код выхода инструмента, когда журнал снят схемой, которую повтор не знает (новее известной, нулевая или без поля).
pub const EXIT_CODE_UNSUPPORTED_SCHEMA: u8 = 3;
/// Код выхода для остальных непригодных журналов и ошибок запуска.
pub const EXIT_CODE_UNUSABLE: u8 = 2;

/// Журнал или настройки повтора непригодны.
#[derive(Debug, Error)]
pub enum ReplayError {
    /// Схема журнала повтору неизвестна. Повтор читает схемы от 1 до `newest_known`; у новее формат мог поменяться, и
    /// «повторить как получится» значило бы угадывать, поэтому отказ явный и со своим кодом выхода.
    #[error(
        "схема журнала не поддерживается: {found}; этот инструмент читает схемы от 1 до {newest_known} (повторять журнал, чью схему он не знает, значит угадывать)"
    )]
    UnsupportedJournalSchema { found: SchemaFound, newest_known: u32 },
    /// Файл журнала не читается.
    #[error("не удалось прочитать журнал {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// Строка журнала не разбирается, и это не оборванный хвост файла.
    #[error("строка {line_number} журнала не читается: {message}")]
    MalformedLine { line_number: usize, message: String },
    /// В журнале нет ни одной записи слоя `stabilization`.
    #[error("в журнале нет слоя stabilization: ни одной записи stab_config / stab_input / stab_frame")]
    NoStabilizationLayer,
    /// Для экземпляра нет записи `stab_config`: без настроек повторять нечем.
    #[error("экземпляр {instance}: в журнале нет записи stab_config, настройки неизвестны")]
    MissingConfig { instance: u32 },
    /// Журнал снят стабилизатором другой версии: повтор текущим кодом ничего не доказал бы.
    #[error(
        "журнал от другой версии стабилизатора: экземпляр {instance} снят версией алгоритма {journal}, а этот инструмент собран с версией {current}"
    )]
    AlgorithmVersionMismatch { instance: u32, journal: u32, current: u32 },
    /// Настройки из журнала (или после `--spec-override`) стабилизатор не принимает.
    #[error("экземпляр {instance}: настройки стабилизатора непригодны: {message}")]
    BadConfig { instance: u32, message: String },
    /// Файл `--spec-override` не читается или не объект.
    #[error("--spec-override: {0}")]
    BadOverride(String),
    /// Запрошенного `--instance` в журнале нет.
    #[error("в журнале нет экземпляра стабилизатора {requested}; есть: {available:?}")]
    UnknownInstance { requested: u32, available: Vec<u32> },
    /// Запись `stab_input` не превращается во вход стабилизатора.
    #[error("экземпляр {instance}, кадр {frame_id}: запись stab_input непригодна: {source}")]
    BadInput {
        instance: u32,
        frame_id: u64,
        #[source]
        source: InputBuildError,
    },
    /// Долгая память кадра записана в раскладке, которую этот стабилизатор не читает.
    #[error("экземпляр {instance}, кадр {frame_id}: память стабилизатора из журнала не читается: {message}")]
    BadMemory {
        instance: u32,
        frame_id: u64,
        message: String,
    },
    /// В журнале у экземпляра нет ни одного кадра, поданного в стабилизатор.
    #[error("экземпляр {instance}: ни одного кадра, поданного в стабилизатор (ingest = pushed)")]
    NoPushedFrames { instance: u32 },
    /// Управляющая запись без нужного поля (например, `orientation_live` без ориентации).
    #[error("экземпляр {instance}, перед кадром {before_frame_id}: stab_control {op} без поля orientation")]
    ControlWithoutOrientation {
        instance: u32,
        before_frame_id: u64,
        op: &'static str,
    },
    /// Не удалось записать файл `--frames-out`.
    #[error("не удалось записать {path}: {source}")]
    Output {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

impl ReplayError {
    /// Код выхода процесса для этой ошибки: 3 — неизвестная схема журнала, 2 — всё остальное непригодное.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::UnsupportedJournalSchema { .. } => EXIT_CODE_UNSUPPORTED_SCHEMA,
            _ => EXIT_CODE_UNUSABLE,
        }
    }
}
