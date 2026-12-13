//! Отчёт повтора и его машинная форма (`--json`).
//!
//! # Схема `--json` (версия 1)
//!
//! ```text
//! {
//!   "schema": 1,
//!   "mode": "verify" | "tune",
//!   "verdict": "match" | "tuned" | "mismatch" | "input_incomplete" | "nothing_to_compare",
//!   "exit_code": 0 | 1 | 2,
//!   "tolerances": { "angle_rad", "ratio", "rate_rad_s", "pixels" },
//!   "policy": { "warm_up_past_ns", "memory": "from_journal" | "disabled" },
//!   "journal": { "footer_present", "truncated_tail", "schema", "layers", "stab_full_grid", "skipped_lines",
//!                "gyro_samples", "gyro_holes", "lane_losses": [{ "t_ns", "count" }] },
//!   "instances": [ {
//!     "instance", "mode", "algorithm_version", "start": "instance_start" | "mid_run",
//!     "config_overridden", "config_changed_during_life",
//!     "first_pushed": { "frame_id", "seq", "sensor_ns" },
//!     "first_comparable": { "frame_id", "seq", "sensor_ns" } | null,
//!     "counts": { ... счётчики вызовов ... },
//!     "frames": { "recorded", "replayed", "compared", "matched", "mismatched", "missing_in_replay",
//!                 "without_input", "missing_in_journal", "unrecorded_tail" },
//!     "worst": [ { "quantity", "tolerance", "max_diff", "frame_id", "exceeded_frames" } ],
//!     "worst_frames": [ { "frame_id", "seq", "sensor_ns", "diffs": {..}, "exceeded": [..], "flags": [..] } ],
//!     "push": { "compared", "mismatched", "skipped_without_gyro_history", "gyro_input_differs", "first_mismatch": {..} | null,
//!               "mismatches": { "total", "items": [..] } },
//!     "input_gaps": { "lane_lost_records", "unexplained_gyro_holes": { "total", "items": [{ "from_ns", "to_ns",
//!                     "first_frame_id" }] }, "gyro_window_differs": { .. }, "frames_without_input": { .. },
//!                     "frames_missing_in_journal": { .. } },
//!     "verdict"
//!   } ]
//! }
//! ```
//!
//! Число с плавающей точкой, которое не конечно (`∞` у разности «есть значение против нет»), в JSON пишется
//! `null`.

use frame_journal::record::StabMode;
use serde::Serialize;

use crate::compare::{FrameComparison, PushComparison, Quantity};
use crate::engine::{ReplayCounts, StartKind};
use crate::gyro_pool::GyroHole;
use crate::journal_log::LaneLoss;
use crate::policy::{MemoryRestore, ReplayMode};
use crate::tolerances::Tolerances;
use crate::verdict::Verdict;

/// Версия схемы `--json`.
pub const REPORT_SCHEMA: u32 = 1;

/// Сколько элементов списка хранится в отчёте (остальные только считаются).
pub const LIST_LIMIT: usize = 20;

/// Список с общим числом: в отчёте хранятся первые элементы, остальные только считаются.
#[derive(Debug, Clone, Serialize)]
pub struct Limited<T> {
    /// Сколько всего.
    pub total: usize,
    /// Первые элементы (не больше [`LIST_LIMIT`]).
    pub items: Vec<T>,
}

impl<T> Default for Limited<T> {
    fn default() -> Self {
        Self {
            total: 0,
            items: Vec::new(),
        }
    }
}

impl<T> Limited<T> {
    /// Добавляет элемент; сверх лимита только считает.
    pub fn push(&mut self, item: T) {
        self.total += 1;
        if self.items.len() < LIST_LIMIT {
            self.items.push(item);
        }
    }

    /// Пуст ли список.
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

/// Ссылка на кадр журнала.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct FrameRef {
    pub frame_id: u64,
    pub seq: u64,
    pub sensor_ns: i64,
}

/// Сколько кадров в каком состоянии.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct FrameCounts {
    /// Записей `stab_frame` в журнале.
    pub recorded: usize,
    /// Выходных кадров повтора.
    pub replayed: usize,
    /// Сравнено (после прогрева, есть запись телефона).
    pub compared: usize,
    /// Из сравненных — совпало.
    pub matched: usize,
    /// Из сравненных — не совпало.
    pub mismatched: usize,
    /// Записано телефоном после прогрева, а повтор такого кадра не выдал.
    pub missing_in_replay: usize,
    /// Записан `stab_frame`, а `stab_input` этого кадра в журнале нет.
    pub without_input: usize,
    /// Повтор выдал кадр внутри журнала, а `stab_frame` для него не записан.
    pub missing_in_journal: usize,
    /// Повтор выдал кадры позже последней записи `stab_frame`: хвост журнала (запись отстаёт от выдачи).
    pub unrecorded_tail: usize,
}

/// Наибольшее расхождение по одной величине.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct WorstQuantity {
    pub quantity: Quantity,
    pub tolerance: f64,
    /// Наибольшая разность (`null`, если бесконечная: «значение есть против нет»).
    pub max_diff: f64,
    /// Кадр, где она случилась.
    pub frame_id: u64,
    /// Сколько кадров вышло за допуск по этой величине.
    pub exceeded_frames: usize,
}

/// Сводка по отчётам о подаче кадров.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PushSummary {
    /// Сколько отчётов сравнено.
    pub compared: usize,
    /// Сколько не совпало.
    pub mismatched: usize,
    /// Сколько отчётов пропущено: окно кадра заходит в историю гироскопа до начала журнала.
    pub skipped_without_gyro_history: usize,
    /// Среди расхождений есть расхождение сырых отсчётов гироскопа в окне кадра.
    pub gyro_input_differs: bool,
    /// Первое расхождение: кадр, на котором вход перестал совпадать.
    pub first_mismatch: Option<PushComparison>,
    /// Расхождения.
    pub mismatches: Limited<PushComparison>,
}

/// Дыра гироскопа, которую телефон не видел.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct HoleFinding {
    #[serde(flatten)]
    pub hole: GyroHole,
    /// Первый кадр, окно которого пересекает дыру.
    pub first_frame_id: u64,
}

/// Признаки неполноты входа журнала.
#[derive(Debug, Clone, Default, Serialize)]
pub struct InputGaps {
    /// Сколько записей потеряно на полосе `stabilization` по событиям `journal_records_lost`.
    pub lane_lost_records: u64,
    /// Дыры между отсчётами гироскопа внутри окон кадров, о которых телефон не сообщал (дырой названа та, что
    /// шире `max_gyro_gap`; телефон видел её как `coverage: ok`).
    pub unexplained_gyro_holes: Limited<HoleFinding>,
    /// Кадры, у которых отсчёты гироскопа в окне не те, что записал телефон.
    pub gyro_window_differs: Limited<u64>,
    /// Записи `stab_frame` без записи `stab_input`.
    pub frames_without_input: Limited<u64>,
    /// Кадры, выданные повтором внутри журнала без записи `stab_frame`.
    pub frames_missing_in_journal: Limited<u64>,
}

impl InputGaps {
    /// Есть ли хоть один признак неполноты.
    pub fn any(&self) -> bool {
        self.lane_lost_records > 0
            || !self.unexplained_gyro_holes.is_empty()
            || !self.gyro_window_differs.is_empty()
            || !self.frames_without_input.is_empty()
            || !self.frames_missing_in_journal.is_empty()
    }
}

/// Отчёт по одному экземпляру стабилизатора.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceReport {
    pub instance: u32,
    pub mode: StabMode,
    pub algorithm_version: u32,
    pub start: StartKind,
    pub config_overridden: bool,
    /// Записи `stab_config` экземпляра различаются (настройки менялись посреди жизни, чего в продукте быть не
    /// должно): повтор использует первую.
    pub config_changed_during_life: bool,
    pub first_pushed: FrameRef,
    /// Первый кадр, который сравнивался (после прогрева).
    pub first_comparable: Option<FrameRef>,
    pub counts: ReplayCounts,
    pub frames: FrameCounts,
    pub worst: Vec<WorstQuantity>,
    /// Худшие кадры по строгости, не больше десяти (включая совпавшие в допуске, когда их мало).
    pub worst_frames: Vec<FrameComparison>,
    pub push: PushSummary,
    pub input_gaps: InputGaps,
    pub verdict: Verdict,
}

/// Что журнал сказал о себе.
#[derive(Debug, Clone, Serialize)]
pub struct JournalSummary {
    pub footer_present: bool,
    pub truncated_tail: bool,
    pub schema: Option<u32>,
    pub layers: Vec<String>,
    pub stab_full_grid: bool,
    pub skipped_lines: usize,
    pub gyro_samples: usize,
    /// Дыр между отсчётами шире допуска стабилизатора (все, включая замеченные телефоном).
    pub gyro_holes: usize,
    pub lane_losses: Vec<LaneLoss>,
}

/// Правила повтора, как они были применены.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct PolicySummary {
    pub warm_up_past_ns: i64,
    pub memory: MemoryRestore,
}

/// Полный отчёт.
#[derive(Debug, Clone, Serialize)]
pub struct ReplayReport {
    pub schema: u32,
    pub mode: ReplayMode,
    pub verdict: Verdict,
    pub exit_code: u8,
    pub tolerances: Tolerances,
    pub policy: PolicySummary,
    pub journal: JournalSummary,
    pub instances: Vec<InstanceReport>,
}
