//! Подставной рекордер и готовые итоги для тестов сервиса затвора, рабочего и плашки.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raw_series::{GyroSummary, SeriesCounters, SeriesId, SeriesOutcome, SeriesSummary, SkipReason};
use raw_series_recorder::{
    BeginOutcome, GyroTailState, LastSeries, RecorderStatus, RecordingProgress, SeriesRequest, SeriesResult,
    SeriesTarget,
};

use super::begin_worker::SeriesRecorderPort;

#[derive(Default)]
struct State {
    status: Option<RecorderStatus>,
    next_begin: Option<BeginOutcome>,
    begun: Vec<SeriesRequest>,
    cancels: u32,
    /// Сколько раз вызывали `begin`.
    began_calls: u32,
    /// Пока `true`, `begin` стоит и не отвечает (как настоящий в ожидании первого кадра).
    begin_held: bool,
}

/// Рекордер, чьи ответы задаёт тест.
pub struct FakeRecorder {
    state: Mutex<State>,
    changed: Condvar,
}

impl FakeRecorder {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                status: Some(RecorderStatus::Idle { last: None }),
                ..State::default()
            }),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Что ответит следующий `begin`.
    pub fn will_answer(&self, outcome: BeginOutcome) {
        self.lock().next_begin = Some(outcome);
    }

    /// Делает вид, что чужая серия уже идёт.
    pub fn pretend_recording(&self) {
        self.lock().status = Some(RecorderStatus::Recording(progress("чужая", 1)));
    }

    /// Серия закрыта итогом `last`: рекордер свободен.
    pub fn finish_with(&self, last: LastSeries) {
        self.lock().status = Some(RecorderStatus::Idle { last: Some(last) });
        self.changed.notify_all();
    }

    /// `begin` будет ждать, пока тест не вызовет [`Self::release_begin`].
    pub fn hold_begin(&self) {
        self.lock().begin_held = true;
    }

    pub fn release_begin(&self) {
        self.lock().begin_held = false;
        self.changed.notify_all();
    }

    pub fn begun_requests(&self) -> Vec<SeriesRequest> {
        self.lock().begun.clone()
    }

    pub fn cancels(&self) -> u32 {
        self.lock().cancels
    }

    /// Сколько раз вызывали `begin`.
    pub fn begin_calls(&self) -> u32 {
        self.lock().began_calls
    }

    /// Ждёт, пока рабочий вызовет `begin` `calls` раз.
    pub fn wait_for_begin_calls(&self, calls: u32) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut state = self.lock();
        while state.began_calls < calls {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "рабочий не дошёл до begin");
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn progress(id: &str, written: u64) -> RecordingProgress {
    RecordingProgress {
        series_id: SeriesId(id.to_owned()),
        frames_written: written,
        frames_skipped: 0,
        elapsed: Duration::from_millis(500),
        target: SeriesTarget::ByDuration(Duration::from_secs(3)),
    }
}

impl SeriesRecorderPort for FakeRecorder {
    fn begin(&self, request: SeriesRequest) -> BeginOutcome {
        let mut state = self.lock();
        state.begun.push(request);
        state.began_calls += 1;
        self.changed.notify_all();
        while state.begin_held {
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        let outcome = state.next_begin.take().unwrap_or(BeginOutcome::Busy);
        if let BeginOutcome::Started(id) = &outcome {
            state.status = Some(RecorderStatus::Recording(progress(&id.0, 1)));
        }
        self.changed.notify_all();
        outcome
    }

    fn status(&self) -> RecorderStatus {
        self.lock()
            .status
            .clone()
            .unwrap_or(RecorderStatus::Idle { last: None })
    }

    fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        while !matches!(state.status, Some(RecorderStatus::Idle { .. })) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    fn cancel(&self) {
        let mut state = self.lock();
        state.cancels += 1;
        // Как настоящий рекордер: отмена идущей серии закрывает её исходом «отменена».
        if let Some(RecorderStatus::Recording(progress)) = &state.status {
            let last = last_series(
                &progress.series_id.0,
                SeriesOutcome::Cancelled,
                progress.frames_written,
                0,
            );
            state.status = Some(RecorderStatus::Idle { last: Some(last) });
            self.changed.notify_all();
        }
    }
}

/// Итог закрытой серии с заданным исходом.
pub fn last_series(id: &str, outcome: SeriesOutcome, written: u64, skipped: u64) -> LastSeries {
    LastSeries {
        series_id: SeriesId(id.to_owned()),
        directory: PathBuf::from(format!("/series/{id}")),
        result: SeriesResult::Closed(Box::new(SeriesSummary {
            series_id: SeriesId(id.to_owned()),
            outcome,
            counters: SeriesCounters {
                written,
                skipped: if skipped > 0 {
                    BTreeMap::from([(SkipReason::QueueOverflow, skipped)])
                } else {
                    BTreeMap::new()
                },
                interruptions: 0,
                reader_pool_exhaustions: 0,
                camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
            },
            gyro: GyroSummary::default(),
            frames_bytes_written: 0,
            frames_io: Box::default(),
        })),
        free_space_bytes_after: None,
        reader_pool_exhaustions: 0,
        camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
        gyro_tail: GyroTailState::Covered,
    }
}
