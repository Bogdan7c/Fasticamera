//! Идущая сцена: чтение состояния, пауза и закрытие (E85, E99, FR86).
//!
//! # Закрытие в порядке E85
//! микрофон и копия ответа выключены → `stop` рекордера (кадры, датчики, звук закрыты) → `SceneFinished` рендеру →
//! журнал закрыт → `finish` рекордера пишет итог с указанием журнала → свежие потребители очереди → пометка «идёт»
//! снята. Любой исход несёт явную причину; сбой итога не прячется.

use std::time::{Duration, Instant};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use frame_journal::record::ActionRecord;
use raw_series::scene::{
    KeptReason, MemoryKept, MemoryOwner, MemoryReset, SceneEnding, SceneFrameRef, SceneStream, SceneSummary,
    SceneWriteError,
};
use raw_series_recorder::{PauseError, PreparedScene, StopReason};
use render_loop::viewfinder::{SceneMemoryResetEvent, SceneMemoryStream, SceneRequestId};
use shell_contract::time_source::SharedTimeSource;

use super::closing_report::{RecorderClosing, SceneClosingReport, SummaryOutcome};
use super::facts::{end_reason_of, facts_of};
use super::resources::SceneResources;
use super::stopwatch::SceneStopwatch;
use camera_screen::{RawSceneEndReason, RawSceneFacts};

const LOG_TARGET: &str = "fasticamera::scene_recording";
/// Слово владельца белого в описи памяти: белое — вход, а не память алгоритма (FR86).
const WHITE_OWNER: &str = "white";

/// Что увидела служба при опросе идущей сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenePoll {
    pub facts: RawSceneFacts,
    /// Чем рекордер кончил сцену сам (потеря, предел, накопитель, камера); `None` — сцена идёт.
    pub ended_by_recorder: Option<SceneEnding>,
}

/// Чем кончилась сцена для экрана и журнала.
#[derive(Debug)]
pub struct SceneClosure {
    pub reason: RawSceneEndReason,
    /// Итог сцены на накопителе; ошибка — сцену записать целиком не удалось (всё записанное до неё цело).
    pub summary: Result<SceneSummary, SceneWriteError>,
    /// Слова для лога: что именно случилось.
    pub detail: String,
    /// Плоский итог для сценария: цена рекордера, счёт датчиков, длительность закрытия.
    pub report: SceneClosingReport,
}

/// Идущая сцена. Владеет рекордером и ресурсами; закрывается только через [`Self::close`].
pub struct RunningScene {
    prepared: PreparedScene,
    pub(super) resources: SceneResources,
    request: SceneRequestId,
    warm_up: Duration,
    stopwatch: SceneStopwatch,
    /// Часы приложения: таймер сцены идёт по ним же, что и метки её границ.
    time: SharedTimeSource,
    /// Событие сброса памяти основной камеры уже записано в сцену.
    memory_recorded: bool,
    /// Событие сброса памяти второй камеры уже записано в сцену (приходит отдельно и позже основного; без второй
    /// камеры не придёт вовсе).
    secondary_memory_recorded: bool,
}

impl RunningScene {
    pub(super) fn new(
        prepared: PreparedScene,
        resources: SceneResources,
        request: SceneRequestId,
        warm_up: Duration,
        time: SharedTimeSource,
    ) -> Self {
        Self {
            prepared,
            resources,
            request,
            warm_up,
            stopwatch: SceneStopwatch::started_at(time.instant()),
            time,
            memory_recorded: false,
            secondary_memory_recorded: false,
        }
    }

    /// Имя сцены.
    pub fn scene_id(&self) -> &raw_series::scene::SceneId {
        self.resources.active.scene_id()
    }

    /// Сколько записано (без пауз) к моменту `now`.
    pub fn elapsed_at(&self, now: Instant) -> Duration {
        self.stopwatch.elapsed_at(now)
    }

    /// На паузе ли запись.
    pub fn is_paused(&self) -> bool {
        matches!(self.prepared.snapshot().phase, raw_series_recorder::ScenePhase::Paused)
    }

    /// Опрос: переносит событие сброса памяти из рендера в сцену и читает снимок рекордера.
    pub fn poll(&mut self) -> ScenePoll {
        self.record_memory_reset_once();
        self.record_secondary_memory_reset_once();
        let snapshot = self.prepared.snapshot();
        ScenePoll {
            facts: facts_of(&snapshot, self.warm_up),
            ended_by_recorder: snapshot.ending,
        }
    }

    /// Пауза: кадры не пишутся, датчики и звук идут дальше (их строки встанут между сегментами).
    pub fn pause(&mut self, at: shell_contract::clock::BoottimeNanos) -> Result<(), PauseError> {
        self.prepared.pause(at)?;
        self.stopwatch.pause_at(self.time.instant());
        self.resources.journal.action(ActionRecord::RecordPause {
            boundary_ns: Some(at.as_nanos()),
        });
        Ok(())
    }

    /// Продолжение: каждый поток открывает новый сегмент с пометкой «после паузы».
    pub fn resume(&mut self, at: shell_contract::clock::BoottimeNanos) -> Result<(), PauseError> {
        self.prepared.resume(at)?;
        self.stopwatch.resume_at(self.time.instant());
        self.resources.journal.action(ActionRecord::RecordResume {
            boundary_ns: Some(at.as_nanos()),
        });
        Ok(())
    }

    /// Закрывает сцену по причине `reason` (человек или фон). Если рекордер уже кончил её сам, причина остаётся его.
    pub fn close(mut self, reason: StopReason) -> SceneClosure {
        // Последний шанс записать сброс, пришедший между опросами: иначе опись памяти в итоге была бы неполной.
        self.record_memory_reset_once();
        self.record_secondary_memory_reset_once();
        let scene_id = self.scene_id().as_str().to_owned();
        let Self {
            prepared,
            mut resources,
            request,
            ..
        } = self;
        resources.release_capture();
        let stop_started = Instant::now();
        let stopped = match prepared.stop(reason) {
            Ok(stopped) => stopped,
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "рекордер сцены потерял писателя: итог сцены не записан");
                let stop_duration = stop_started.elapsed();
                finish_outside_recorder(&mut resources, request);
                return SceneClosure {
                    reason: RawSceneEndReason::WriteFailed,
                    summary: Err(SceneWriteError::Poisoned),
                    detail: error.to_string(),
                    report: SceneClosingReport {
                        scene_id,
                        end_reason: RawSceneEndReason::WriteFailed,
                        ending: None,
                        recorder: RecorderClosing::WriterLost,
                        summary: SummaryOutcome::NotWritten(error.to_string()),
                        stop_duration,
                        finish_duration: Duration::ZERO,
                    },
                };
            }
        };
        let stop_duration = stop_started.elapsed();
        let ending = stopped.ending().clone();
        // Снимок и итог потоков берутся ДО `finish`: после него рекордер уничтожен.
        let recorder = RecorderClosing::Stopped {
            snapshot: Box::new(stopped.snapshot()),
            run: Box::new(stopped.run_report().clone()),
        };
        if let Err(error) = resources.render.submit_finished(request) {
            // Рендер мог уже не жить (приложение закрывается): сцене это не мешает, но молча не оставляем.
            tracing::warn!(target: LOG_TARGET, %error, "рендер не получил конец сцены");
        }
        let journal = resources.close_journal();
        let finish_started = Instant::now();
        let summary = stopped.finish(journal);
        let finish_duration = finish_started.elapsed();
        resources.reattach_consumers();
        let detail = match &summary {
            Ok(summary) => format!("{ending:?}; записано кадров: {}", summary.counters.written),
            Err(error) => format!("{ending:?}; итог сцены не записан: {error}"),
        };
        let end_reason = end_reason_of(&ending);
        let report = SceneClosingReport {
            scene_id,
            end_reason,
            ending: Some(ending),
            recorder,
            summary: match &summary {
                Ok(written) => SummaryOutcome::Written(written.counters),
                Err(error) => SummaryOutcome::NotWritten(error.to_string()),
            },
            stop_duration,
            finish_duration,
        };
        SceneClosure {
            reason: end_reason,
            summary,
            detail,
            report,
        }
    }

    /// Переносит событие сброса памяти рендера в опись сцены: сброс по каждому владельцу на кадре, перед которым
    /// он случился, и «сохранено» для белого (вход, а не память).
    fn record_memory_reset_once(&mut self) {
        if self.memory_recorded {
            return;
        }
        let Some(event) = self.resources.render.memory_reset_event(self.request) else {
            return;
        };
        self.memory_recorded = true;
        self.write_memory_rows(&event);
    }

    /// Переносит событие сброса памяти второй камеры в опись сцены: строка по владельцу на её кадре. Событие приходит
    /// отдельно от основного и может не прийти вовсе (второй камеры нет, поток кончился до её первого кадра сцены).
    fn record_secondary_memory_reset_once(&mut self) {
        if self.secondary_memory_recorded {
            return;
        }
        let Some(event) = self.resources.render.secondary_memory_reset_event(self.request) else {
            return;
        };
        self.secondary_memory_recorded = true;
        self.write_memory_resets(event.owners.iter().map(|reset| (reset.owner, reset.frame)));
    }

    fn write_memory_rows(&self, event: &SceneMemoryResetEvent) {
        if !self.write_memory_resets(event.owners.iter().map(|reset| (reset.owner, reset.frame))) {
            return;
        }
        match MemoryOwner::new(WHITE_OWNER) {
            Ok(owner) => {
                let kept = MemoryKept {
                    owner,
                    reason: KeptReason::Input,
                };
                if self.prepared.record_memory_kept(kept).is_err() {
                    tracing::warn!(target: LOG_TARGET, "сцена закрылась раньше, чем записалось «белое сохранено»");
                }
            }
            Err(error) => tracing::error!(target: LOG_TARGET, %error, "слово владельца белого не годится"),
        }
    }
}

impl RunningScene {
    /// Пишет в опись строку сброса по каждому владельцу на его кадре; поток кадра берётся из потока владельца.
    /// `false` — сцена закрылась раньше, чем записались строки (остальные не пишутся).
    fn write_memory_resets(
        &self,
        resets: impl Iterator<
            Item = (
                render_loop::viewfinder::SceneMemoryOwner,
                render_loop::viewfinder::SceneFrameStamp,
            ),
        >,
    ) -> bool {
        for (memory_owner, frame) in resets {
            let owner = match MemoryOwner::new(memory_owner.manifest_word()) {
                Ok(owner) => owner,
                Err(error) => {
                    tracing::error!(target: LOG_TARGET, %error, "слово владельца памяти не годится для описи");
                    continue;
                }
            };
            let row = MemoryReset {
                owner,
                frame: SceneFrameRef {
                    stream: scene_stream_of(memory_owner.stream()),
                    sequence: FrameSequence(frame.sequence),
                    sensor_timestamp: SensorTimestamp::from_nanos(frame.sensor_timestamp_ns),
                },
            };
            if self.prepared.record_memory_reset(row).is_err() {
                tracing::warn!(target: LOG_TARGET, "сцена закрылась раньше, чем записался сброс памяти");
                return false;
            }
        }
        true
    }
}

/// Поток формата сцены по потоку памяти рендера.
fn scene_stream_of(stream: SceneMemoryStream) -> SceneStream {
    match stream {
        SceneMemoryStream::Main => SceneStream::Main,
        SceneMemoryStream::Secondary => SceneStream::Secondary,
    }
}

/// Закрытие без рекордера (писатель потерян): журнал и потребители всё равно возвращаются.
fn finish_outside_recorder(resources: &mut SceneResources, request: SceneRequestId) {
    if let Err(error) = resources.render.submit_finished(request) {
        tracing::warn!(target: LOG_TARGET, %error, "рендер не получил конец сцены при потере писателя");
    }
    // Итог журнала здесь не нужен: сцена без итога, журнал просто закрывается.
    let _ = resources.close_journal();
    resources.reattach_consumers();
}
