//! Счётчик установившегося периода «каждый N-й кадр» (внутренность [`super::StatisticsSchedule`]).

use std::num::NonZeroU32;

/// Итог тика периода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PeriodTick {
    /// По периоду статистика на этом кадре не нужна.
    NotDue,
    /// По периоду статистика нужна, и вот почему.
    Due(DueCause),
}

/// Почему период велел считать статистику на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DueCause {
    /// Очередной кадр установившегося ритма.
    Cadence,
    /// Первый кадр нового потока: «давно не считали» по определению.
    StreamStart,
    /// Кадры спрятаны холодным стартом белой: период отсчитывается заново на каждом.
    HiddenFrames,
}

/// Счётчик кадров после последнего кадра со статистикой.
#[derive(Debug, Clone, Copy)]
pub(super) struct PeriodCounter {
    every_n_frames: NonZeroU32,
    /// Сколько кадров прошло после последнего кадра со статистикой.
    frames_since_statistics: u32,
}

impl PeriodCounter {
    /// Период «каждый N-й кадр» (1 — на каждом).
    pub(super) fn new(every_n_frames: NonZeroU32) -> Self {
        Self {
            every_n_frames,
            frames_since_statistics: 0,
        }
    }

    /// Установившийся период.
    pub(super) fn every_n_frames(&self) -> NonZeroU32 {
        self.every_n_frames
    }

    /// Меняет установившийся период на ходу. Счётчик кадров НЕ сбрасывается: следующий замер придёт ровно через
    /// новый период после последнего посчитанного кадра, а если с него уже прошло больше нового периода (период
    /// уменьшили) — на ближайшем же кадре, то есть не позже нового периода и без лишнего замера «про запас».
    pub(super) fn set_every_n_frames(&mut self, every_n_frames: NonZeroU32) {
        self.every_n_frames = every_n_frames;
    }

    /// Новый поток: первый кадр обязан дать статистику при ЛЮБОМ периоде, в том числе заданном уже после
    /// перезапуска (поэтому «давно не считали» — максимум, а не текущий период).
    pub(super) fn restart(&mut self) {
        self.frames_since_statistics = u32::MAX;
    }

    /// Решение для очередного кадра. `frames_hidden` — кадры спрятаны холодным стартом: статистика нужна на
    /// каждом, а период отсчитывается заново от последнего такого кадра.
    ///
    /// Причину «пора» называет тот же счётчик, что и решает (решение и причина не расходятся): скрытые кадры, первый кадр
    /// нового потока (`restart`) или обычный ритм периода.
    pub(super) fn tick(&mut self, frames_hidden: bool) -> PeriodTick {
        let after_restart = self.frames_since_statistics == u32::MAX;
        if frames_hidden {
            self.frames_since_statistics = 0;
            PeriodTick::Due(DueCause::HiddenFrames)
        } else if after_restart {
            self.frames_since_statistics = 0;
            PeriodTick::Due(DueCause::StreamStart)
        } else if self.frames_since_statistics.saturating_add(1) >= self.every_n_frames.get() {
            self.frames_since_statistics = 0;
            PeriodTick::Due(DueCause::Cadence)
        } else {
            self.frames_since_statistics += 1;
            PeriodTick::NotDue
        }
    }
}
