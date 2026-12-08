//! Исполнитель и диагностика внешних ускоряемых стадий видеоконвейера (`VA2`).
//!
//! Держит слоты по точкам встраивания [`ExternalStageInsertionPoint`] (`PreIspRaw`, `PostIspLinear`,
//! `PostIspDisplay`). При отсутствии стадии (`None`) проход не имеет накладных расходов; при сбое
//! внешней стадии ошибка фиксируется в [`ExternalStageDiagnostics`] и изолируется (откат к
//! [`ExternalStageOutcome::PassThrough`] без падения потока рендера).

use gpu_vulkan::external_stage::{ExternalStageError, ExternalStageInput, ExternalStageOutcome, ExternalVideoStage};
use video_contract::ExternalStageInsertionPoint;

/// Сводная диагностика вызовов внешних стадий `VA2`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct ExternalStageDiagnostics {
    /// Сколько раз исполнялся подключённый слот внешней стадии.
    pub invocations_total: u64,
    /// Сколько кадров были заменены выходом внешней стадии (`Replaced`).
    pub replaced_total: u64,
    /// Сколько кадров прошли без модификации (`PassThrough` от подключённой стадии).
    pub pass_through_total: u64,
    /// Сколько сбоев внешней стадии было перехвачено и изолировано.
    pub errors_total: u64,
    /// Текст последней перехваченной ошибки внешней стадии.
    pub last_error: Option<String>,
}

/// Владелец слотов [`ExternalVideoStage`] в видеоконвейере `render-loop`.
#[derive(Default)]
pub(in crate::vulkan_backend::camera) struct ExternalStageExecutor {
    pre_isp_raw: Option<Box<dyn ExternalVideoStage>>,
    post_isp_linear: Option<Box<dyn ExternalVideoStage>>,
    post_isp_display: Option<Box<dyn ExternalVideoStage>>,
    diagnostics: ExternalStageDiagnostics,
}

#[allow(dead_code)]
impl ExternalStageExecutor {
    /// Подключает внешнюю стадию в слот, заявленный в её дескрипторе.
    pub(in crate::vulkan_backend::camera) fn register_stage(
        &mut self,
        stage: Box<dyn ExternalVideoStage>,
    ) -> Result<(), ExternalStageError> {
        let insertion_point = stage.descriptor().insertion_point;
        *self.slot_mut(insertion_point) = Some(stage);
        Ok(())
    }

    /// Очищает указанный слот внешней стадии.
    pub(in crate::vulkan_backend::camera) fn clear_slot(&mut self, insertion_point: ExternalStageInsertionPoint) {
        *self.slot_mut(insertion_point) = None;
    }

    /// Проверяет, подключена ли внешняя стадия в указанной точке.
    pub(in crate::vulkan_backend::camera) fn has_stage(&self, insertion_point: ExternalStageInsertionPoint) -> bool {
        self.slot(insertion_point).is_some()
    }

    /// Запускает подключённую стадию для одного кадра.
    ///
    /// Если слот пуст, сразу возвращает [`ExternalStageOutcome::PassThrough`] без записи в диагностику.
    /// Если подключённая стадия вернула ошибку, фиксирует её в [`Self::diagnostics`] и изолирует
    /// сбой, возвращая `PassThrough`, чтобы основной видеопоток не прервался.
    pub(in crate::vulkan_backend::camera) fn run_slot(
        &mut self,
        insertion_point: ExternalStageInsertionPoint,
        input: ExternalStageInput,
    ) -> ExternalStageOutcome {
        let slot = match insertion_point {
            ExternalStageInsertionPoint::PreIspRaw => &mut self.pre_isp_raw,
            ExternalStageInsertionPoint::PostIspLinear => &mut self.post_isp_linear,
            ExternalStageInsertionPoint::PostIspDisplay => &mut self.post_isp_display,
        };
        let Some(stage) = slot.as_deref_mut() else {
            return ExternalStageOutcome::PassThrough;
        };
        self.diagnostics.invocations_total = self.diagnostics.invocations_total.saturating_add(1);
        match stage.process_frame(input) {
            Ok(ExternalStageOutcome::PassThrough) => {
                self.diagnostics.pass_through_total = self.diagnostics.pass_through_total.saturating_add(1);
                ExternalStageOutcome::PassThrough
            }
            Ok(ExternalStageOutcome::Replaced(output)) => {
                self.diagnostics.replaced_total = self.diagnostics.replaced_total.saturating_add(1);
                ExternalStageOutcome::Replaced(output)
            }
            Err(err) => {
                self.diagnostics.errors_total = self.diagnostics.errors_total.saturating_add(1);
                self.diagnostics.last_error = Some(err.to_string());
                ExternalStageOutcome::PassThrough
            }
        }
    }

    /// Текущая диагностика вызовов и ошибок внешних стадий.
    pub(in crate::vulkan_backend::camera) fn diagnostics(&self) -> &ExternalStageDiagnostics {
        &self.diagnostics
    }

    fn slot(&self, insertion_point: ExternalStageInsertionPoint) -> Option<&dyn ExternalVideoStage> {
        match insertion_point {
            ExternalStageInsertionPoint::PreIspRaw => self.pre_isp_raw.as_deref(),
            ExternalStageInsertionPoint::PostIspLinear => self.post_isp_linear.as_deref(),
            ExternalStageInsertionPoint::PostIspDisplay => self.post_isp_display.as_deref(),
        }
    }

    fn slot_mut(&mut self, insertion_point: ExternalStageInsertionPoint) -> &mut Option<Box<dyn ExternalVideoStage>> {
        match insertion_point {
            ExternalStageInsertionPoint::PreIspRaw => &mut self.pre_isp_raw,
            ExternalStageInsertionPoint::PostIspLinear => &mut self.post_isp_linear,
            ExternalStageInsertionPoint::PostIspDisplay => &mut self.post_isp_display,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use gpu_vulkan::external_stage::{ExternalBufferHandle, ExternalStageOutput, NoOpExternalStage};
    use video_contract::{ExternalBufferKind, ExternalSyncMode, ExternalVideoStageDescriptor, StageId};

    use super::*;

    struct FakeReplacingStage {
        descriptor: ExternalVideoStageDescriptor,
        fail_next: bool,
    }

    impl ExternalVideoStage for FakeReplacingStage {
        fn descriptor(&self) -> &ExternalVideoStageDescriptor {
            &self.descriptor
        }

        fn process_frame(&mut self, input: ExternalStageInput) -> Result<ExternalStageOutcome, ExternalStageError> {
            if self.fail_next {
                return Err(ExternalStageError::ExecutionFailed {
                    stage_id: self.descriptor.stage_id.as_str().to_owned(),
                    reason: "simulated stage crash".to_owned(),
                });
            }
            let (_tx, rx) = UnixStream::pair().expect("UnixStream::pair");
            let fd: OwnedFd = rx.into();
            Ok(ExternalStageOutcome::Replaced(ExternalStageOutput {
                buffer: ExternalBufferHandle::OpaqueHandle {
                    id: input.frame_id + 50,
                },
                release_sync_fd: Some(fd),
            }))
        }
    }

    fn sample_input(frame_id: u64, kind: ExternalBufferKind) -> ExternalStageInput {
        ExternalStageInput {
            frame_id,
            timestamp_ns: (frame_id as i64) * 16_666_667,
            width: 3840,
            height: 2160,
            buffer_kind: kind,
            buffer: ExternalBufferHandle::OpaqueHandle { id: frame_id },
            acquire_sync_fd: None,
        }
    }

    #[test]
    fn empty_slots_are_zero_cost_passthrough() {
        let mut exec = ExternalStageExecutor::default();
        assert!(!exec.has_stage(ExternalStageInsertionPoint::PreIspRaw));
        let out = exec.run_slot(
            ExternalStageInsertionPoint::PreIspRaw,
            sample_input(1, ExternalBufferKind::AhbRawBuffer),
        );
        assert!(matches!(out, ExternalStageOutcome::PassThrough));
        assert_eq!(exec.diagnostics(), &ExternalStageDiagnostics::default());
    }

    #[test]
    fn registers_runs_replaces_and_isolates_stage_errors() {
        let mut exec = ExternalStageExecutor::default();
        exec.register_stage(Box::new(
            NoOpExternalStage::for_insertion_point(
                ExternalStageInsertionPoint::PostIspDisplay,
                ExternalBufferKind::AhbDisplayRgba10,
            )
            .unwrap(),
        ))
        .unwrap();
        exec.register_stage(Box::new(FakeReplacingStage {
            descriptor: ExternalVideoStageDescriptor {
                stage_id: StageId::try_from("fake-pre-isp".to_owned()).unwrap(),
                insertion_point: ExternalStageInsertionPoint::PreIspRaw,
                input_buffer: ExternalBufferKind::AhbRawBuffer,
                output_buffer: ExternalBufferKind::AhbRawBuffer,
                sync_mode: ExternalSyncMode::ImportExportSyncFd,
            },
            fail_next: false,
        }))
        .unwrap();

        assert!(exec.has_stage(ExternalStageInsertionPoint::PreIspRaw));
        assert!(exec.has_stage(ExternalStageInsertionPoint::PostIspDisplay));
        assert!(!exec.has_stage(ExternalStageInsertionPoint::PostIspLinear));

        // PreIspRaw -> Replaced
        let pre_out = exec.run_slot(
            ExternalStageInsertionPoint::PreIspRaw,
            sample_input(1, ExternalBufferKind::AhbRawBuffer),
        );
        assert!(matches!(
            pre_out,
            ExternalStageOutcome::Replaced(ExternalStageOutput {
                buffer: ExternalBufferHandle::OpaqueHandle { id: 51 },
                release_sync_fd: Some(_),
            })
        ));

        // PostIspDisplay -> PassThrough
        let post_out = exec.run_slot(
            ExternalStageInsertionPoint::PostIspDisplay,
            sample_input(1, ExternalBufferKind::AhbDisplayRgba10),
        );
        assert!(matches!(post_out, ExternalStageOutcome::PassThrough));

        // Инъекция ошибки в PostIspDisplay (неверный формат входа) изолируется и падает в PassThrough.
        let err_out = exec.run_slot(
            ExternalStageInsertionPoint::PostIspDisplay,
            sample_input(2, ExternalBufferKind::AhbRawBuffer),
        );
        assert!(matches!(err_out, ExternalStageOutcome::PassThrough));
        assert_eq!(exec.diagnostics().invocations_total, 3);
        assert_eq!(exec.diagnostics().replaced_total, 1);
        assert_eq!(exec.diagnostics().pass_through_total, 1);
        assert_eq!(exec.diagnostics().errors_total, 1);
        assert!(exec.diagnostics().last_error.is_some());

        exec.clear_slot(ExternalStageInsertionPoint::PreIspRaw);
        assert!(!exec.has_stage(ExternalStageInsertionPoint::PreIspRaw));
    }
}
