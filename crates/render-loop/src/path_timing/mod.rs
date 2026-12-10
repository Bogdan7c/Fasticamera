//! Постоянный измеритель видеопути (сессия video 11a): где теряется время кадра 4K60.
//!
//! Модуль владеет агрегатами и типами статуса; сами замеры делают владельцы состояния (поток рендера, сессия
//! показа, сессия камеры, кодер) через методы-намерения регистраторов. Принципы: только агрегаты за «окно
//! замера» (никаких записей на кадр), запись за O(1) без выделений и замков, сводки — при опросе диагностики.
//!
//! * [`attach`] — замер подключения кодера (части на потоке рендера и на служебном потоке);
//! * [`histogram`] — гистограмма длительностей и распределение малых целых;
//! * [`status`] — публичные типы раздела `RenderStatus::video_path_timing`;
//! * [`route`] — маршруты кадра файла (прямая запись или через картинку цепочки) и их счётчики;
//! * [`recorder`] — регистратор стороны бэкенда ([`PathTimingRecorder`]);
//! * [`loop_timing`] — замеры круга потока ([`LoopTiming`]) и команда окна ([`TimingCommand`]).

mod attach;
mod histogram;
mod loop_timing;
mod recorder;
mod route;
mod status;

pub use attach::{EncoderAttachTiming, EncoderTargetBuildStages};
pub use histogram::{
    BUCKET_COUNT, BUCKET_WIDTH, COARSE_BUCKET_COUNT, COARSE_BUCKET_WIDTH, CountDistribution, DurationHistogram,
    DurationStats, RANGE_END,
};
pub use loop_timing::TimingCommand;
pub(crate) use loop_timing::{LoopStage, LoopTiming};
pub use recorder::{DisplayFrameStage, DisplayGpuStage, EncoderAcquireOutcome, PathTimingRecorder, StepGpuSample};
pub use route::{EncoderRouteCounters, StepRoute, ThroughChainReason};
pub use status::{
    AppliedPreviewScale, BackendPathTiming, DisplayFrameCpuTiming, DisplayFrameGpuTiming, EncoderDirectWriteBlocker,
    EncoderDirectWriteFacts, EncoderSurfaceFacts, EncoderTiming, GpuWakeMode, LongestIterationTiming, LoopCpuTiming,
    MeasurementWindowStatus, VideoPathDistributions, VideoPathSwitchesStatus, VideoPathTiming, VideoStepCpuTiming,
    VideoStepGpuTiming, WakeReason, WakeReasonCounts,
};
