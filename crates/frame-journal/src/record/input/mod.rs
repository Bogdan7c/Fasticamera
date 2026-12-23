//! Записи-входы журнала (sim-05): перечень входов, привязка к кадру, новые виды записей схемы 3.

mod anchor;
mod kind;
mod raw_json;
mod read_model;
mod records;

pub use anchor::{FrameAnchor, InputCause};
pub use kind::{InputClass, InputKind, InputWireName, LossPlaceField};
pub use raw_json::{InvalidJsonPayload, RawJsonPayload};
pub use read_model::{
    CameraFrameInput, ExposureBiasInput, ExposureTrackingPauseInput, InputAction, InputContext, LensIntentInput,
    LookRecipeInput, ManualExposureInput, MeteringPointInput, NoFields, QueueOverflowInput, RecordBoundary,
    SettingChangeInput, SettingsChangeInput, SettingsStateInput, ThermalChangedInput, TorchInput, WhiteAdjustInput,
    WhiteFollowInput, WhiteFollowPauseInput, WhiteHeldInput, WhiteManualInput, WhiteTakeInput,
};
pub use records::{
    AnchoredAction, LookRecipeRecord, SensorConsumer, SensorDeliveryRecord, SensorWindow, SettingChangeEntry,
    SettingsChangeRecord, SettingsStateRecord,
};
