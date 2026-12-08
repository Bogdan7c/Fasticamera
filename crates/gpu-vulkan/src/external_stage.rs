//! Нейтральный контракт внешней вычислительной стадии видеоконвейера (`VA2`).
//!
//! Определяет границу передачи `AHardwareBuffer` и `sync_fd` (`ExternalVideoStage`), не зависящую от
//! конкретной аппаратной реализации (нейросетевой шумодав, боке, внешний DSP/ускоритель). По умолчанию
//! используется [`NoOpExternalStage`], который пропускает кадр без модификации и с нулевыми расходами.

use std::os::fd::OwnedFd;

use thiserror::Error;
use video_contract::{
    ExternalBufferKind, ExternalStageInsertionPoint, ExternalSyncMode, ExternalVideoStageDescriptor, StageId,
    StageIdError,
};

#[cfg(target_os = "android")]
use crate::android::hardware_buffer::HardwareBufferRef;

/// Дескриптор буфера на границе внешней видеостадии.
#[derive(Debug)]
pub enum ExternalBufferHandle {
    /// Ссылка на реальный `AHardwareBuffer` (только Android, `VA2`).
    #[cfg(target_os = "android")]
    HardwareBuffer(HardwareBufferRef),
    /// Нейтральный идентификатор буфера для модульных тестов и заглушек на хосте.
    OpaqueHandle { id: u64 },
}

/// Входной кадр на границе внешней видеостадии (`VA2`).
#[derive(Debug)]
pub struct ExternalStageInput {
    /// Сквозной номер кадра в видеопотоке.
    pub frame_id: u64,
    /// Метка времени сенсора (`CLOCK_MONOTONIC`, нс).
    pub timestamp_ns: i64,
    /// Ширина буфера кадра, пиксели.
    pub width: u32,
    /// Высота буфера кадра, пиксели.
    pub height: u32,
    /// Ожидаемый формат буфера по контракту `VA2`.
    pub buffer_kind: ExternalBufferKind,
    /// Входной буфер кадра.
    pub buffer: ExternalBufferHandle,
    /// Явный `acquire sync_fd` готовности входного буфера со стороны GPU (если поддерживается).
    pub acquire_sync_fd: Option<OwnedFd>,
}

/// Выходной буфер, заменяющий входной кадр после обработки внешней стадией (`VA2`).
#[derive(Debug)]
pub struct ExternalStageOutput {
    /// Заменённый буфер с результатом обработки.
    pub buffer: ExternalBufferHandle,
    /// Явный `release sync_fd` готовности выходного буфера для обратного импорта в Vulkan.
    pub release_sync_fd: Option<OwnedFd>,
}

/// Итог вызова внешней стадии для одного кадра.
#[derive(Debug)]
pub enum ExternalStageOutcome {
    /// Стадия не вмешивалась (нулевой накладной расход, исходный кадр идёт дальше).
    PassThrough,
    /// Стадия вернула новый буфер и (опционально) его `release_sync_fd`.
    Replaced(ExternalStageOutput),
}

/// Ошибка выполнения или настройки внешней стадии (`VA2`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExternalStageError {
    #[error("внешняя стадия {stage_id}: неподдерживаемый формат буфера {actual:?} (ожидался {expected:?})")]
    UnsupportedBufferKind {
        stage_id: String,
        expected: ExternalBufferKind,
        actual: ExternalBufferKind,
    },
    #[error("внешняя стадия {stage_id}: некорректный размер кадра {width}×{height}")]
    InvalidExtent { stage_id: String, width: u32, height: u32 },
    #[error("внешняя стадия {stage_id} завершилась сбоем: {reason}")]
    ExecutionFailed { stage_id: String, reason: String },
}

/// Трейт внешней ускоряемой стадии в видеоконвейере (`VA2`).
pub trait ExternalVideoStage: Send {
    /// Статический паспорт стадии: точка встраивания, форматы входа/выхода и протокол синхронизации.
    fn descriptor(&self) -> &ExternalVideoStageDescriptor;

    /// Обрабатывает один кадр без блокировок со стороны вызывающего потока, используя `sync_fd`.
    fn process_frame(&mut self, input: ExternalStageInput) -> Result<ExternalStageOutcome, ExternalStageError>;
}

/// Нулевая реализация внешней стадии: не трогает кадры и служит проверкой контракта по умолчанию.
#[derive(Debug, Clone)]
pub struct NoOpExternalStage {
    descriptor: ExternalVideoStageDescriptor,
}

impl NoOpExternalStage {
    /// Создаёт `NoOpExternalStage` в указанной точке встраивания с нейтральным `stage_id`.
    pub fn for_insertion_point(
        insertion_point: ExternalStageInsertionPoint,
        buffer_kind: ExternalBufferKind,
    ) -> Result<Self, StageIdError> {
        let suffix = match insertion_point {
            ExternalStageInsertionPoint::PreIspRaw => "pre-isp-raw",
            ExternalStageInsertionPoint::PostIspLinear => "post-isp-linear",
            ExternalStageInsertionPoint::PostIspDisplay => "post-isp-display",
        };
        let stage_id = StageId::try_from(format!("noop-{suffix}"))?;
        Ok(Self {
            descriptor: ExternalVideoStageDescriptor {
                stage_id,
                insertion_point,
                input_buffer: buffer_kind,
                output_buffer: buffer_kind,
                sync_mode: ExternalSyncMode::ImportExportSyncFd,
            },
        })
    }
}

impl ExternalVideoStage for NoOpExternalStage {
    fn descriptor(&self) -> &ExternalVideoStageDescriptor {
        &self.descriptor
    }

    fn process_frame(&mut self, input: ExternalStageInput) -> Result<ExternalStageOutcome, ExternalStageError> {
        if input.buffer_kind != self.descriptor.input_buffer {
            return Err(ExternalStageError::UnsupportedBufferKind {
                stage_id: self.descriptor.stage_id.as_str().to_owned(),
                expected: self.descriptor.input_buffer,
                actual: input.buffer_kind,
            });
        }
        if input.width == 0 || input.height == 0 {
            return Err(ExternalStageError::InvalidExtent {
                stage_id: self.descriptor.stage_id.as_str().to_owned(),
                width: input.width,
                height: input.height,
            });
        }
        Ok(ExternalStageOutcome::PassThrough)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]
    use std::os::unix::net::UnixStream;

    use super::*;

    struct ReplacingFakeStage {
        descriptor: ExternalVideoStageDescriptor,
        seen_frames: Vec<u64>,
        fail_on_frame: Option<u64>,
    }

    impl ExternalVideoStage for ReplacingFakeStage {
        fn descriptor(&self) -> &ExternalVideoStageDescriptor {
            &self.descriptor
        }

        fn process_frame(&mut self, input: ExternalStageInput) -> Result<ExternalStageOutcome, ExternalStageError> {
            self.seen_frames.push(input.frame_id);
            if self.fail_on_frame == Some(input.frame_id) {
                return Err(ExternalStageError::ExecutionFailed {
                    stage_id: self.descriptor.stage_id.as_str().to_owned(),
                    reason: "injected failure".to_owned(),
                });
            }
            let (_tx, rx) = UnixStream::pair().expect("UnixStream::pair for test sync_fd");
            let release_fd: OwnedFd = rx.into();
            Ok(ExternalStageOutcome::Replaced(ExternalStageOutput {
                buffer: ExternalBufferHandle::OpaqueHandle {
                    id: 1000 + input.frame_id,
                },
                release_sync_fd: Some(release_fd),
            }))
        }
    }

    #[test]
    fn noop_external_stage_passes_through_and_validates_contract() {
        let mut stage = NoOpExternalStage::for_insertion_point(
            ExternalStageInsertionPoint::PostIspDisplay,
            ExternalBufferKind::AhbDisplayRgba10,
        )
        .unwrap();
        assert_eq!(
            stage.descriptor().insertion_point,
            ExternalStageInsertionPoint::PostIspDisplay
        );
        assert_eq!(stage.descriptor().sync_mode, ExternalSyncMode::ImportExportSyncFd);

        let (_tx, rx) = UnixStream::pair().expect("UnixStream::pair");
        let outcome = stage
            .process_frame(ExternalStageInput {
                frame_id: 7,
                timestamp_ns: 123_456,
                width: 3840,
                height: 2160,
                buffer_kind: ExternalBufferKind::AhbDisplayRgba10,
                buffer: ExternalBufferHandle::OpaqueHandle { id: 42 },
                acquire_sync_fd: Some(rx.into()),
            })
            .unwrap();
        assert!(matches!(outcome, ExternalStageOutcome::PassThrough));

        let bad_kind = stage
            .process_frame(ExternalStageInput {
                frame_id: 8,
                timestamp_ns: 123_999,
                width: 3840,
                height: 2160,
                buffer_kind: ExternalBufferKind::AhbRawBuffer,
                buffer: ExternalBufferHandle::OpaqueHandle { id: 43 },
                acquire_sync_fd: None,
            })
            .unwrap_err();
        assert!(matches!(bad_kind, ExternalStageError::UnsupportedBufferKind { .. }));
    }

    #[test]
    fn custom_external_stage_replaces_buffer_with_sync_fd_and_reports_errors() {
        let mut stage = ReplacingFakeStage {
            descriptor: ExternalVideoStageDescriptor {
                stage_id: StageId::try_from("test-stage-v1".to_owned()).unwrap(),
                insertion_point: ExternalStageInsertionPoint::PreIspRaw,
                input_buffer: ExternalBufferKind::AhbRawBuffer,
                output_buffer: ExternalBufferKind::AhbLinearRgba16f,
                sync_mode: ExternalSyncMode::ImportExportSyncFd,
            },
            seen_frames: Vec::new(),
            fail_on_frame: Some(2),
        };

        let out = stage
            .process_frame(ExternalStageInput {
                frame_id: 1,
                timestamp_ns: 1_000,
                width: 4096,
                height: 3072,
                buffer_kind: ExternalBufferKind::AhbRawBuffer,
                buffer: ExternalBufferHandle::OpaqueHandle { id: 1 },
                acquire_sync_fd: None,
            })
            .unwrap();
        match out {
            ExternalStageOutcome::Replaced(replaced) => {
                assert!(replaced.release_sync_fd.is_some());
                assert!(matches!(
                    replaced.buffer,
                    ExternalBufferHandle::OpaqueHandle { id: 1001 }
                ));
            }
            ExternalStageOutcome::PassThrough => panic!("expected Replaced output"),
        }

        let err = stage
            .process_frame(ExternalStageInput {
                frame_id: 2,
                timestamp_ns: 2_000,
                width: 4096,
                height: 3072,
                buffer_kind: ExternalBufferKind::AhbRawBuffer,
                buffer: ExternalBufferHandle::OpaqueHandle { id: 2 },
                acquire_sync_fd: None,
            })
            .unwrap_err();
        assert!(matches!(err, ExternalStageError::ExecutionFailed { .. }));
        assert_eq!(stage.seen_frames, vec![1, 2]);
    }
}
