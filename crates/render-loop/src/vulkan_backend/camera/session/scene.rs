//! Граница RAW-сцены в сессии камеры (sim-04, E98, E99, FR87): когда и какие сбросы памяти делает рендер.
//!
//! Автомат границы — [`SceneBoundaryTracker`] (только состояние); сами сбросы исполняют владельцы памяти, а здесь их
//! последовательность и связь с кадрами. Память делится по моменту чтения (см. `scene_boundary`):
//!
//! * при ПРИЁМЕ первого кадра сцены в видеошаг — то, что читается при приёме: селектор плана зума и долгая память
//!   стабилизатора (его очередь `look-ahead` держит кадры до сцены, внутри стабилизатора сброс отложен до первого кадра
//!   сцены), плюс владелец сырых отсчётов гироскопа переходит к файлам сцены;
//! * при ОБРАБОТКЕ первого кадра с номером не меньше `S` — то, что читается при выдаче кадра на шаг: шумодав (история и
//!   опора совмещения), AE, расписание замеров. До этого кадры до сцены, вышедшие из очереди, обрабатываются как раньше.
//!
//! Не сбрасывается: белая (`AppliedWhite`, FR86), движок камеры, точка тапа и блокировки, кэш параметров ISP.

use camera_contract::frame_passport::RawFramePassport;
use frame_journal::record::{EventRecord, MemoryOwner, SceneJournalStream, SceneMemoryResetCause};
#[cfg(not(target_os = "android"))]
use shell_contract::material_start::MaterialStart;

use super::CameraSession;
use crate::viewfinder::{
    SceneFrameStamp, SceneMemoryOwner, SceneMemoryStream, SceneOwnerReset, SceneRequestId, VideoProbeCommandOutcome,
    VideoProbeCommandRecord,
};
use crate::vulkan_backend::camera::pipelines::CameraPipelines;
use crate::vulkan_backend::camera::video_path::scene::StabilizerSceneReset;

impl CameraSession {
    /// Команда `SceneBoundary`. Без взведённого видеопути отказ: сцена снимается только в видео, а граница без пути
    /// никогда бы не сработала.
    pub(in crate::vulkan_backend) fn arm_scene_boundary(
        &mut self,
        request: SceneRequestId,
        from_sequence: u64,
    ) -> VideoProbeCommandOutcome {
        if self.video_path.armed().is_none_or(|armed| armed.teardown.is_some()) {
            return VideoProbeCommandOutcome::Rejected {
                reason: "граница сцены: видеопуть не взведён".to_owned(),
            };
        }
        self.scene.arm(request, from_sequence)
    }

    /// Сессия играет записанную сцену: память алгоритмов начинается заново на первом кадре материала, как на телефоне.
    #[cfg(not(target_os = "android"))]
    pub(in crate::vulkan_backend) fn follow_material_start(&mut self, start: MaterialStart) {
        self.scene.follow_material_start(start);
    }

    /// Команда `SceneFinished`: сцена кончилась, сырые отсчёты гироскопа снова пишет журнал.
    pub(in crate::vulkan_backend) fn finish_scene(&mut self, request: SceneRequestId) -> VideoProbeCommandOutcome {
        let outcome = self.scene.finish(request);
        self.sync_gyro_journaling_with_scene();
        // Граница второй камеры принадлежит той же сцене: кончилась сцена — отменена и она.
        if outcome == VideoProbeCommandOutcome::Applied {
            self.dual_cam.cancel_scene_reset();
        }
        outcome
    }

    /// Видеопуть снят: сцена оборвана вместе с ним (состояние стабилизатора и очереди ушло).
    pub(super) fn abandon_scene_with_video_path(&mut self) {
        self.scene.abandon();
        self.dual_cam.cancel_scene_reset();
        self.sync_gyro_journaling_with_scene();
    }

    /// Кто хранит сырые отсчёты гироскопа, сообщается стабилизатору каждый раз перед подачей кадра: пересозданный
    /// стабилизатор не теряет состояние сцены.
    pub(super) fn sync_gyro_journaling_with_scene(&mut self) {
        let journaling = self.scene.gyro_samples_journaling();
        self.video_path.set_gyro_samples_journaling(journaling);
    }

    /// Кадр принят в видеошаг (до подачи стабилизатору). Первый кадр с номером не меньше `S` запускает сбросы приёма.
    pub(super) fn scene_on_frame_received(&mut self, passport: &RawFramePassport) {
        let stamp = stamp_of(passport);
        if self.scene.on_frame_received(stamp).is_some() {
            // Метка первого кадра сцены — граница и для второй камеры: её память сбросится перед первым её кадром не
            // раньше этой метки (номера кадров у потоков свои).
            self.dual_cam.begin_scene_reset(stamp.sensor_timestamp_ns);
            // Селектора могло ещё не быть (кадров не было): он и так начинается с нуля, а владелец в событии есть всё равно.
            let _selector_existed = self.frame_plans.restart_for_scene_start();
            self.scene.record_reset(SceneMemoryOwner::ZoomPlanSelector, stamp);
            if self.video_path.reset_stabilizer_drift_memory() == StabilizerSceneReset::Done {
                self.scene.record_reset(SceneMemoryOwner::StabilizerLongMemory, stamp);
            }
        }
        self.sync_gyro_journaling_with_scene();
    }

    /// Кадр вышел из очереди на шаг (до подготовки ISP): первый обработанный кадр с номером не меньше `S` запускает
    /// сбросы выдачи и закрывает сброс.
    pub(super) fn scene_before_frame_processing(
        &mut self,
        pipelines: &mut CameraPipelines,
        passport: &RawFramePassport,
    ) {
        let stamp = stamp_of(passport);
        if self.scene.on_frame_processed(stamp).is_none() {
            return;
        }
        // Сроки кадров-эталонов считаются от этого же кадра.
        self.reference.note_scene_start(stamp.sensor_timestamp_ns);
        // Шумодав: история, бухгалтерия, опора совмещения и политика (исполнится при подготовке этого же кадра).
        pipelines.note_denoise_scene_start();
        self.scene.record_reset(SceneMemoryOwner::DenoiseHistory, stamp);
        self.scene.record_reset(SceneMemoryOwner::AlignmentReference, stamp);
        // AE рендера (FR87); у вендорского AE памяти рендера нет.
        if let Some(exposure) = self.exposure.as_mut() {
            exposure.begin_scene();
            self.scene.record_reset(SceneMemoryOwner::AutoExposure, stamp);
        }
        self.statistics.restart_for_scene_start();
        self.scene.record_reset(SceneMemoryOwner::MeteringSchedule, stamp);
        let resets = self.scene.complete_reset();
        self.journal_scene_memory_resets(&resets);
    }

    /// События и итоги, завершившиеся после ответа на команду: подключение кодера и сброс памяти сцены.
    pub(in crate::vulkan_backend) fn drain_finished_scene_events(&mut self) -> Vec<VideoProbeCommandRecord> {
        let mut finished = self.scene.drain_finished();
        finished.extend(self.collect_secondary_scene_reset());
        finished
    }

    /// Журнал «чёрного ящика»: `memory_reset` по каждому владельцу (последним в цепочке: наблюдение, решений не меняет).
    pub(super) fn journal_scene_memory_resets(&self, resets: &[SceneOwnerReset]) {
        for reset in resets {
            self.viewfinder.journal().event(EventRecord::memory_reset(
                journal_stream_of(reset.owner.stream()),
                reset.frame.sequence,
                reset.frame.sensor_timestamp_ns,
                journal_owner_of(reset.owner),
                SceneMemoryResetCause::SceneStart,
            ));
        }
    }
}

/// Кадр паспорта как точка на границе сцены.
fn stamp_of(passport: &RawFramePassport) -> SceneFrameStamp {
    SceneFrameStamp {
        sequence: passport.sequence.0,
        sensor_timestamp_ns: passport.sensor_timestamp.as_nanos(),
    }
}

/// Слово владельца в журнале. Список закрытый: новый владелец без слова не соберётся.
fn journal_owner_of(owner: SceneMemoryOwner) -> MemoryOwner {
    match owner {
        SceneMemoryOwner::DenoiseHistory => MemoryOwner::DenoiseHistory,
        SceneMemoryOwner::AlignmentReference => MemoryOwner::AlignmentReference,
        SceneMemoryOwner::StabilizerLongMemory => MemoryOwner::StabilizerLongMemory,
        SceneMemoryOwner::AutoExposure => MemoryOwner::AutoExposure,
        SceneMemoryOwner::MeteringSchedule => MemoryOwner::MeteringSchedule,
        SceneMemoryOwner::ZoomPlanSelector => MemoryOwner::ZoomPlanSelector,
        SceneMemoryOwner::SecondaryWhiteStabilizer => MemoryOwner::SecondaryWhiteStabilizer,
    }
}

/// Поток в журнале: слово журнала у потока памяти одно.
fn journal_stream_of(stream: SceneMemoryStream) -> SceneJournalStream {
    match stream {
        SceneMemoryStream::Main => SceneJournalStream::Main,
        SceneMemoryStream::Secondary => SceneJournalStream::Secondary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_words_are_exactly_the_journal_words_for_every_owner() {
        for owner in SceneMemoryOwner::ALL {
            let journal_word = serde_json::to_value(journal_owner_of(owner)).expect("слово журнала");
            assert_eq!(journal_word, serde_json::json!(owner.manifest_word()), "{owner:?}");
        }
    }
}
