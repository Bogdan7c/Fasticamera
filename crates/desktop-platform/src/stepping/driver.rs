//! Водитель: ведёт собранное приложение от события к событию.
//!
//! # Что он знает
//! Только намерения частей: «ближайший кадр», «подай кадр», «тик», «дождись тишины». Из чего состоит шаг рендера,
//! сколько у приложения потоков и что они делают, водитель не знает.
//!
//! # Поручения
//! Всё, что приложение делает по просьбе снаружи и чего приходится ждать (сборка, снимок экрана, вход в режим,
//! остановка), выполняется поручением ([`StepDriver::run_job`]): это ещё один поток за тем же столом. Сам водитель
//! ждать приложение не может — без его ходов оно стоит.

use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use camera_source::stepping::{MaterialFrame, NothingDue, OrderOutcome, SteppedFeed, UpcomingFrame};
use shell_contract::clock::BoottimeNanos;
use shell_contract::time_source::{SharedTimeSource, TimeReadError};
use shell_contract::turns::table::{DismissOnDrop, TurnError, TurnLimits, TurnTable};

use super::order::{FRAME_STEP_ORDER, StepStage};
use super::pace::{Pacer, StepPace};
use crate::vsync::StepTicks;

/// Имя поручения, в котором действует человек.
const HUMAN_JOB: &str = "human-actions";

/// Пределы водителя: страховка от зависания. На результат прогона не влияют — только на то, когда признать сбой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverLimits {
    /// Пределы очереди ходов.
    pub turns: TurnLimits,
    /// Сколько времени СЦЕНЫ приложение может не просить кадров или не забирать их.
    pub longest_starvation: Duration,
    /// Сколько времени СЦЕНЫ может длиться одно поручение.
    pub longest_job: Duration,
    /// На сколько двигать часы, пока такта экрана ещё нет (сборка приложения ждёт срока).
    pub step_without_ticks: Duration,
}

/// Откуда берутся действия человека.
pub trait HumanInput: Send + Sync {
    /// Совершает действия, которым место перед кадром `upcoming`; возвращает, сколько их было. Зовётся поручением:
    /// внутри можно ждать ответа приложения.
    fn act_before(&self, upcoming: MaterialFrame) -> usize;
}

/// Человека нет: действия отключены.
#[derive(Debug, Clone, Copy, Default)]
pub struct NobodyActs;

impl HumanInput for NobodyActs {
    fn act_before(&self, _upcoming: MaterialFrame) -> usize {
        0
    }
}

/// Почему водитель остановился.
#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// Потоки приложения не пришли к тишине.
    #[error(transparent)]
    Turns(#[from] TurnError),
    /// Часы не прочитались.
    #[error(transparent)]
    Clock(#[from] TimeReadError),
    /// Приложение слишком долго не просит или не забирает кадры.
    #[error("пошаговый водитель: приложение {0:?} времени сцены не берёт кадры")]
    Starved(Duration),
    /// Заказ кадра потерялся внутри источника.
    #[error("пошаговый водитель: кадр {index} не подан: {outcome:?}")]
    FrameNotDelivered {
        /// Номер кадра материала.
        index: u64,
        /// Что ответил источник.
        outcome: OrderOutcome,
    },
    /// Источник отказался от кадра, о котором только что сказал сам.
    #[error(transparent)]
    NothingDue(#[from] NothingDue),
    /// Двигать нечего: кадров нет, такта нет.
    #[error("пошаговый водитель: ни кадра, ни такта экрана — время стоит")]
    NothingToDrive,
    /// Поток поручения не создан.
    #[error("пошаговый водитель: поток поручения не создан: {0}")]
    JobThread(#[from] std::io::Error),
    /// Поручение упало паникой.
    #[error("пошаговый водитель: поручение «{0}» упало")]
    JobPanicked(&'static str),
    /// Поручение не кончилось.
    #[error("пошаговый водитель: поручение «{job}» не кончилось за {limit:?} времени сцены")]
    JobTooLong {
        /// Имя поручения.
        job: &'static str,
        /// Предел.
        limit: Duration,
    },
}

/// Что сделал один шаг.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// Подан кадр материала.
    Frame(MaterialFrame),
    /// Кадр не прочитался и пропущен (потеря названа источником).
    FrameUnreadable(MaterialFrame),
    /// Тик экрана.
    Tick,
    /// Кадру нет места у приложения: он ждёт ближайшего тика.
    NoRoom,
    /// Кадр ушёл, но приложение его уже не ждало: камеру остановили или перенастроили в тот же миг. На телефоне такие
    /// кадры теряются так же; потерю называет журнал.
    FrameLost(MaterialFrame),
    /// Действие человека сменило то, что подаётся следующим (другая камера, новый поток): кадр выбирается заново.
    Reconsidered,
    /// Материал кончился.
    Finished,
}

/// Итоги прогона.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StepTotals {
    /// Кадров подано.
    pub frames: u64,
    /// Кадров не прочиталось.
    pub unreadable: u64,
    /// Кадров ушло в остановленную камеру.
    pub lost: u64,
    /// Тиков экрана.
    pub ticks: u64,
    /// Сколько раз кадр ждал места у приложения.
    pub waits_for_room: u64,
    /// Действий человека совершено.
    pub human_actions: u64,
}

/// Кто сейчас действует за человека: в подготовке — никто, иначе действия сцены попали бы на стоп-кадр.
#[derive(Clone)]
enum Hands {
    Down,
    Acting(Arc<dyn HumanInput>),
}

impl Debug for Hands {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Down => "Down",
            Self::Acting(_) => "Acting",
        })
    }
}

/// Пошаговый водитель одного приложения.
pub struct StepDriver {
    table: Arc<TurnTable>,
    /// Брошенный водитель (ошибка, паника) отпускает приложение: иначе его нельзя было бы закрыть.
    _dismiss: DismissOnDrop,
    feed: Arc<dyn SteppedFeed>,
    time: SharedTimeSource,
    limits: DriverLimits,
    ticks: Option<TickGrid>,
    pace: Pacer,
    hands: Hands,
    /// Кадру не хватило места: до тика заказывать его снова бесполезно.
    waits_for_tick: bool,
    /// С какого момента сцены приложение не берёт кадры.
    starving_since: Option<BoottimeNanos>,
    totals: StepTotals,
}

/// Сетка тиков: следующий момент держит водитель, чтобы сравнивать его со сроком кадра.
struct TickGrid {
    ticks: StepTicks,
    next_at: BoottimeNanos,
}

impl StepDriver {
    /// Водитель над источником, который уже отдал темп (`SteppedFeed::take_control`). `time` — часы этого источника.
    pub fn new(feed: Arc<dyn SteppedFeed>, time: SharedTimeSource, limits: DriverLimits, pace: StepPace) -> Self {
        let table = TurnTable::new(Arc::clone(&time), limits.turns);
        Self {
            _dismiss: DismissOnDrop(Arc::clone(&table)),
            table,
            feed,
            time,
            limits,
            ticks: None,
            pace: Pacer::new(pace),
            hands: Hands::Down,
            waits_for_tick: false,
            starving_since: None,
            totals: StepTotals::default(),
        }
    }

    /// Подключает такт экрана собранного приложения: первый тик — через период от «сейчас».
    ///
    /// # Errors
    /// Часы не прочитались.
    pub fn attach_ticks(&mut self, ticks: StepTicks) -> Result<(), DriverError> {
        let next_at = later(self.time.boottime()?, ticks.period());
        self.ticks = Some(TickGrid { ticks, next_at });
        Ok(())
    }

    /// С этого момента перед каждым кадром материала действует `human`.
    pub fn let_act(&mut self, human: Arc<dyn HumanInput>) {
        self.hands = Hands::Acting(human);
    }

    /// Действия человека больше не подаются.
    pub fn stop_acting(&mut self) {
        self.hands = Hands::Down;
    }

    /// Меняет скорость прохождения шагов.
    pub fn set_pace(&mut self, pace: StepPace) {
        self.pace = Pacer::new(pace);
    }

    /// Итоги с начала или с последнего [`Self::restart_totals`].
    pub fn totals(&self) -> StepTotals {
        self.totals
    }

    /// Начинает считать итоги заново: подготовка кончилась.
    pub fn restart_totals(&mut self) {
        self.totals = StepTotals::default();
    }

    /// «Сейчас» сцены.
    ///
    /// # Errors
    /// Часы не прочитались.
    pub fn now(&self) -> Result<BoottimeNanos, DriverError> {
        Ok(self.time.boottime()?)
    }

    /// Часы, по которым живёт приложение.
    pub fn time(&self) -> &SharedTimeSource {
        &self.time
    }

    /// Один шаг: ближайшее событие — кадр или тик — со всеми последствиями.
    ///
    /// # Errors
    /// [`DriverError`]: приложение застряло, не берёт кадры или шагать нечем.
    pub fn step(&mut self) -> Result<StepOutcome, DriverError> {
        self.table.settle()?;
        let upcoming = self.feed.upcoming();
        if upcoming == UpcomingFrame::Finished {
            return Ok(StepOutcome::Finished);
        }
        let due = match upcoming {
            UpcomingFrame::Due { at, frame, .. } if !self.waits_for_tick => Some((at, frame)),
            _ => None,
        };
        let tick_at = self.ticks.as_ref().map(|grid| grid.next_at);
        match (due, tick_at) {
            // Одновременно — сначала кадр: тик покажет уже его.
            (Some((at, frame)), tick) if tick.is_none_or(|tick| at <= tick) => self.frame_step(at, frame),
            (_, Some(at)) => self.tick_step(at),
            (_, None) => Err(DriverError::NothingToDrive),
        }
    }

    /// Только тик, даже если кадр ждёт: материал кончился, а приложению надо дожить (остановка записи, анимация).
    ///
    /// # Errors
    /// Как у [`Self::step`].
    pub fn step_tick(&mut self) -> Result<StepOutcome, DriverError> {
        self.table.settle()?;
        let at = self
            .ticks
            .as_ref()
            .map(|grid| grid.next_at)
            .ok_or(DriverError::NothingToDrive)?;
        self.tick_step(at)
    }

    /// Выполняет поручение на потоке за столом и ведёт приложение, пока оно не кончится: сначала на стоящих часах,
    /// потом — шаг за шагом (поручение может ждать кадра или срока).
    ///
    /// # Errors
    /// [`DriverError`]: поручение упало или не кончилось за предел.
    pub fn run_job<Output, Job>(&mut self, name: &'static str, job: Job) -> Result<Output, DriverError>
    where
        Job: FnOnce() -> Output + Send + 'static,
        Output: Send + 'static,
    {
        let thread = self.table.spawn(name, job)?;
        let started = self.time.boottime()?;
        loop {
            self.table.settle()?;
            if thread.is_finished() {
                break;
            }
            if elapsed(started, self.time.boottime()?) > self.limits.longest_job {
                return Err(DriverError::JobTooLong {
                    job: name,
                    limit: self.limits.longest_job,
                });
            }
            if self.ticks.is_none() {
                self.move_clock(later(self.time.boottime()?, self.limits.step_without_ticks));
            } else if self.step()? == StepOutcome::Finished {
                self.step_tick()?;
            }
        }
        thread.join().map_err(|_| DriverError::JobPanicked(name))
    }

    /// Отпускает приложение: дальше его потоки живут сами. Зовётся после остановки приложения или при сбое.
    pub fn dismiss(&self) {
        self.table.dismiss();
    }

    fn frame_step(&mut self, at: BoottimeNanos, frame: MaterialFrame) -> Result<StepOutcome, DriverError> {
        for stage in FRAME_STEP_ORDER {
            // Предыдущая стадия могла остановить или перенастроить камеру: заказывать надо то, что подаётся сейчас.
            if stage == StepStage::Sensors && !self.is_still_next(at, frame) {
                return Ok(StepOutcome::Reconsidered);
            }
            match stage {
                StepStage::ClockAndDeadlines => self.move_clock(at),
                StepStage::HumanActions => self.let_human_act(frame)?,
                StepStage::Sensors => self.feed.deliver_sensors(),
                StepStage::FrameWithResult => self.feed.order_frame()?,
            }
            self.table.settle()?;
        }
        match self.feed.last_order() {
            OrderOutcome::Delivered { .. } => {
                self.totals.frames += 1;
                self.starving_since = None;
                Ok(StepOutcome::Frame(frame))
            }
            OrderOutcome::Unreadable => {
                self.totals.unreadable += 1;
                Ok(StepOutcome::FrameUnreadable(frame))
            }
            OrderOutcome::NoRoom => {
                self.totals.waits_for_room += 1;
                self.waits_for_tick = true;
                self.note_starvation(at)?;
                Ok(StepOutcome::NoRoom)
            }
            OrderOutcome::Lost => {
                self.totals.lost += 1;
                Ok(StepOutcome::FrameLost(frame))
            }
            outcome @ (OrderOutcome::Pending | OrderOutcome::NotOrdered) => Err(DriverError::FrameNotDelivered {
                index: frame.index,
                outcome,
            }),
        }
    }

    /// Собирается ли источник подать всё тот же кадр в тот же срок.
    fn is_still_next(&self, at: BoottimeNanos, frame: MaterialFrame) -> bool {
        matches!(
            self.feed.upcoming(),
            UpcomingFrame::Due { at: due, frame: next, .. } if due == at && next == frame
        )
    }

    fn tick_step(&mut self, at: BoottimeNanos) -> Result<StepOutcome, DriverError> {
        self.move_clock(at);
        self.table.settle()?;
        if let Some(grid) = &mut self.ticks {
            grid.ticks.tick();
            grid.next_at = later(at, grid.ticks.period());
        }
        self.table.settle()?;
        self.waits_for_tick = false;
        self.totals.ticks += 1;
        if self.feed.upcoming() == UpcomingFrame::NotRequested {
            self.note_starvation(at)?;
        }
        Ok(StepOutcome::Tick)
    }

    fn move_clock(&mut self, at: BoottimeNanos) {
        self.pace.wait_for(at);
        self.feed.advance_clock(at);
    }

    fn let_human_act(&mut self, upcoming: MaterialFrame) -> Result<(), DriverError> {
        let Hands::Acting(human) = self.hands.clone() else {
            return Ok(());
        };
        // Поручение на стоящих часах: действие обязано уложиться до кадра, поэтому шагать, пока оно идёт, нельзя.
        let thread = self.table.spawn(HUMAN_JOB, move || human.act_before(upcoming))?;
        self.table.settle()?;
        if !thread.is_finished() {
            return Err(DriverError::JobTooLong {
                job: HUMAN_JOB,
                limit: Duration::ZERO,
            });
        }
        let acted = thread.join().map_err(|_| DriverError::JobPanicked(HUMAN_JOB))?;
        self.totals.human_actions += u64::try_from(acted).unwrap_or(u64::MAX);
        Ok(())
    }

    fn note_starvation(&mut self, at: BoottimeNanos) -> Result<(), DriverError> {
        let since = *self.starving_since.get_or_insert(at);
        let starving = elapsed(since, at);
        if starving > self.limits.longest_starvation {
            return Err(DriverError::Starved(starving));
        }
        Ok(())
    }
}

fn later(moment: BoottimeNanos, by: Duration) -> BoottimeNanos {
    let by = i64::try_from(by.as_nanos()).unwrap_or(i64::MAX);
    BoottimeNanos::from_nanos(moment.as_nanos().saturating_add(by))
}

pub(super) fn elapsed(from: BoottimeNanos, to: BoottimeNanos) -> Duration {
    Duration::from_nanos(u64::try_from(to.as_nanos().saturating_sub(from.as_nanos())).unwrap_or(0))
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
