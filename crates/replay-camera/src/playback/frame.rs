//! Кадр производителя проигрывателя и полный ответ камеры из сцены.

use std::sync::Arc;

use camera_contract::raw_metadata::{FullCaptureResult, FullCaptureResultHandle};
use raw_frame_stream::{ProducerFrame, ReleaseFences};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

use super::pool::PooledBuffer;
use super::reaper::Reaper;

/// Кадр, отданный потоку кадров: буфер пула и тот, кто дождётся его освобождения.
pub(super) struct ReplayFrame {
    buffer: PooledBuffer,
    reaper: Reaper,
}

impl ReplayFrame {
    pub(super) fn new(buffer: PooledBuffer, reaper: Reaper) -> Self {
        Self { buffer, reaper }
    }
}

// SAFETY: указатель принадлежит `FrameBuffer` внутри `buffer`; буфер жив, пока жив `ReplayFrame`, и в пул он
// попадает только из `return_to_producer` (после fence-ов) или сброса кадра, а не раньше. Утёкший кадр
// (`Box::leak`) держит и буфер.
unsafe impl ProducerFrame for ReplayFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        self.buffer.handle()
    }

    fn return_to_producer(self: Box<Self>, release: ReleaseFences) {
        let fences = release
            .into_vec()
            .into_iter()
            .filter_map(shell_contract::sync_fence::GpuReleaseFence::into_owned_fd)
            .collect();
        let Self { buffer, reaper } = *self;
        reaper.retire(buffer, fences);
    }
}

/// Полный ответ камеры, уже прочитанный из сцены и проверенный по сумме.
struct RecordedFullResult(Vec<u8>);

impl FullCaptureResult for RecordedFullResult {
    fn write_blob(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

pub(super) fn full_result_handle(blob: Vec<u8>) -> FullCaptureResultHandle {
    Arc::new(RecordedFullResult(blob))
}
