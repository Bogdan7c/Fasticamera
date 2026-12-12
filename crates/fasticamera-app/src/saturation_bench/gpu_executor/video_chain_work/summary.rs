//! Сводки в работах видеоцепочки (группа `shader_summary_cost`, flight-recorder 01a): видео-хвоста и уровней.
//!
//! Работа выбирает режимы сводок каталога ([`BenchSummaryPlan`]); здесь они переводятся в запросы
//! [`isp_vulkan::video::TailSummary`] и [`isp_vulkan::viewfinder::front_pass::summary::FrontSummary`], строятся
//! двойники пайплайнов (ДО прогрева, чтобы в измеряемых кадрах не было компиляций) и после fence каждого слота сводки
//! собираются в приёмники, выделенные один раз — как это делает продукт.

use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};
use isp_vulkan::video::{TailSummary, TailSummaryCollect, VIDEO_TAIL_SUMMARY_FIELD_NAMES, VideoFastIsp};
use isp_vulkan::viewfinder::front_pass::summary::{FRONT_LEVELS_SUMMARY_FIELD_NAMES, FrontLevelsCollect, FrontSummary};

use super::front::VideoChainFront;
use crate::saturation_bench::catalog::{BenchFrontSummary, BenchSummaryPlan, BenchTailSummary};

/// Состояние сводок одной работы видеоцепочки: хвоста и уровней.
pub(super) struct SummaryRun {
    tail: TailSummaryRun,
    front: FrontSummaryRun,
}

impl SummaryRun {
    /// Переводит режимы каталога в запросы.
    pub(super) fn new(plan: BenchSummaryPlan) -> Result<Self, String> {
        Ok(Self {
            tail: TailSummaryRun::new(plan.tail)?,
            front: FrontSummaryRun::new(plan.front)?,
        })
    }

    /// Запрос хвосту, с которым пишется каждый кадр.
    pub(super) fn request(&self) -> TailSummary {
        self.tail.request()
    }

    /// Запрос переднему проходу / первому проходу шумодава, с которым пишется каждый кадр.
    pub(super) fn front_request(&self) -> FrontSummary {
        self.front.request
    }

    /// Строит двойники пайплайнов хвоста и уровней, если режимы их требуют. Звать до прогрева.
    pub(super) fn prepare(&self, video: &mut VideoFastIsp, front: &mut VideoChainFront) -> Result<(), String> {
        self.tail.prepare(video)?;
        self.front.prepare(front)
    }

    /// После fence слота: собирает сводки кадра (хвоста и уровней).
    pub(super) fn collect_after_fence(
        &mut self,
        video: &mut VideoFastIsp,
        front: &mut VideoChainFront,
        slot: usize,
    ) -> Result<(), String> {
        self.tail.collect_after_fence(video, slot)?;
        self.front.collect_after_fence(front, slot)
    }

    /// Заметка отпечатка строки: что считалось и суммы полей последнего кадра. `None` — сводок нет.
    pub(super) fn digest_note(&self) -> Option<String> {
        match (self.tail.digest_note(), self.front.digest_note()) {
            (Some(tail), Some(front)) => Some(format!("{tail};{front}")),
            (tail, front) => tail.or(front),
        }
    }
}

/// Состояние сводки уровней одной работы видеоцепочки.
struct FrontSummaryRun {
    mode: BenchFrontSummary,
    request: FrontSummary,
    readout: SummaryReadout,
    /// Сколько кадров собрано (`Ready`).
    collected_frames: u64,
}

impl FrontSummaryRun {
    fn new(mode: BenchFrontSummary) -> Result<Self, String> {
        let grid = |side: u32| SummaryGrid::square(side).map_err(|error| error.to_string());
        let request = match mode {
            BenchFrontSummary::Off => FrontSummary::Off,
            BenchFrontSummary::Grid4x4 => FrontSummary::Collect(grid(4)?),
            BenchFrontSummary::Grid16x16 => FrontSummary::Collect(grid(16)?),
        };
        Ok(Self {
            mode,
            request,
            readout: SummaryReadout::new(),
            collected_frames: 0,
        })
    }

    fn prepare(&self, front: &mut VideoChainFront) -> Result<(), String> {
        match self.request {
            FrontSummary::Off => Ok(()),
            FrontSummary::Collect(_) | FrontSummary::VariantWithSummaryDisabled => front.ensure_levels_summary(),
        }
    }

    /// Режим со сбором: «нечего собирать» после записи кадра — ошибка строки (сводка потерялась).
    fn collect_after_fence(&mut self, front: &mut VideoChainFront, slot: usize) -> Result<(), String> {
        if self.request == FrontSummary::Off {
            return Ok(());
        }
        match front.collect_levels_summary(slot, &mut self.readout)? {
            FrontLevelsCollect::Ready(_) => {
                self.collected_frames += 1;
                Ok(())
            }
            FrontLevelsCollect::NothingPending => Err(format!(
                "сводка уровней слота {slot} не собрана: нечего собирать после записи кадра"
            )),
        }
    }

    fn digest_note(&self) -> Option<String> {
        if self.mode == BenchFrontSummary::Off {
            return None;
        }
        let mut note = format!(
            "front_summary={:?};front_summary_frames={}",
            self.mode, self.collected_frames
        );
        for (index, name) in FRONT_LEVELS_SUMMARY_FIELD_NAMES.iter().enumerate() {
            if let Some(total) = self.readout.field_total(index) {
                note.push_str(&format!(";{name}={total}"));
            }
        }
        Some(note)
    }
}

/// Состояние сводки видео-хвоста одной работы видеоцепочки.
struct TailSummaryRun {
    mode: BenchTailSummary,
    request: TailSummary,
    readout: SummaryReadout,
    /// Сколько кадров собрано (`Ready`).
    collected_frames: u64,
}

impl TailSummaryRun {
    /// Переводит режим каталога в запрос хвосту.
    fn new(mode: BenchTailSummary) -> Result<Self, String> {
        let grid = |side: u32| SummaryGrid::square(side).map_err(|error| error.to_string());
        let request = match mode {
            BenchTailSummary::Off => TailSummary::Off,
            BenchTailSummary::DisabledInHeader => TailSummary::VariantWithSummaryDisabled,
            BenchTailSummary::Grid4x4 => TailSummary::Collect(grid(4)?),
            BenchTailSummary::Grid16x16 => TailSummary::Collect(grid(16)?),
        };
        Ok(Self {
            mode,
            request,
            readout: SummaryReadout::new(),
            collected_frames: 0,
        })
    }

    /// Запрос, с которым пишется каждый кадр.
    fn request(&self) -> TailSummary {
        self.request
    }

    /// Строит двойники пайплайнов, если режим их требует. Звать до прогрева.
    fn prepare(&self, video: &mut VideoFastIsp) -> Result<(), String> {
        match self.request {
            TailSummary::Off => Ok(()),
            TailSummary::Collect(_) | TailSummary::VariantWithSummaryDisabled => {
                video.ensure_tail_summary().map_err(|error| error.to_string())
            }
        }
    }

    /// После fence слота: собирает сводку кадра. Режим без сводки ничего не делает; «нечего собирать» в режиме со
    /// сбором — ошибка строки (сводка потерялась), в режиме «выключено в заголовке» — норма.
    fn collect_after_fence(&mut self, video: &mut VideoFastIsp, slot: usize) -> Result<(), String> {
        let collecting = match self.request {
            TailSummary::Off => return Ok(()),
            TailSummary::VariantWithSummaryDisabled => false,
            TailSummary::Collect(_) => true,
        };
        let outcome = video
            .collect_tail_summary(slot, &mut self.readout)
            .map_err(|error| error.to_string())?;
        match (outcome, collecting) {
            (TailSummaryCollect::Ready(_), true) => {
                self.collected_frames += 1;
                Ok(())
            }
            (TailSummaryCollect::NothingPending, false) => Ok(()),
            (TailSummaryCollect::NothingPending, true) => Err(format!(
                "сводка хвоста слота {slot} не собрана: нечего собирать после записи кадра"
            )),
            (TailSummaryCollect::Ready(_), false) => {
                Err(format!("сводка хвоста слота {slot} собрана при выключенном заголовке"))
            }
        }
    }

    /// Заметка отпечатка строки: режим, число собранных кадров и суммы полей последнего кадра (видно на телефоне, что
    /// сводка действительно считалась). `None` — сводки нет.
    fn digest_note(&self) -> Option<String> {
        if self.mode == BenchTailSummary::Off {
            return None;
        }
        let mut note = format!("tail_summary={:?};summary_frames={}", self.mode, self.collected_frames);
        for (index, name) in VIDEO_TAIL_SUMMARY_FIELD_NAMES.iter().enumerate() {
            if let Some(total) = self.readout.field_total(index) {
                note.push_str(&format!(";{name}={total}"));
            }
        }
        Some(note)
    }
}
