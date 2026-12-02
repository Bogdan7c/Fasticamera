//! Работы цепочки V4 (`HeadroomV4Tuned`): кандидаты демозаика, `LogShaperLut`, уровни `Cell2x2`, слитый
//! выход `FusedDirect`, а также связка с пространственной стадией над мозаикой (`denoise` 07, вилка DN6).
//!
//! Дочерний модуль исполнителя: читает картинку 10-бит RGBA (`HeadroomSaturation::output_pixels`), при наличии
//! пространственной стадии в шве прогоняет серию кадров и воспроизводит детерминированный хвост для дайджеста, а
//! также отчитывает память GPU (`HeadroomSaturation::gpu_memory`).

use isp_vulkan::saturation::{BenchFrames, DigestRecipe};

use super::*;
use crate::saturation_bench::headroom_tuning::HeadroomExperiment;

/// Замер цепочки V4 по опыту [`HeadroomExperiment`] с чтением памяти GPU и выходной картинки.
struct HeadroomTunedWork {
    work: HeadroomSaturation,
    /// Для строки со стадией в шве перед дайджестом воспроизводится хвост серии.
    has_sequence_stage: bool,
}

impl BenchWork for HeadroomTunedWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut self.work
    }

    fn slots(&self) -> usize {
        self.work.slots()
    }

    fn pass_times(&self) -> PassTimeSummary {
        self.work.pass_times()
    }

    fn take_failure(&mut self) -> Option<String> {
        failure_text(self.work.take_failure())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.has_sequence_stage {
            self.work
                .replay_for_digest_blocking()
                .map_err(|error| error.to_string())
        } else {
            Ok(())
        }
    }

    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.work.output_digest().map_err(|error| error.to_string())
    }

    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        self.work.output_pixels().map(Some).map_err(|error| error.to_string())
    }

    fn digest_note(&self) -> Option<String> {
        let frames = self.work.digest_frames();
        (frames > 0).then(|| format!("digest_after_reset_frames={frames}"))
    }

    fn extras(&self) -> WorkloadExtras {
        WorkloadExtras {
            gpu_memory: Some(self.work.gpu_memory()),
            ..WorkloadExtras::default()
        }
    }
}

impl GpuWorkloadExecutor {
    /// Собирает работу `HeadroomV4Tuned`: задаёт размер кадра (`4096×2304` или `4096×3072`), раскладывает настройки
    /// демозаика/уровней/LUT/слияния через `headroom_variant::apply` и при `spatial_stage` вставляет стадию в шов.
    pub(super) fn build_tuned_headroom(
        &self,
        experiment: HeadroomExperiment,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let mut config = HeadroomSaturationConfig {
            frame_size: headroom_variant::frame_size_for(experiment.frame_size),
            ..HeadroomSaturationConfig::default()
        };
        config.headroom.frame_slots = self.slots();
        scene.apply_to(&mut config.content);
        headroom_variant::apply(experiment, &mut config.headroom);
        let params = self.inputs.params(PipelineKind::Quality)?;

        if let Some(stage_id) = experiment.spatial_stage {
            // Со стадией в шве нужна та же серия со сдвигом и сброс перед чтением отпечатка, что и в `staged_work`.
            config.frames = BenchFrames::Sequence(staged_work::stage_sequence(scene));
            config.digest = DigestRecipe::DEFAULT_TAIL;
            let hosted = self.create_stage(stage_id, config.frame_size.width, config.frame_size.height)?;
            let work = HeadroomSaturation::new_synthetic_with_stage(&self.context, config, params, hosted)?;
            Ok(Box::new(HeadroomTunedWork {
                work,
                has_sequence_stage: true,
            }))
        } else {
            let work = HeadroomSaturation::new_synthetic(&self.context, config, params)?;
            Ok(Box::new(HeadroomTunedWork {
                work,
                has_sequence_stage: false,
            }))
        }
    }
}
