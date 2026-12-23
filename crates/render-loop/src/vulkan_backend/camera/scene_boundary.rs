//! Автомат границы RAW-сцены в сессии показа камеры (sim-04, решения E98, E99): чистая логика без GPU.
//!
//! # Владелец и инварианты
//! Автомат один на сессию камеры и владеет только СОСТОЯНИЕМ границы: взведена ли она, дошёл ли до рендера кадр `S`,
//! сделан ли сброс, идёт ли сцена. Сами сбросы памяти делают их владельцы (шумодав, стабилизатор, AE, селектор плана
//! зума), сессия лишь зовёт их, когда автомат говорит «пора» (`session/scene.rs`).
//!
//! 1. Сброс срабатывает ровно один раз на границу: перед первым кадром с номером не меньше `S`.
//! 2. «Принят» — это приём кадра в видеошаг (вход в очередь `look-ahead` стабилизатора), «обработан» — выдача кадра из
//!    очереди на шаг (подготовка ISP и шумодава). Память делится по этим двум моментам, потому что одни алгоритмы читают
//!    её при приёме, а другие при выдаче, и кадры до сцены, стоящие в очереди, не должны получить сброс раньше срока.
//! 3. Граница опаздывает ([`SceneBoundaryTracker::arm`] → `AlreadyPast`), если рендер уже принял кадр с номером не
//!    меньше `S`; тогда ничего не взводится.
//! 4. От приёма первого кадра сцены до `SceneFinished` сырые отсчёты гироскопа лежат в файлах сцены, а не в журнале (E80).

use shell_contract::material_start::MaterialStart;

use crate::viewfinder::{
    SceneFrameStamp, SceneMemoryOwner, SceneMemoryResetEvent, SceneOwnerReset, SceneRequestId, SceneStateMismatch,
    VideoProbeCommandKind, VideoProbeCommandOutcome, VideoProbeCommandRecord,
};
use crate::vulkan_backend::camera::video_stabilization::GyroSamplesJournaling;

/// Номер запроса границы, которую взвёл не человек, а проигрыватель записанной сцены: приложение выдаёт номера с
/// начала и до этого не доходит.
const REPLAYED_SCENE: SceneRequestId = SceneRequestId(u64::MAX);

/// Где граница сейчас.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScenePhase {
    /// Границы нет.
    Idle,
    /// Граница взведена, ни один кадр с номером не меньше `from_sequence` ещё не принят.
    Armed {
        request: SceneRequestId,
        from_sequence: u64,
    },
    /// Первый кадр сцены принят, сбросы приёма сделаны; ждём выдачи кадра с номером не меньше `from_sequence`.
    Received {
        request: SceneRequestId,
        from_sequence: u64,
        frame: SceneFrameStamp,
        resets: Vec<SceneOwnerReset>,
    },
    /// Оба сброса сделаны, сцена идёт до `SceneFinished`.
    Running {
        request: SceneRequestId,
        /// Номер первого принятого кадра сцены: кадры раньше него — до сцены.
        first_frame_sequence: u64,
    },
}

/// Автомат границы сцены одной сессии камеры.
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct SceneBoundaryTracker {
    phase: ScenePhase,
    /// Номер последнего кадра, принятого рендером в видеошаг (`None` — ни одного).
    last_received_sequence: Option<u64>,
    /// События, ещё не забранные потоком рендера (каждое выдаётся один раз).
    finished: Vec<VideoProbeCommandRecord>,
    /// Только повтор на ПК: где у проигрывателя начинается материал. Граница на нём взводится сама.
    material_start: Option<MaterialStart>,
}

impl Default for SceneBoundaryTracker {
    fn default() -> Self {
        Self {
            phase: ScenePhase::Idle,
            last_received_sequence: None,
            finished: Vec::new(),
            material_start: None,
        }
    }
}

impl SceneBoundaryTracker {
    /// Команда `SceneBoundary`: взводит границу или отвечает, почему нет. Вторая граница до срабатывания первой её
    /// заменяет (приложение, выбравшее новый номер, о прежней уже не думает).
    pub(in crate::vulkan_backend::camera) fn arm(
        &mut self,
        request: SceneRequestId,
        from_sequence: u64,
    ) -> VideoProbeCommandOutcome {
        // Сцену, начатую повтором, заменяет любой запрос приложения: файлов она не пишет.
        if let Some(running) = self.running_request().filter(|running| *running != REPLAYED_SCENE) {
            return VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::SceneAlreadyRunning { running });
        }
        if let Some(last_processed) = self.last_received_sequence
            && last_processed >= from_sequence
        {
            return VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
                request,
                last_processed,
            };
        }
        self.phase = ScenePhase::Armed { request, from_sequence };
        VideoProbeCommandOutcome::SceneBoundaryArmed { request, from_sequence }
    }

    /// Команда `SceneFinished`: сцена кончилась. Граница, не дождавшаяся кадра `S`, отменяется, как и сброс выдачи,
    /// не успевший сработать: сцена, которой не было, памяти не меняет.
    pub(in crate::vulkan_backend::camera) fn finish(&mut self, request: SceneRequestId) -> VideoProbeCommandOutcome {
        let owner = match &self.phase {
            ScenePhase::Idle => {
                return VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish);
            }
            ScenePhase::Armed { request, .. }
            | ScenePhase::Received { request, .. }
            | ScenePhase::Running { request, .. } => *request,
        };
        if owner != request {
            return VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::FinishesAnotherRequest {
                running: owner,
            });
        }
        self.phase = ScenePhase::Idle;
        VideoProbeCommandOutcome::Applied
    }

    /// Видеопуть снят: граница и идущая сцена обрываются (их состояние ушло вместе с очередью и стабилизатором), но
    /// номер последнего принятого кадра хранится: он принадлежит потоку, а не пути.
    pub(in crate::vulkan_backend::camera) fn abandon(&mut self) {
        self.phase = ScenePhase::Idle;
    }

    /// Сессия играет записанную сцену (только ПК): на первом кадре материала взводится та же граница, что у телефона
    /// на старте сцены, — и на каждом новом витке снова.
    #[cfg(not(target_os = "android"))]
    pub(in crate::vulkan_backend::camera) fn follow_material_start(&mut self, start: MaterialStart) {
        self.material_start = Some(start);
    }

    /// Кадр принят в видеошаг. Возвращает кадр сцены, если это первый кадр с номером не меньше `S`: вызывающий обязан
    /// сделать сбросы приёма и сообщить их через [`Self::record_reset`].
    pub(in crate::vulkan_backend::camera) fn on_frame_received(
        &mut self,
        frame: SceneFrameStamp,
    ) -> Option<SceneFrameStamp> {
        self.last_received_sequence = Some(
            self.last_received_sequence
                .map_or(frame.sequence, |last| last.max(frame.sequence)),
        );
        if self
            .material_start
            .as_ref()
            .is_some_and(|start| start.take_reached(frame.sensor_timestamp_ns))
        {
            self.phase = ScenePhase::Armed {
                request: REPLAYED_SCENE,
                from_sequence: frame.sequence,
            };
        }
        let ScenePhase::Armed { request, from_sequence } = self.phase else {
            return None;
        };
        if frame.sequence < from_sequence {
            return None;
        }
        self.phase = ScenePhase::Received {
            request,
            from_sequence,
            frame,
            resets: Vec::new(),
        };
        Some(frame)
    }

    /// Кадр вышел из очереди на шаг. Возвращает кадр, если это первый обработанный кадр с номером не меньше `S` (если
    /// кадр `S` пропущен рендером, то следующий): вызывающий делает сбросы выдачи, сообщает их через
    /// [`Self::record_reset`] и закрывает сброс [`Self::complete_reset`].
    pub(in crate::vulkan_backend::camera) fn on_frame_processed(
        &mut self,
        frame: SceneFrameStamp,
    ) -> Option<SceneFrameStamp> {
        let ScenePhase::Received { from_sequence, .. } = &self.phase else {
            return None;
        };
        (frame.sequence >= *from_sequence).then_some(frame)
    }

    /// Владелец `owner` сбросил память перед кадром `frame`. Вне сброса (граница не в фазе приёма) — игнорируется:
    /// записывать нечего.
    pub(in crate::vulkan_backend::camera) fn record_reset(&mut self, owner: SceneMemoryOwner, frame: SceneFrameStamp) {
        if let ScenePhase::Received { resets, .. } = &mut self.phase {
            resets.push(SceneOwnerReset { owner, frame });
        }
    }

    /// Все сбросы сделаны: сцена идёт, событие уходит приложению. Возвращает записанные сбросы для журнала.
    pub(in crate::vulkan_backend::camera) fn complete_reset(&mut self) -> Vec<SceneOwnerReset> {
        let ScenePhase::Received {
            request,
            from_sequence,
            frame,
            resets,
        } = std::mem::replace(&mut self.phase, ScenePhase::Idle)
        else {
            return Vec::new();
        };
        self.phase = ScenePhase::Running {
            request,
            first_frame_sequence: frame.sequence,
        };
        self.finished.push(VideoProbeCommandRecord {
            kind: VideoProbeCommandKind::SceneBoundary,
            outcome: VideoProbeCommandOutcome::SceneMemoryReset(SceneMemoryResetEvent {
                request,
                from_sequence,
                frame,
                owners: resets.clone(),
            }),
        });
        resets
    }

    /// Кто хранит сырые отсчёты гироскопа сейчас (E80): с приёма первого кадра сцены — файлы сцены.
    /// У повтора сцены файлов нет — отсчёты остаются в журнале.
    pub(in crate::vulkan_backend::camera) fn gyro_samples_journaling(&self) -> GyroSamplesJournaling {
        match self.phase {
            ScenePhase::Received { request, .. } | ScenePhase::Running { request, .. } if request == REPLAYED_SCENE => {
                GyroSamplesJournaling::Written
            }
            ScenePhase::Idle | ScenePhase::Armed { .. } => GyroSamplesJournaling::Written,
            ScenePhase::Received { .. } | ScenePhase::Running { .. } => GyroSamplesJournaling::KeptInSceneFiles,
        }
    }

    /// Кадр с этим номером снят до начала сцены, а его итоги приходят уже после сброса памяти: их нельзя пускать в
    /// память алгоритмов, которая только что начата заново (у порта таких кадров нет). До самого сброса выдачи
    /// (`Received`) кадры до сцены обрабатываются как обычно, и их итоги честно идут в ещё не сброшенную память: её
    /// сбросит ближайший сброс выдачи.
    pub(in crate::vulkan_backend::camera) fn is_before_scene(&self, sequence: u64) -> bool {
        match &self.phase {
            ScenePhase::Running {
                first_frame_sequence, ..
            } => sequence < *first_frame_sequence,
            ScenePhase::Idle | ScenePhase::Armed { .. } | ScenePhase::Received { .. } => false,
        }
    }

    /// События, завершившиеся после ответа на команду (каждое выдаётся один раз).
    pub(in crate::vulkan_backend::camera) fn drain_finished(&mut self) -> Vec<VideoProbeCommandRecord> {
        std::mem::take(&mut self.finished)
    }

    /// Запрос идущей (или начинающейся) сцены; `None` — сцены нет и граница не сработала.
    pub(in crate::vulkan_backend::camera) fn running_request(&self) -> Option<SceneRequestId> {
        match &self.phase {
            ScenePhase::Received { request, .. } | ScenePhase::Running { request, .. } => Some(*request),
            ScenePhase::Idle | ScenePhase::Armed { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(sequence: u64) -> SceneFrameStamp {
        SceneFrameStamp {
            sequence,
            sensor_timestamp_ns: i64::try_from(sequence).unwrap() * 16_666_667,
        }
    }

    const REQUEST: SceneRequestId = SceneRequestId(7);

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_replayed_scene_arms_itself_on_the_first_material_frame_of_every_lap() {
        let mut tracker = SceneBoundaryTracker::default();
        let start = MaterialStart::default();
        tracker.follow_material_start(start.clone());
        assert_eq!(tracker.on_frame_received(stamp(1)), None, "стоп-кадр до материала");

        start.announce(stamp(3).sensor_timestamp_ns);
        assert_eq!(tracker.on_frame_received(stamp(2)), None, "кадр раньше объявленного");
        assert_eq!(tracker.on_frame_received(stamp(3)), Some(stamp(3)), "сбросы приёма");
        assert_eq!(tracker.on_frame_processed(stamp(3)), Some(stamp(3)), "сбросы выдачи");
        tracker.complete_reset();
        assert_eq!(tracker.gyro_samples_journaling(), GyroSamplesJournaling::Written);
        assert!(tracker.is_before_scene(2), "итоги стоп-кадров в новую память не идут");
        assert_eq!(tracker.on_frame_received(stamp(4)), None, "начало забрано один раз");

        start.announce(stamp(9).sensor_timestamp_ns);
        assert_eq!(tracker.on_frame_received(stamp(9)), Some(stamp(9)), "новый виток");
        // Настоящая запись сцены из приложения повтор заменяет, а не получает отказ.
        tracker.on_frame_processed(stamp(9));
        tracker.complete_reset();
        assert_eq!(
            tracker.arm(REQUEST, 20),
            VideoProbeCommandOutcome::SceneBoundaryArmed {
                request: REQUEST,
                from_sequence: 20,
            }
        );
    }

    #[test]
    fn a_boundary_ahead_of_the_stream_is_armed_and_fires_on_the_first_frame_not_below_it() {
        let mut tracker = SceneBoundaryTracker::default();
        for sequence in 0..=4 {
            assert_eq!(tracker.on_frame_received(stamp(sequence)), None);
        }
        assert_eq!(
            tracker.arm(REQUEST, 10),
            VideoProbeCommandOutcome::SceneBoundaryArmed {
                request: REQUEST,
                from_sequence: 10
            }
        );
        // Кадры 5..=9 до границы срабатывания не дают.
        for sequence in 5..=9 {
            assert_eq!(tracker.on_frame_received(stamp(sequence)), None, "кадр {sequence}");
        }
        assert_eq!(tracker.on_frame_received(stamp(10)), Some(stamp(10)));
        // Дальше сброс не повторяется.
        assert_eq!(tracker.on_frame_received(stamp(11)), None);
    }

    #[test]
    fn the_first_received_frame_after_a_gap_fires_when_the_boundary_frame_itself_never_arrives() {
        let mut tracker = SceneBoundaryTracker::default();
        tracker.arm(REQUEST, 10);
        // Кадры 10 и 11 потеряны камерой: первый принятый — 12.
        assert_eq!(tracker.on_frame_received(stamp(12)), Some(stamp(12)));
    }

    #[test]
    fn a_boundary_behind_the_stream_is_refused_with_the_last_received_frame_and_arms_nothing() {
        let mut tracker = SceneBoundaryTracker::default();
        for sequence in 0..=20 {
            tracker.on_frame_received(stamp(sequence));
        }
        for from_sequence in [5, 20] {
            assert_eq!(
                tracker.arm(REQUEST, from_sequence),
                VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
                    request: REQUEST,
                    last_processed: 20
                },
                "S = {from_sequence}"
            );
        }
        // Ничего не взведено: следующие кадры сброса не вызывают.
        assert_eq!(tracker.on_frame_received(stamp(21)), None);
        assert_eq!(tracker.gyro_samples_journaling(), GyroSamplesJournaling::Written);
        // Кадр 21 уже принят (выше), так что 21 опоздала; номер впереди принимается.
        assert!(matches!(
            tracker.arm(REQUEST, 22),
            VideoProbeCommandOutcome::SceneBoundaryArmed { .. }
        ));
    }

    #[test]
    fn the_processing_reset_waits_for_a_frame_not_below_the_boundary_to_leave_the_queue() {
        let mut tracker = SceneBoundaryTracker::default();
        tracker.arm(REQUEST, 10);
        assert_eq!(tracker.on_frame_received(stamp(10)), Some(stamp(10)));
        // Кадры до сцены ещё выходят из очереди look-ahead: сброс выдачи их не трогает.
        for sequence in 6..=9 {
            assert_eq!(tracker.on_frame_processed(stamp(sequence)), None, "кадр {sequence}");
        }
        // Кадр 10 пропущен рендером при выдаче: сброс перед следующим.
        assert_eq!(tracker.on_frame_processed(stamp(11)), Some(stamp(11)));
    }

    #[test]
    fn a_completed_reset_reports_every_owner_with_its_frame_exactly_once_and_the_scene_runs() {
        let mut tracker = SceneBoundaryTracker::default();
        tracker.arm(REQUEST, 10);
        let received = tracker.on_frame_received(stamp(10)).unwrap();
        tracker.record_reset(SceneMemoryOwner::ZoomPlanSelector, received);
        tracker.record_reset(SceneMemoryOwner::StabilizerLongMemory, received);
        let processed = tracker.on_frame_processed(stamp(11)).unwrap();
        tracker.record_reset(SceneMemoryOwner::DenoiseHistory, processed);

        let journal_resets = tracker.complete_reset();
        assert_eq!(journal_resets.len(), 3);

        let finished = tracker.drain_finished();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].kind, VideoProbeCommandKind::SceneBoundary);
        let VideoProbeCommandOutcome::SceneMemoryReset(event) = &finished[0].outcome else {
            panic!("ждали событие сброса, пришло {:?}", finished[0].outcome);
        };
        assert_eq!(event.request, REQUEST);
        assert_eq!(event.from_sequence, 10);
        assert_eq!(event.frame, stamp(10));
        assert_eq!(
            event.owners,
            vec![
                SceneOwnerReset {
                    owner: SceneMemoryOwner::ZoomPlanSelector,
                    frame: stamp(10)
                },
                SceneOwnerReset {
                    owner: SceneMemoryOwner::StabilizerLongMemory,
                    frame: stamp(10)
                },
                SceneOwnerReset {
                    owner: SceneMemoryOwner::DenoiseHistory,
                    frame: stamp(11)
                },
            ]
        );
        assert!(tracker.drain_finished().is_empty(), "событие выдаётся один раз");
        // Сброс не повторяется на следующих кадрах.
        assert_eq!(tracker.on_frame_processed(stamp(12)), None);
        assert_eq!(tracker.on_frame_received(stamp(12)), None);
    }

    #[test]
    fn raw_gyro_samples_belong_to_the_scene_files_from_the_first_scene_frame_until_the_scene_finishes() {
        let mut tracker = SceneBoundaryTracker::default();
        assert_eq!(tracker.gyro_samples_journaling(), GyroSamplesJournaling::Written);
        tracker.arm(REQUEST, 10);
        assert_eq!(
            tracker.gyro_samples_journaling(),
            GyroSamplesJournaling::Written,
            "взведённая граница отсчёты ещё не забирает"
        );
        tracker.on_frame_received(stamp(10));
        assert_eq!(
            tracker.gyro_samples_journaling(),
            GyroSamplesJournaling::KeptInSceneFiles
        );
        tracker.on_frame_processed(stamp(10));
        tracker.complete_reset();
        assert_eq!(
            tracker.gyro_samples_journaling(),
            GyroSamplesJournaling::KeptInSceneFiles
        );

        assert_eq!(tracker.finish(REQUEST), VideoProbeCommandOutcome::Applied);
        assert_eq!(tracker.gyro_samples_journaling(), GyroSamplesJournaling::Written);
    }

    #[test]
    fn finishing_is_refused_without_a_scene_or_for_another_request_and_changes_nothing() {
        let mut tracker = SceneBoundaryTracker::default();
        assert_eq!(
            tracker.finish(REQUEST),
            VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish)
        );
        tracker.arm(REQUEST, 10);
        tracker.on_frame_received(stamp(10));
        assert_eq!(
            tracker.finish(SceneRequestId(8)),
            VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::FinishesAnotherRequest {
                running: REQUEST
            })
        );
        assert_eq!(
            tracker.gyro_samples_journaling(),
            GyroSamplesJournaling::KeptInSceneFiles,
            "отказ сцену не закончил"
        );
    }

    #[test]
    fn a_second_boundary_is_refused_while_the_scene_runs_but_replaces_an_unfired_one() {
        let mut tracker = SceneBoundaryTracker::default();
        tracker.arm(REQUEST, 10);
        // Ещё не сработавшую границу новая заменяет.
        assert!(matches!(
            tracker.arm(SceneRequestId(8), 30),
            VideoProbeCommandOutcome::SceneBoundaryArmed { .. }
        ));
        assert_eq!(tracker.on_frame_received(stamp(10)), None, "заменённая граница молчит");
        assert_eq!(tracker.on_frame_received(stamp(30)), Some(stamp(30)));
        // Сцена пошла: вторая начаться не может.
        assert_eq!(
            tracker.arm(SceneRequestId(9), 100),
            VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::SceneAlreadyRunning {
                running: SceneRequestId(8)
            })
        );
    }

    #[test]
    fn finishing_before_the_boundary_frame_arrives_cancels_it_without_any_reset() {
        let mut tracker = SceneBoundaryTracker::default();
        tracker.arm(REQUEST, 10);
        assert_eq!(tracker.finish(REQUEST), VideoProbeCommandOutcome::Applied);
        assert_eq!(tracker.on_frame_received(stamp(10)), None);
        assert!(tracker.drain_finished().is_empty());
    }

    #[test]
    fn frames_shot_before_the_scene_are_recognised_while_the_scene_lasts_and_only_then() {
        let mut tracker = SceneBoundaryTracker::default();
        assert!(!tracker.is_before_scene(3), "без сцены разделять нечего");
        tracker.arm(REQUEST, 10);
        tracker.on_frame_received(stamp(10));
        assert!(
            !tracker.is_before_scene(9),
            "до сброса выдачи кадры до сцены идут в ещё не сброшенную память как обычно"
        );
        tracker.on_frame_processed(stamp(10));
        tracker.complete_reset();
        assert!(!tracker.is_before_scene(10));
        assert!(
            tracker.is_before_scene(9),
            "итоги кадра до сцены приходят и после сброса"
        );
        assert!(!tracker.is_before_scene(11));
        tracker.finish(REQUEST);
        assert!(!tracker.is_before_scene(9));
    }
}
