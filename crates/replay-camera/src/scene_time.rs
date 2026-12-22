//! Часы сцены: время, по которому живут проигрыватель и всё приложение над ним (план flight-recorder, `sim-09`, E55).
//!
//! Все три шкалы порта ([`TimeSource`]) считаются от ОДНОГО прошедшего виртуального времени. Оно идёт с выбранным
//! темпом, стоит по просьбе и умеет прыгать вперёд; назад — никогда.
//!
//! `BOOTTIME` начинается за `lead_in` до первой метки сцены: пока приложение собирается, часы идут «перед» съёмкой, а
//! первый кадр переносит их ровно на его метку. Так метки сцены входят в приложение без пересчёта.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_source::SpeedFactor;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::{SystemTimeSource, TimeReadError, TimeSource};

/// Почему часы идут в темпе жизни вместо выбранной скорости. Причины независимы: снятие одной не снимает другую.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifePaceReason {
    /// Нажата пауза: стоп-кадр подаётся в записанном темпе.
    Pause,
    /// Материал кончился и стоит стоп-кадром.
    EndOfScene,
}

/// Ход часов: всё, что меняется на ходу.
#[derive(Debug)]
struct ClockState {
    /// Настоящий момент, от которого считается ход после последней смены темпа.
    anchor_real: Instant,
    /// Сколько виртуального времени прошло к этому моменту, нс.
    anchor_elapsed_ns: u64,
    speed: SpeedFactor,
    paused: bool,
    holding_end: bool,
    frozen: bool,
    /// Часы отданы пошаговому водителю: сами не идут и двигаются только им.
    driven: bool,
}

impl ClockState {
    /// Во сколько раз часы идут быстрее настоящих прямо сейчас.
    fn rate(&self) -> f64 {
        if self.frozen || self.driven {
            0.0
        } else if self.paused || self.holding_end {
            SpeedFactor::LIFE.value()
        } else {
            self.speed.value()
        }
    }

    /// Прошедшее виртуальное время к настоящему моменту `real`.
    fn elapsed_at(&self, real: Instant) -> u64 {
        let since = real.saturating_duration_since(self.anchor_real).as_nanos();
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "наносекунды с последней смены темпа: в f64 точны на месяцы, отрицательных нет"
        )]
        let scaled = (since as f64 * self.rate()) as u64;
        self.anchor_elapsed_ns.saturating_add(scaled)
    }

    /// Переносит точку отсчёта в «сейчас». Звать ПЕРЕД любой сменой темпа: прошедшее не пересчитывается задним числом.
    fn reanchor(&mut self) -> u64 {
        let now = Instant::now();
        self.anchor_elapsed_ns = self.elapsed_at(now);
        self.anchor_real = now;
        self.anchor_elapsed_ns
    }
}

/// Часы сцены. Общие для подающих потоков, служб датчиков, журнала и приложения (через порт [`TimeSource`]).
#[derive(Debug)]
pub struct SceneTime {
    /// Начало шкалы `instant()`.
    origin: Instant,
    monotonic_origin_ns: AtomicI64,
    boottime_origin_ns: AtomicI64,
    /// Самый долгий настоящий сон ждущего срока: за это время часы могут сменить ход или прыгнуть.
    recheck: Duration,
    state: Mutex<ClockState>,
}

impl SceneTime {
    /// Часы, стоящие за `lead_in` до первой метки сцены `first_scene_ns`; пускает их [`Self::unfreeze`].
    ///
    /// Рождаются стоящими, а не останавливаются следом: иначе первые метки журнала зависели бы от того, сколько
    /// наносекунд прошло между двумя строчками кода, и два прогона расходились бы.
    pub fn standing(first_scene_ns: i64, lead_in: Duration, recheck: Duration) -> Arc<Self> {
        let lead_ns = i64::try_from(lead_in.as_nanos()).unwrap_or(i64::MAX);
        // `MONOTONIC` начинается с настоящего значения: по нему идут касания и тики, абсолют им не важен.
        let monotonic_origin_ns = SystemTimeSource.monotonic().map_or_else(
            |error| {
                tracing::warn!(%error, "часы сцены: MONOTONIC начат с нуля");
                0
            },
            MonotonicNanos::as_nanos,
        );
        let now = Instant::now();
        Arc::new(Self {
            origin: now,
            monotonic_origin_ns: AtomicI64::new(monotonic_origin_ns),
            // Отрицательного времени устройства не бывает.
            boottime_origin_ns: AtomicI64::new(first_scene_ns.saturating_sub(lead_ns).max(0)),
            recheck: recheck.max(Duration::from_micros(100)),
            state: Mutex::new(ClockState {
                anchor_real: now,
                anchor_elapsed_ns: 0,
                speed: SpeedFactor::LIFE,
                paused: false,
                holding_end: false,
                frozen: true,
                driven: false,
            }),
        })
    }

    /// Часы, которые сразу идут.
    #[cfg(test)]
    pub fn running(first_scene_ns: i64, lead_in: Duration, recheck: Duration) -> Arc<Self> {
        let time = Self::standing(first_scene_ns, lead_in, recheck);
        time.unfreeze();
        time
    }

    /// Отдаёт часы пошаговому водителю: они встают в начале, за `lead_in` до метки `first_scene_ns`, и дальше двигаются
    /// только [`Self::drive_to`]. Зовётся до того, как часами кто-то пользуется: иначе время пошло бы назад.
    ///
    /// `MONOTONIC` тоже начинается с этой метки: настоящее значение у двух прогонов разное.
    pub fn hand_to_driver(&self, first_scene_ns: i64, lead_in: Duration) {
        let lead_ns = i64::try_from(lead_in.as_nanos()).unwrap_or(i64::MAX);
        let origin_ns = first_scene_ns.saturating_sub(lead_ns).max(0);
        let mut state = self.lock();
        state.driven = true;
        state.frozen = false;
        state.anchor_elapsed_ns = 0;
        self.boottime_origin_ns.store(origin_ns, Ordering::Release);
        self.monotonic_origin_ns.store(origin_ns, Ordering::Release);
    }

    /// Пошаговый водитель переносит часы к `boottime_ns`; назад часы не ходят.
    pub fn drive_to(&self, boottime_ns: i64) {
        self.jump(boottime_ns);
    }

    /// Сейчас по `BOOTTIME` сцены, нс.
    pub fn boottime_ns(&self) -> i64 {
        self.boottime_origin_ns
            .load(Ordering::Acquire)
            .saturating_add_unsigned(self.elapsed_ns())
    }

    /// Скорость часов, когда они не стоят и не держат стоп-кадр.
    pub fn set_speed(&self, speed: SpeedFactor) {
        self.change(|state| state.speed = speed);
    }

    /// Идти в темпе жизни по этой причине, какой бы ни была скорость.
    pub fn hold_life_pace(&self, reason: LifePaceReason) {
        self.set_life_pace(reason, true);
    }

    /// Причина темпа жизни кончилась.
    pub fn release_life_pace(&self, reason: LifePaceReason) {
        self.set_life_pace(reason, false);
    }

    /// Остановить часы.
    pub fn freeze(&self) {
        self.change(|state| state.frozen = true);
    }

    /// Пустить часы дальше с того же места.
    pub fn unfreeze(&self) {
        self.change(|state| state.frozen = false);
    }

    pub fn is_frozen(&self) -> bool {
        self.lock().frozen
    }

    /// Прыжок вперёд до `boottime_ns`. Прошедшее время не трогает: назад часы не ходят. Отданные водителю часы так не
    /// двигаются: их переносит только он.
    pub fn advance_to(&self, boottime_ns: i64) {
        if !self.lock().driven {
            self.jump(boottime_ns);
        }
    }

    fn jump(&self, boottime_ns: i64) {
        let origin_ns = self.boottime_origin_ns.load(Ordering::Acquire);
        let wanted = u64::try_from(boottime_ns.saturating_sub(origin_ns)).unwrap_or(0);
        let mut state = self.lock();
        let elapsed = state.reanchor();
        state.anchor_elapsed_ns = elapsed.max(wanted);
    }

    fn set_life_pace(&self, reason: LifePaceReason, active: bool) {
        let mut state = self.lock();
        let current = match reason {
            LifePaceReason::Pause => state.paused,
            LifePaceReason::EndOfScene => state.holding_end,
        };
        // Подающий поток говорит об этом на каждом шаге: без смены точка отсчёта не переносится.
        if current == active {
            return;
        }
        state.reanchor();
        match reason {
            LifePaceReason::Pause => state.paused = active,
            LifePaceReason::EndOfScene => state.holding_end = active,
        }
    }

    /// Смена хода без скачка: сначала фиксируется прошедшее по старому темпу.
    fn change(&self, change: impl FnOnce(&mut ClockState)) {
        let mut state = self.lock();
        state.reanchor();
        change(&mut state);
    }

    fn elapsed_ns(&self) -> u64 {
        let state = self.lock();
        // Настоящее время читается под замком: два чтения подряд не могут пойти назад.
        state.elapsed_at(Instant::now())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClockState> {
        // Состояние меняется целиком под замком: чужая паника не оставляет его наполовину записанным.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TimeSource for SceneTime {
    fn instant(&self) -> Instant {
        self.origin + Duration::from_nanos(self.elapsed_ns())
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        Ok(MonotonicNanos::from_nanos(
            self.monotonic_origin_ns
                .load(Ordering::Acquire)
                .saturating_add_unsigned(self.elapsed_ns()),
        ))
    }

    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
        Ok(BoottimeNanos::from_nanos(self.boottime_ns()))
    }

    /// Пока часы идут — остаток, пересчитанный в настоящее время, но не дольше шага перепроверки; стоят — шаг.
    fn real_wait(&self, remaining: Duration) -> Duration {
        let rate = self.lock().rate();
        if rate <= 0.0 {
            return self.recheck;
        }
        let real_seconds = remaining.as_secs_f64() / rate;
        // Сравнение до перевода в `Duration`: огромный остаток не переполнит.
        if real_seconds >= self.recheck.as_secs_f64() {
            self.recheck
        } else {
            Duration::from_secs_f64(real_seconds)
        }
    }
}

#[cfg(test)]
#[path = "scene_time_tests.rs"]
mod tests;
