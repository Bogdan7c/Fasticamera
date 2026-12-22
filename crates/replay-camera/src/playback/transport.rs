//! Управление воспроизведением: «сначала», конец материала, пауза, шаг, темп, заморозка часов и «где сейчас».
//!
//! Команды меняют позиции ([`Director`]) и часы сцены ([`SceneTime`]); поток подачи замечает это сам.

use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use camera_source::{
    EndOfMaterial, PaceOutOfRange, PlaybackPace, PlaybackState, PlaybackStatus, PlaybackTransport, SpeedFactor,
    WarmUpState,
};
use scene_inputs::SceneStream;

use super::director::Director;
use super::stepping::{SegmentPlan, Stepping};
use crate::journal::{Record, RunJournal, TransportCommand};
use crate::material::SceneMaterial;
use crate::scene_time::{LifePaceReason, SceneTime};

#[derive(Debug)]
struct State {
    status: PlaybackStatus,
    /// Позиция камеры, которая сейчас на экране.
    active: Option<Arc<Mutex<Director>>>,
    /// Все позиции основной камеры: «что в конце» и пауза действуют и на те, что сейчас не играют.
    directors: Vec<Arc<Mutex<Director>>>,
    /// Самостоятельные позиции второй камеры (своя сцена или свой отсчёт): команды панели действуют и на них.
    independent: Vec<Weak<Mutex<Director>>>,
    /// Сколько кадров ещё подать на стоящих часах (точный шаг).
    frozen_steps: u64,
    /// Сколько точных шагов основная камера уже сделала за весь прогон: по этому счёту шагают вторые камеры.
    frozen_steps_done: u64,
}

impl State {
    /// Позиции, которые видно: основная на экране и самостоятельные вторые.
    fn shown(&self) -> Vec<Arc<Mutex<Director>>> {
        let independent = self.independent.iter().filter_map(Weak::upgrade);
        self.active.iter().cloned().chain(independent).collect()
    }

    /// Все живые позиции.
    fn all(&self) -> Vec<Arc<Mutex<Director>>> {
        let independent = self.independent.iter().filter_map(Weak::upgrade);
        self.directors.iter().cloned().chain(independent).collect()
    }
}

/// Что нужно управлению от сцены и прогона.
pub(crate) struct TransportSetup {
    pub(crate) at_end: EndOfMaterial,
    pub(crate) frames_total: u64,
    pub(crate) recorded_fps: f64,
    pub(crate) speed_limits: RangeInclusive<f64>,
    pub(crate) time: Arc<SceneTime>,
    pub(crate) journal: RunJournal,
}

/// Состояние воспроизведения, общее для панели и потока подачи.
pub struct SceneTransport {
    state: Mutex<State>,
    time: Arc<SceneTime>,
    journal: RunJournal,
    speed_limits: RangeInclusive<f64>,
    /// Пошаговая подача: живёт рядом с позициями, потому что меняет то, что они играют.
    stepping: Stepping,
}

impl SceneTransport {
    pub(crate) fn new(setup: TransportSetup) -> Self {
        Self {
            state: Mutex::new(State {
                status: PlaybackStatus {
                    state: PlaybackState::NotStarted,
                    lap: 1,
                    frame: 0,
                    frames_total: setup.frames_total,
                    recorded_fps: setup.recorded_fps,
                    delivered_fps: 0.0,
                    lag_ms: 0.0,
                    warm_up: WarmUpState::Unknown,
                    at_end: setup.at_end,
                    paused: false,
                    time_frozen: false,
                    pace: PlaybackPace::Speed(SpeedFactor::LIFE),
                    still_repeats: 0,
                },
                active: None,
                directors: Vec::new(),
                independent: Vec::new(),
                frozen_steps: 0,
                frozen_steps_done: 0,
            }),
            time: setup.time,
            journal: setup.journal,
            speed_limits: setup.speed_limits,
            stepping: Stepping::default(),
        }
    }

    pub(crate) fn stepping(&self) -> &Stepping {
        &self.stepping
    }

    /// Ограничивает новую позицию над кадрами `material`/`stream` отрезком пошагового прогона; в живом режиме ничего
    /// не делает. Зовётся до того, как позицию начнут играть.
    pub(crate) fn limit_to_segment(&self, director: &Mutex<Director>, material: &SceneMaterial, stream: SceneStream) {
        let Some(plan) = self.stepping.plan() else {
            return;
        };
        let mut director = lock_director(director);
        let playlist = Arc::clone(director.playlist());
        if let Some(window) = plan.window(material, stream, &playlist) {
            director.set_window(window);
        }
    }

    /// Темп отдан пошаговому водителю: отрезок `plan` играет один раз, без повтора витка.
    pub(crate) fn take_control(&self, plan: SegmentPlan) {
        self.stepping.take(plan);
        self.apply_end_of_material(EndOfMaterial::HoldLastFrame);
    }

    /// Подготовка пошагового прогона: все позиции основной и вторых камер встают стоп-кадром.
    pub(crate) fn hold_before_material(&self) {
        self.stepping.set_preparing(true);
        let directors = self.lock().all();
        for director in directors {
            lock_director(&director).hold_before_material();
        }
    }

    /// Конец подготовки.
    pub(crate) fn begin_material(&self) {
        self.stepping.set_preparing(false);
        let directors = self.lock().all();
        for director in directors {
            lock_director(&director).begin_material();
        }
    }

    fn apply_end_of_material(&self, at_end: EndOfMaterial) {
        let directors = {
            let mut state = self.lock();
            state.status.at_end = at_end;
            state.all()
        };
        for director in directors {
            lock_director(&director).set_at_end(at_end);
        }
    }

    /// Новая позиция получает то, что действует на уже заведённые: паузу и подготовку.
    fn prepare(&self, director: &Mutex<Director>, paused: bool) {
        let mut director = lock_director(director);
        director.set_paused(paused);
        if self.stepping.is_preparing() {
            director.hold_before_material();
        }
    }

    pub(crate) fn at_end(&self) -> EndOfMaterial {
        self.lock().status.at_end
    }

    /// Новая позиция основной камеры: она подчиняется командам.
    pub(crate) fn register(&self, director: Arc<Mutex<Director>>) {
        let mut state = self.lock();
        // Новая позиция ещё никому не отдана: замок берётся под замком состояния без риска тупика.
        self.prepare(&director, state.status.paused);
        state.directors.push(director);
    }

    /// Самостоятельная позиция второй камеры; живёт, пока жива её сессия.
    pub(crate) fn register_independent(&self, director: &Arc<Mutex<Director>>) {
        let mut state = self.lock();
        self.prepare(director, state.status.paused);
        state.independent.retain(|known| known.strong_count() > 0);
        state.independent.push(Arc::downgrade(director));
    }

    /// Какая позиция сейчас на экране.
    pub(crate) fn activate(&self, director: &Arc<Mutex<Director>>) {
        self.lock().active = Some(Arc::clone(director));
    }

    /// Поток подачи отмечает, что происходит.
    pub(crate) fn update(&self, change: impl FnOnce(&mut PlaybackStatus)) {
        change(&mut self.lock().status);
    }

    pub(crate) fn pace(&self) -> PlaybackPace {
        self.lock().status.pace
    }

    /// Ждёт ли точный шаг своего кадра.
    pub(crate) fn has_frozen_step(&self) -> bool {
        self.lock().frozen_steps > 0
    }

    /// Основная камера сделала точный шаг: подала кадр или убедилась, что подавать дальше нечего.
    pub(crate) fn consume_frozen_step(&self) {
        let mut state = self.lock();
        // Заказ могли снять (часы пустили), пока кадр подавался: тогда и второй камере шагать не за кем.
        if state.frozen_steps > 0 {
            state.frozen_steps -= 1;
            state.frozen_steps_done += 1;
        }
    }

    /// Сколько точных шагов уже сделано: вторая камера делает столько же, и всегда после основной.
    pub(crate) fn frozen_steps_done(&self) -> u64 {
        self.lock().frozen_steps_done
    }

    fn record(&self, command: TransportCommand) {
        self.journal.record(&Record::Control { command });
    }

    fn set_paused(&self, paused: bool) {
        let directors = {
            let mut state = self.lock();
            state.status.paused = paused;
            state.all()
        };
        // Часы — первыми: стоп-кадр идёт в темпе жизни с того же мгновения.
        if paused {
            self.time.hold_life_pace(LifePaceReason::Pause);
        } else {
            self.time.release_life_pace(LifePaceReason::Pause);
        }
        // Замок транспорта отпущен: замок позиции берётся только без него.
        for director in directors {
            lock_director(&director).set_paused(paused);
        }
    }

    fn set_frozen(&self, frozen: bool) {
        let mut state = self.lock();
        state.status.time_frozen = frozen;
        state.frozen_steps = 0;
        if frozen {
            self.time.freeze();
        } else {
            self.time.unfreeze();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Состояние меняется целиком под замком: чужая паника не оставляет его наполовину записанным.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Замок позиции: та же оговорка о панике, что у состояния транспорта.
pub(crate) fn lock_director(director: &Mutex<Director>) -> std::sync::MutexGuard<'_, Director> {
    director.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PlaybackTransport for SceneTransport {
    fn restart(&self) {
        self.record(TransportCommand::Restart);
        let targets = self.lock().shown();
        for director in targets {
            lock_director(&director).restart();
        }
    }

    fn set_end_of_material(&self, at_end: EndOfMaterial) {
        // Под пошаговым водителем повтора витка нет: прогон обязан кончаться.
        if self.stepping.is_taken() {
            tracing::warn!(?at_end, "пошаговый прогон: повтор в конце материала не включается");
            return;
        }
        self.apply_end_of_material(at_end);
    }

    fn pause(&self) {
        self.record(TransportCommand::Pause);
        self.set_paused(true);
    }

    fn resume(&self) {
        self.record(TransportCommand::Resume);
        self.set_paused(false);
    }

    fn step_still(&self, frames: NonZeroU32) {
        self.record(TransportCommand::StepStill { frames: frames.get() });
        // Шаги — раньше паузы: иначе подача успела бы встать и начать повторы там, где просят идти дальше.
        let targets = self.lock().shown();
        for director in targets {
            lock_director(&director).add_steps(frames.get());
        }
        self.set_paused(true);
    }

    fn set_pace(&self, pace: PlaybackPace) -> Result<(), PaceOutOfRange> {
        let (speed, command) = match pace {
            PlaybackPace::Speed(speed) => {
                if !self.speed_limits.contains(&speed.value()) {
                    return Err(PaceOutOfRange {
                        requested: speed.value(),
                        slowest: *self.speed_limits.start(),
                        fastest: *self.speed_limits.end(),
                    });
                }
                (speed, TransportCommand::Speed { factor: speed.value() })
            }
            // Между прыжками часы идут в темпе жизни: такт экрана и сроки живут.
            PlaybackPace::Unlimited => (SpeedFactor::LIFE, TransportCommand::Unlimited),
        };
        self.record(command);
        let mut state = self.lock();
        state.status.pace = pace;
        self.time.set_speed(speed);
        Ok(())
    }

    fn speed_limits(&self) -> RangeInclusive<f64> {
        self.speed_limits.clone()
    }

    fn freeze_time(&self) {
        self.record(TransportCommand::FreezeTime);
        self.set_frozen(true);
    }

    fn unfreeze_time(&self) {
        self.record(TransportCommand::UnfreezeTime);
        self.set_frozen(false);
    }

    fn step_frozen(&self) {
        if !self.time.is_frozen() {
            self.set_frozen(true);
        }
        self.record(TransportCommand::StepFrozen);
        self.lock().frozen_steps += 1;
    }

    fn status(&self) -> PlaybackStatus {
        self.lock().status
    }
}
