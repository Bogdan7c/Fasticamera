//! Журнал записей стадий для тестов: обёртка над лабораторной стадией, которая на каждой записи кадра заносит в
//! журнал потока, какой буфер стадия читала и какой писала. Так видно, сколько полнокадровых записей плоскостей
//! сделали стадии цепочки и не вставила ли цепочка между ними лишний шаг.
//!
//! Журнал — на поток теста: цепочку записывает тот же поток, тесты идут параллельно в разных потоках.

use std::cell::RefCell;

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use lab_stages::{LabStage, MemoryReset, StageDescriptor, StageId, StageKnobs, StageMemoryState};

/// Одна запись стадии: кто, что читал, что писал (на месте — один и тот же буфер).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageWrite {
    pub stage: StageId,
    pub access: MosaicStageAccess,
    pub read: DescriptorResource,
    pub written: DescriptorResource,
}

thread_local! {
    // Инициализатор уже `const`; clippy 1.97 ложно ругается только для aarch64-linux-android (тот же приём —
    // `fasticamera-app/src/panic_report.rs`). `expect` сам станет ошибкой, когда это починят.
    #[cfg_attr(
        target_os = "android",
        expect(
            clippy::missing_const_for_thread_local,
            reason = "ложное срабатывание clippy 1.97 на aarch64-linux-android: инициализатор уже const"
        )
    )]
    static LEDGER: RefCell<Vec<StageWrite>> = const { RefCell::new(Vec::new()) };
}

/// Забирает журнал потока (и очищает его).
pub fn take_ledger() -> Vec<StageWrite> {
    LEDGER.with(|ledger| std::mem::take(&mut *ledger.borrow_mut()))
}

/// Стадия с журналом.
pub struct Ledgered(pub Box<dyn LabStage>);

impl MosaicStage for Ledgered {
    fn access(&self) -> MosaicStageAccess {
        self.0.access()
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.0.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.0.record(command_buffer, frame)?;
        let write = StageWrite {
            stage: self.0.descriptor().id,
            access: frame.planes.access(),
            read: frame.planes.input().read_write_binding(),
            written: frame.planes.output().read_write_binding(),
        };
        LEDGER.with(|ledger| ledger.borrow_mut().push(write));
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.0.release_slot_after_fence(frame_slot)
    }
}

impl LabStage for Ledgered {
    fn descriptor(&self) -> &'static StageDescriptor {
        self.0.descriptor()
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        self.0.apply_knobs(knobs);
    }

    fn reset_memory(&mut self, reason: MemoryReset) {
        self.0.reset_memory(reason);
    }

    fn memory_state(&self) -> StageMemoryState {
        self.0.memory_state()
    }
}
