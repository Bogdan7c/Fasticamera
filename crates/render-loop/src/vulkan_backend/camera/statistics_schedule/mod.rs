//! Расписание статистики кадра на GPU: единственный владелец решения «считать ли её на этом кадре».
//!
//! Стадия статистики стоит заметного тока (≈ 55 мА из ≈ 119 мА ISP, 07a), поэтому считается не на каждом кадре.
//! Статистика нужна не «сама по себе», а потребителям (сегодня один — наш AE), и решает здесь один владелец:
//! * потребитель **заявляет потребность** ([`StatisticsDemand`]), а не включает стадию сам;
//! * расписание ([`StatisticsSchedule`]) сводит заявки, период и «кадры скрыты холодным стартом» в решение
//!   кадра ([`StatisticsDecision`]): считать ли на GPU и кому отдать результат;
//! * нет потребителей — стадия не считается вовсе;
//! * новый поток камеры — расписание начинается заново, первый кадр обязан дать статистику.
//!
//! От цвета потока (нейтрали камеры, калибровки) расписание НЕ зависит: поток без цветовой калибровки не должен
//! слепить экспозицию.
//!
//! # Как добавить второго потребителя
//! Новое поле в [`StatisticsNeeds`] (его потребность) и новое поле/метод `*_receives` в [`StatisticsDecision`]
//! (ему отдавать результат); `decide` сводит потребности в одном месте, соседей править не нужно.
//!
//! # Инварианты
//! 1. `Compute` ⇒ хотя бы один потребитель заявил потребность на этом кадре.
//! 2. Потребитель получает результат только на кадрах, где стадия посчитана.
//! 3. Период ведёт собственный ритм: кадры, форсированные требованием AE «каждый кадр», счётчик НЕ сбрасывают
//!    (он тикает на них как на обычных, холодный старт замера не меняет установившийся ритм); скрытые кадры —
//!    сбрасывают. Кадры без потребителя не тикают вовсе.
//! 4. Смена периода на ходу ([`StatisticsSchedule::set_period`]) счётчик не трогает: следующий замер — не позже нового
//!    периода от последнего посчитанного кадра.

mod period;

use std::num::NonZeroU32;
use std::sync::Arc;

use camera_contract::frame_passport::{RawFramePassport, StreamPassport};

use self::period::{DueCause, PeriodCounter, PeriodTick};
use super::pipelines::IspPresentation;
use crate::viewfinder::StatisticsDiagnostics;

/// Нужна ли статистика на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsPlan {
    /// Включить стадию статистики в проходе ISP.
    Compute,
    /// Пропустить стадию: оценка свежая достаточно.
    Skip,
}

/// Чего хочет AE от статистики на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsDemand {
    /// Нужна на каждом кадре (холодный старт замера, предвспышка): оценка сцены ещё не получена или кадры
    /// считает движок снимков. Причину называет сам AE: расписание лишь переносит её в вердикт кадра.
    EveryFrame(EveryFrameReason),
    /// Довольствуется установившимся периодом («каждый N-й кадр»).
    Periodic,
}

/// Почему AE просит статистику на каждом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EveryFrameReason {
    /// Оценки сцены ещё нет (холодный старт замера).
    ColdStart,
    /// Идёт предвспышка.
    Preflash,
    /// Несколько кадров после предвспышки (покадровая лента вокруг кадра со светодиодом).
    AfterPreflash,
}

/// Почему статистика на кадре посчитана.
///
/// Причин на кадре может быть несколько; называется одна по порядку: предвспышка, после предвспышки, скрытые кадры
/// холодного старта белой, первый кадр потока, холодный старт замера, ритм периода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsReason {
    /// Очередной кадр периода замера.
    Periodic,
    /// AE ждёт первую оценку сцены.
    ColdStart,
    /// Кадры скрыты холодным стартом белой.
    ColdStartCover,
    /// Первый кадр нового потока.
    StreamStart,
    /// Идёт предвспышка.
    Preflash,
    /// Кадры после предвспышки.
    AfterPreflash,
}

/// Вердикт расписания для кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsVerdict {
    /// Статистика посчитана.
    Computed(StatisticsReason),
    /// Потребитель есть, но кадр не очередной в периоде.
    SkippedByPeriod,
    /// Потребителей нет.
    NotNeeded,
}

/// Спрятан ли кадр от показа холодным стартом белой. Пока кадры спрятаны, статистика идёт на каждом из них:
/// иначе скрытие затянулось бы на лишние кадры (замер AE двигает схождение экспозиции, от неё зависит ответ).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColdStartCover {
    /// Кадры показываются.
    Showing,
    /// Кадры обрабатываются, но не показываются.
    HidingFrames,
}

impl ColdStartCover {
    /// Покрытие по решению белой о показе кадра.
    pub fn of_presentation(presentation: IspPresentation) -> Self {
        match presentation {
            IspPresentation::Show => Self::Showing,
            IspPresentation::HideUntilColorKnown => Self::HidingFrames,
        }
    }
}

/// Потребности потребителей на кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatisticsNeeds {
    /// Потребность AE; `None` — AE на потоке рендера выключен (вендорский AE или его нет).
    pub auto_exposure: Option<StatisticsDemand>,
    /// Спрятан ли кадр холодным стартом.
    pub cover: ColdStartCover,
}

/// Решение для одного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatisticsDecision {
    /// Включать ли стадию статистики в проход ISP этого кадра.
    pub gpu: StatisticsPlan,
    /// Вердикт с причиной: то же решение, названное словами (его берёт журнал, E21: другого источника нет).
    pub verdict: StatisticsVerdict,
    /// Установившийся период, с которым принято решение (1 — на каждом кадре).
    pub period: NonZeroU32,
}

impl StatisticsDecision {
    /// Отдавать ли посчитанную статистику AE: ему годится любой посчитанный кадр.
    pub fn ae_receives(self) -> bool {
        self.gpu == StatisticsPlan::Compute
    }
}

/// Расписание статистики одной сессии показа (см. модуль).
#[derive(Debug)]
pub struct StatisticsSchedule {
    period: PeriodCounter,
    /// Поток, на котором расписание идёт сейчас: смена потока начинает его заново.
    stream: Option<Arc<StreamPassport>>,
    requested: u64,
    skipped_by_period: u64,
}

impl StatisticsSchedule {
    /// Расписание с установившимся периодом «каждый N-й кадр» (1 — на каждом).
    pub fn new(every_n_frames: NonZeroU32) -> Self {
        Self {
            period: PeriodCounter::new(every_n_frames),
            stream: None,
            requested: 0,
            skipped_by_period: 0,
        }
    }

    /// Решение для нового кадра камеры (вызывать один раз на каждый НОВЫЙ обработанный кадр).
    pub fn decide(&mut self, passport: &RawFramePassport, needs: StatisticsNeeds) -> StatisticsDecision {
        self.follow_stream(passport);
        let period = self.period.every_n_frames();
        // Нет потребителей: стадия не считается, период не тикает (отсчитывать нечего).
        let Some(auto_exposure) = needs.auto_exposure else {
            return StatisticsDecision {
                gpu: StatisticsPlan::Skip,
                verdict: StatisticsVerdict::NotNeeded,
                period,
            };
        };
        // Период тикает на каждом кадре с потребителем; скрытые кадры сбрасывают его на «посчитано».
        let tick = self.period.tick(needs.cover == ColdStartCover::HidingFrames);
        let verdict = verdict_of(auto_exposure, tick);
        let gpu = match verdict {
            StatisticsVerdict::Computed(_) => StatisticsPlan::Compute,
            StatisticsVerdict::SkippedByPeriod | StatisticsVerdict::NotNeeded => StatisticsPlan::Skip,
        };
        match gpu {
            StatisticsPlan::Compute => self.requested += 1,
            StatisticsPlan::Skip => self.skipped_by_period += 1,
        }
        StatisticsDecision { gpu, verdict, period }
    }

    /// Меняет установившийся период на ходу (настройка «Metering Rate», FR39).
    ///
    /// Счётчик кадров не сбрасывается, чтобы смена не давала лишний замер: следующий замер приходит не позже нового
    /// периода, считая от последнего посчитанного кадра (период уменьшили — замер уже на ближайшем кадре, увеличили —
    /// через новый период от последнего замера). Принудительные «каждый кадр» (холодный старт, вспышка, укрытие белого)
    /// от периода не зависят и смены не замечают; новый поток по-прежнему начинается с замера.
    ///
    /// Побочные эффекты периода 15 при 60 к/с: 4 замера в секунду, медленнее постоянной времени фото (0,15 с) —
    /// экспозиция подстраивается ступенями (это выбор владельца), а подтверждение смены сцены
    /// (`scene_change.confirm_frames = 3` замера) растягивается до ≈ 0,75 с.
    pub fn set_period(&mut self, every_n_frames: NonZeroU32) {
        self.period.set_every_n_frames(every_n_frames);
    }

    /// Диагностика расписания.
    pub fn diagnostics(&self) -> StatisticsDiagnostics {
        StatisticsDiagnostics {
            every_n_frames: self.period.every_n_frames().get(),
            requested: self.requested,
            skipped_by_period: self.skipped_by_period,
        }
    }

    /// Начало RAW-сцены (E99): счётчик периода начинается заново, как на новом потоке, — первый кадр сцены обязан дать
    /// статистику при любом периоде. Установившийся период (настройка «Metering Rate») и счётчики диагностики остаются.
    pub fn restart_for_scene_start(&mut self) {
        self.period.restart();
    }

    /// Новый поток камеры — расписание начинается заново (первый кадр обязан дать статистику).
    fn follow_stream(&mut self, passport: &RawFramePassport) {
        if self
            .stream
            .as_ref()
            .is_some_and(|stream| Arc::ptr_eq(stream, &passport.stream))
        {
            return;
        }
        self.stream = Some(Arc::clone(&passport.stream));
        self.period.restart();
    }
}

/// Сводит заявку AE и тик периода в вердикт кадра. Единственное место, где решается, считать ли статистику, и
/// называется причина (решение и его причина не могут разойтись).
fn verdict_of(demand: StatisticsDemand, tick: PeriodTick) -> StatisticsVerdict {
    use StatisticsReason::{AfterPreflash, ColdStart, ColdStartCover, Periodic, Preflash, StreamStart};
    // Предвспышка перебивает всё: движку снимков нужен каждый кадр.
    if let StatisticsDemand::EveryFrame(reason) = demand {
        match reason {
            EveryFrameReason::Preflash => return StatisticsVerdict::Computed(Preflash),
            EveryFrameReason::AfterPreflash => return StatisticsVerdict::Computed(AfterPreflash),
            EveryFrameReason::ColdStart => {}
        }
    }
    match (tick, demand) {
        (PeriodTick::Due(DueCause::HiddenFrames), _) => StatisticsVerdict::Computed(ColdStartCover),
        (PeriodTick::Due(DueCause::StreamStart), _) => StatisticsVerdict::Computed(StreamStart),
        (_, StatisticsDemand::EveryFrame(_)) => StatisticsVerdict::Computed(ColdStart),
        (PeriodTick::Due(DueCause::Cadence), StatisticsDemand::Periodic) => StatisticsVerdict::Computed(Periodic),
        (PeriodTick::NotDue, StatisticsDemand::Periodic) => StatisticsVerdict::SkippedByPeriod,
    }
}

#[cfg(test)]
mod tests;
