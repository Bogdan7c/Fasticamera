//! Чтение буфера кадра процессором для рекордера сцены (`FrameBytesPort`).
//!
//! Рекордер ничего не знает про Android: он зовёт этот порт. На телефоне порт читает буфер камеры через
//! `AHardwareBuffer_lock` ([`CpuFrameRead`](camera_android::CpuFrameRead)); на ПК собирается честный отказ «не
//! поддерживается» (ПК гоняет тесты с подставным портом, а не с этим).

use std::time::Duration;

use raw_frame_stream::RawFrameLease;
use raw_series_recorder::{FrameBytes, FrameBytesPort, FrameReadFailure};

/// Чтение буфера кадра процессором.
pub struct PlatformFrameBytes {
    /// Сколько ждать acquire-fence кадра (из `SceneRecorderConfig::fence_timeout_ms`).
    #[cfg_attr(
        not(target_os = "android"),
        expect(dead_code, reason = "fence ждёт только Android-реализация")
    )]
    fence_timeout: Duration,
}

impl PlatformFrameBytes {
    pub fn new(fence_timeout: Duration) -> Self {
        Self { fence_timeout }
    }
}

#[cfg(target_os = "android")]
impl FrameBytesPort for PlatformFrameBytes {
    fn with_frame_bytes(
        &self,
        lease: &RawFrameLease,
        visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        let fence = lease.acquire_fence().map_err(|error| FrameReadFailure {
            message: format!("fence кадра не скопирован: {error}"),
        })?;
        // Маппинг живёт только в этой функции: он не `Send`, байты наружу не уходят (контракт порта).
        let mapping = camera_android::CpuFrameRead::lock(lease.hardware_buffer(), Some(&fence), self.fence_timeout)
            .map_err(|error| FrameReadFailure {
                message: error.to_string(),
            })?;
        let row_stride_bytes = u32::try_from(mapping.row_stride_bytes()).map_err(|_| FrameReadFailure {
            message: format!("шаг строки {} байт не помещается в u32", mapping.row_stride_bytes()),
        })?;
        visitor(FrameBytes {
            bytes: mapping.bytes(),
            row_stride_bytes,
            width: mapping.width(),
            height: mapping.height(),
        });
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
impl FrameBytesPort for PlatformFrameBytes {
    fn with_frame_bytes(
        &self,
        _lease: &RawFrameLease,
        _visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        Err(FrameReadFailure {
            message: "чтение буфера кадра процессором поддерживается только на Android".to_owned(),
        })
    }
}
