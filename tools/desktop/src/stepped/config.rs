//! Пределы пошаговых прогонов и сравнения из `tools/desktop/config/tool.json`.
//!
//! Пределы водителя — страховка от зависания: на исправный прогон они не влияют, поэтому в отпечаток не входят.

use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use desktop_platform::recorder::FreeSpace;
use desktop_platform::stepping::DriverLimits;
use desktop_platform::vsync::RefreshRate;
use serde::Deserialize;
use shell_contract::turns::table::TurnLimits;

use crate::compare::CompareOptions;

/// Секция `stepping`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteppingConfig {
    /// Такт экрана, миллигерц. Входит в результат: от него зависит, какие кадры попали на экран.
    pub refresh_millihertz: NonZeroU32,
    /// Сколько места под запись видит приложение, ГиБ. Настоящее место на диске меняется само по себе, а приложение по
    /// нему решает и рисует. Тоже входит в результат.
    pub free_space_gib: NonZeroU32,
    /// Сколько НАСТОЯЩИХ секунд один поток может не возвращать ход (сюда попадает сборка шейдеров).
    pub longest_turn_s: NonZeroU32,
    /// Сколько кругов подряд потоки могут будить друг друга на стоящих часах.
    pub most_rounds: NonZeroU32,
    /// Сколько времени сцены приложение может не брать кадры.
    pub longest_starvation_ms: NonZeroU32,
    /// Сколько времени сцены может длиться одно поручение (сборка, остановка записи, команда агента).
    pub longest_job_ms: NonZeroU32,
    /// На сколько двигать часы, пока такта экрана ещё нет.
    pub step_without_ticks_us: NonZeroU32,
    /// Сколько времени сцены может занять подготовка: вход в режим, взвод видео, старт записи.
    pub longest_preparation_ms: NonZeroU32,
    /// Сколько тиков экрана дать приложению после последнего кадра, чтобы он успел показаться. Входит в результат.
    pub ticks_after_material: NonZeroU32,
}

/// Секция `frame_export`: выгрузка кадров без потерь. На результат прогона не влияет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameExportConfig {
    /// Сколько картинок может ждать записи на диск; дальше ждёт рендер (кадр 4K — 33 МБ).
    pub queue_pictures: NonZeroUsize,
    /// На сколько кадров материала картинка кодера может отстать от подачи.
    pub picture_lag_frames: NonZeroU32,
    /// Сколько потоков сжимают PNG после прогона.
    pub png_threads: NonZeroUsize,
}

impl SteppingConfig {
    /// Пределы для водителя.
    pub fn limits(&self) -> DriverLimits {
        DriverLimits {
            turns: TurnLimits {
                longest_turn: Duration::from_secs(self.longest_turn_s.get().into()),
                most_rounds: self.most_rounds.get(),
            },
            longest_starvation: Duration::from_millis(self.longest_starvation_ms.get().into()),
            longest_job: Duration::from_millis(self.longest_job_ms.get().into()),
            step_without_ticks: Duration::from_micros(self.step_without_ticks_us.get().into()),
        }
    }

    /// Такт экрана.
    pub fn refresh_rate(&self) -> RefreshRate {
        RefreshRate::from_non_zero(self.refresh_millihertz)
    }

    /// Место под запись.
    pub fn free_space(&self) -> FreeSpace {
        FreeSpace::Declared(u64::from(self.free_space_gib.get()) << 30)
    }

    /// Предел подготовки по часам сцены.
    pub fn longest_preparation(&self) -> Duration {
        Duration::from_millis(self.longest_preparation_ms.get().into())
    }
}

/// Секция `compare`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareConfig {
    /// Сколько расхождений перечислять поимённо.
    pub listed_divergences: usize,
    /// На сколько строк запись журнала может отстать от своего места.
    pub reorder_window: NonZeroUsize,
}

impl CompareConfig {
    /// Параметры сравнителя.
    pub fn options(&self) -> CompareOptions {
        CompareOptions {
            listed_divergences: self.listed_divergences,
            reorder_window: self.reorder_window,
        }
    }
}

/// Секция `interference`: насколько сильно мешать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterferenceConfig {
    /// Задержка чтения каждого кадра сцены.
    pub read_delay_ms: NonZeroU32,
}
