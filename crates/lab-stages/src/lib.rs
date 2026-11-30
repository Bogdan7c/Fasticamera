//! Стадии стенда алгоритмов (план `denoise`, сессия 02): шов, в который встают шумодав и будущие алгоритмы
//! плана `computational-photo`.
//!
//! # Что здесь
//! * [`StageDescriptor`] и [`KnobSpec`] — стадия описывает себя: имя, подписи, ручки (диапазон, единица, шкала,
//!   умолчание), входы. По описанию окно стенда строит панель ручек.
//! * [`LabStage`] — стадия над мозаикой (`isp_vulkan::quality::MosaicStage`) плюс приём ручек и сброс памяти.
//! * [`StageRegistry`] — какие стадии есть; новая стадия = файл в `stages/` и строка в [`BUILTIN_STAGES`].
//! * [`SettingsSet`] — набор настроек в JSON (та же схема, что читает продукт: DN15).
//! * [`StageChain`] — включённые стадии одного набора по порядку, поданные в цепочку V4 одним швом.
//!
//! # Чего здесь нет
//! Окна, проигрывания и показа: это `tools/isp-lab` вне workspace. Математики ISP: её дают `isp-vulkan` и
//! `isp-model`. Шейдер стадии живёт здесь, чтобы его же взял стенд насыщения на телефоне.

pub mod chain;
mod chain_route;
pub mod descriptor;
pub mod knob;
pub mod registry;
pub mod settings;
mod shaders;
pub mod stage;
pub mod stages;

pub use chain::StageChain;
pub use descriptor::{StageDescriptor, StageId, StageInput};
pub use knob::{KnobId, KnobScale, KnobSpec, KnobSpecError, KnobUnit, KnobValue, KnobValueError};
pub use registry::{BUILTIN_STAGES, RegistryError, StageCreateError, StageFactory, StageRegistry};
pub use settings::{
    SETTINGS_FORMAT, SETTINGS_VERSION, SettingDifference, SettingsError, SettingsSet, StageActivity, StageSettings,
};
pub use stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};
