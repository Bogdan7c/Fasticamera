//! Стенд «настоящее движение»: сценарий гироскопа с известным поворотом, дырами датчика и наклоном телефона
//! (`scenario`), независимые от продукта ожидания по этому сценарию (поза камеры в нужный момент), и разбор записей
//! стабилизации из файла журнала (`stab_journal`).
//!
//! Зачем. Стенды `video_path_rig` взводят видео без стабилизации, а `FakeMotionSource` без сценария отдаёт нулевой
//! гироскоп. Здесь стабилизатор получает ЗНАЕМОЕ движение через настоящий источник (`MotionRing` 400 Гц), идёт по
//! настоящей GPU-цепочке и пишет настоящий журнал; тест сверяет записанное с независимым расчётом по сценарию.
//! Собираются стенды через `live_orientation_rig::Bench::start_with` и `FakeMotionSource::with_script`.

#![allow(dead_code, reason = "каждый тест берёт своё подмножество помощников")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сигнализирует о провале"
)]

pub mod picture;
pub mod presets;
pub mod run;
pub mod scenario;
pub mod stab_journal;

#[allow(unused_imports, reason = "каждый тест берёт своё подмножество")]
pub use run::{JournalStart, RunPlan, StabOutcome, StabilizationLayer, run};
#[allow(unused_imports, reason = "каждый тест берёт своё подмножество")]
pub use scenario::{DeviceAxis, GyroScenario, MotionTerm};
#[allow(unused_imports, reason = "каждый тест берёт своё подмножество")]
pub use stab_journal::StabRecords;
