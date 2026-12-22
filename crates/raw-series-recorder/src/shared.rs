//! Общее состояние потоков рекордера сцены: то, что нужно и стадии A, и стадии B, и ручке приложения.

use std::sync::Arc;

use camera_contract::raw_metadata::CameraDescriptionSource;
use frame_journal::JournalSink;
use shell_contract::time_source::SharedTimeSource;

use crate::config::SceneRecorderConfig;
use crate::end_latch::EndLatch;
use crate::gate::SceneGate;
use crate::status::SharedStatus;

/// Общие части сцены. Каждая часть владеет своим инвариантом; здесь они лишь связаны в один комплект.
pub(crate) struct SceneShared {
    pub(crate) gate: Arc<SceneGate>,
    pub(crate) latch: Arc<EndLatch>,
    pub(crate) status: Arc<SharedStatus>,
    pub(crate) journal: JournalSink,
    pub(crate) config: SceneRecorderConfig,
    /// Часы сроков тишины и возврата потока.
    pub(crate) time: SharedTimeSource,
    /// Источник полного описания камеры: нужен, когда посреди сцены поток переходит на новую камеру.
    pub(crate) descriptions: Arc<dyn CameraDescriptionSource>,
}
