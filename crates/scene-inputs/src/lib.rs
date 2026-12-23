//! Читатель входов RAW-сцены для порта камеры на ПК (план flight-recorder, сессия sim-05, E92, E141).
//!
//! # Зачем
//! Порт играет сцену с телефона и обязан считать сам (FR50): ему можно давать только входы — то, что пришло в
//! приложение снаружи (железо, датчики, окружение, человек), — и никогда решения нынешних алгоритмов. [`SceneInputs`]
//! открывает каталог сцены и отдаёт:
//! * кадры сцены с паспортами и ответами камеры, доступ к кадру по номеру и метке;
//! * датчики и звук;
//! * части конфигурации и описания камер с ответом, сверена ли сумма печатью (E81);
//! * короткие факты ([`SceneBrief`]);
//! * записи-входы журнала в виде явного состояния ([`JournalInputsState`]) и их место среди кадров
//!   ([`SceneInputs::placed_inputs`]).
//!
//! # Чего не отдаёт
//! Читателя формата сцены, пути к журналу, описи памяти алгоритмов, счётчиков рекордера и записей решений. Граница
//! закреплена правилами `scene-inputs-*` в `scripts/crate-boundaries.toml`: разборщики решений журнала из этого crate
//! недостижимы.

mod brief;
mod input_view;
mod journal_state;
mod outline;
mod phone_tempo;
mod placement;
pub mod report;
mod scene_inputs;
mod screen_color;

pub use brief::{FramePhase, SceneBrief, SceneClosure, WarmUpBoundary};
pub use input_view::{FrameKeySource, cause_of, is_human_action, kind_label};
pub use journal_state::{AvailableInputs, JournalAbsence, JournalInputsState, JournalProblem};
pub use outline::{SceneOutline, SceneOutlineRun};
pub use phone_tempo::{PhoneAnswer, PhoneTempoInputs};
pub use placement::{FrameLocation, InputPlacement, PlacedInput, SequenceCheck};
pub use scene_inputs::{PlacementError, SceneInputs};
pub use screen_color::{SceneScreenColor, ScreenColorSpace};

/// Словарь сцены, который встречается в сигнатурах этого crate: чтобы порту не тянуть формат сцены ради имён типов.
pub use raw_series::scene::{
    CameraDescriptionText, ConfigPart, ConfigText, FrameQuery, SceneCompletion, SceneEnding, SceneFrame, SceneItem,
    SceneReadError, SceneStream, SealCheck, SensorKind,
};
pub use raw_series::{EnvironmentFacts, RecordingEnvironment};
