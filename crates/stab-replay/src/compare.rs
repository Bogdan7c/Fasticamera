//! Сравнение записанного телефоном с повтором: покадрово по выходу и по отчёту о подаче.
//!
//! Правило числа «не число»: `NaN` в журнале — «нет значения» (так пишет и читает `frame-journal`). Два
//! «нет значения» равны, «нет значения» против числа — расхождение (бесконечное). Прямое `(a - b).abs() > tol`
//! молча приняло бы такую пару за совпадение, поэтому все разности идут через [`value_diff`].

use frame_journal::record::{StabFrameRecord, StabGridRecord, StabPushReport};
use serde::Serialize;

use crate::engine::{PushObservation, ReplayedFrame};
use crate::tolerances::Tolerances;

/// Разность двух чисел с правилом «не число» (см. модуль). Равные числа дают ровно `0`.
pub fn value_diff(left: f64, right: f64) -> f64 {
    match (left.is_nan(), right.is_nan()) {
        (true, true) => 0.0,
        (false, false) if left == right => 0.0,
        (false, false) => (left - right).abs(),
        _ => f64::INFINITY,
    }
}

/// Наибольшая разность по компонентам.
fn largest_diff(left: &[f64], right: &[f64]) -> f64 {
    left.iter()
        .zip(right)
        .map(|(a, b)| value_diff(*a, *b))
        .fold(0.0, f64::max)
}

/// Разность необязательных чисел: «есть против нет» — расхождение.
fn option_diff(left: Option<f64>, right: Option<f64>) -> f64 {
    match (left, right) {
        (None, None) => 0.0,
        (Some(a), Some(b)) => value_diff(a, b),
        _ => f64::INFINITY,
    }
}

/// Величина, по которой сравнивается кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Quantity {
    /// Применённая поправка, рад (наибольшая компонента).
    Correction,
    /// Страховочный автозум.
    AutoZoom,
    /// Итоговый кроп.
    CropScale,
    /// Смещения ограничителя, рад.
    Limiter,
    /// Запас до края поля обработки, пиксели.
    EdgeMargin,
    /// Наибольший сдвиг узла сетки от «неподвижной камеры», пиксели.
    GridShift,
    /// Сужение окна фильтра из-за проводки.
    LookAheadNarrowing,
    /// Угловая скорость, рад/с.
    AngularSpeed,
    /// Углы горизонта, рад (наибольшая разность из пяти).
    HorizonAngles,
    /// Узлы полной сетки, пиксели источника.
    GridNodes,
    /// Поворот камеры между кадрами из отчёта о подаче, рад.
    PushStepRotation,
}

impl Quantity {
    /// Допуск величины.
    pub fn tolerance(self, tolerances: &Tolerances) -> f64 {
        match self {
            Self::Correction | Self::Limiter | Self::HorizonAngles | Self::PushStepRotation => tolerances.angle_rad,
            Self::AutoZoom | Self::CropScale | Self::LookAheadNarrowing => tolerances.ratio,
            Self::AngularSpeed => tolerances.rate_rad_s,
            Self::EdgeMargin | Self::GridShift | Self::GridNodes => tolerances.pixels,
        }
    }

    /// Имя для текста отчёта.
    pub fn label(self) -> &'static str {
        match self {
            Self::Correction => "поправка (рад)",
            Self::AutoZoom => "автозум",
            Self::CropScale => "кроп",
            Self::Limiter => "смещения ограничителя (рад)",
            Self::EdgeMargin => "запас до края (px)",
            Self::GridShift => "сдвиг сетки (px)",
            Self::LookAheadNarrowing => "сужение окна",
            Self::AngularSpeed => "угловая скорость (рад/с)",
            Self::HorizonAngles => "углы горизонта (рад)",
            Self::GridNodes => "узлы сетки (px)",
            Self::PushStepRotation => "поворот между кадрами (рад)",
        }
    }
}

/// Несовпадение исхода, упора или окна: то, что не измеряется допуском.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameFlag {
    /// Режим стабилизации.
    Mode,
    /// Исход кадра (`ready` / `passthrough` / `degraded`).
    Outcome,
    /// Причина деградации.
    Reason,
    /// Границы дыры гироскопа.
    Gap,
    /// Упор в край (`clamped`).
    Clamped,
    /// Признак сетки «в границе» (`grid_boundary_flag`).
    GridBoundary,
    /// Откуда взята сетка кадра.
    GridSource,
    /// Выравнивание горизонта на пределе.
    AtLimit,
    /// Удержание горизонта.
    HorizonBehavior,
    /// Опора горизонта.
    HorizonReference,
    /// Окно фильтра: число кадров и длины в нс.
    LookAheadWindow,
    /// Размеры полной сетки не совпали.
    GridShape,
    /// Кадра нет в повторе, а журнал его записал.
    MissingInReplay,
}

/// Разности по величинам одного кадра.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct FrameDiffs {
    pub correction: f64,
    pub auto_zoom: f64,
    pub crop_scale: f64,
    pub limiter: f64,
    pub edge_margin_px: f64,
    pub grid_shift_px: f64,
    pub look_ahead_narrowing: f64,
    pub angular_speed: f64,
    pub horizon_angles: f64,
    /// Только если журнал хранит полную сетку этого кадра.
    pub grid_nodes_px: Option<f64>,
}

impl FrameDiffs {
    /// Разности списком `(величина, разность)`; сетка — только если она сравнивалась.
    pub fn quantities(&self) -> Vec<(Quantity, f64)> {
        let mut list = vec![
            (Quantity::Correction, self.correction),
            (Quantity::AutoZoom, self.auto_zoom),
            (Quantity::CropScale, self.crop_scale),
            (Quantity::Limiter, self.limiter),
            (Quantity::EdgeMargin, self.edge_margin_px),
            (Quantity::GridShift, self.grid_shift_px),
            (Quantity::LookAheadNarrowing, self.look_ahead_narrowing),
            (Quantity::AngularSpeed, self.angular_speed),
            (Quantity::HorizonAngles, self.horizon_angles),
        ];
        if let Some(nodes) = self.grid_nodes_px {
            list.push((Quantity::GridNodes, nodes));
        }
        list
    }
}

/// Итог сравнения одного кадра.
#[derive(Debug, Clone, Serialize)]
pub struct FrameComparison {
    pub frame_id: u64,
    pub seq: u64,
    pub sensor_ns: i64,
    pub diffs: FrameDiffs,
    /// Величины, чья разность больше допуска.
    pub exceeded: Vec<Quantity>,
    /// Несовпавшие исходы и признаки.
    pub flags: Vec<FrameFlag>,
}

impl FrameComparison {
    /// Кадр совпал в допуске.
    pub fn matches(&self) -> bool {
        self.exceeded.is_empty() && self.flags.is_empty()
    }
}

/// Наибольшая разность узлов полной сетки в пикселях источника; `None` — формы не совпали.
fn grid_nodes_diff_px(journal: &StabGridRecord, replay: &[f32], valid_area: [u32; 4]) -> Option<f64> {
    if journal.uv().len() != replay.len() {
        return None;
    }
    let (width, height) = (f64::from(valid_area[2]), f64::from(valid_area[3]));
    let worst = journal
        .uv()
        .chunks_exact(2)
        .zip(replay.chunks_exact(2))
        .map(|(recorded, replayed)| {
            let along_x = value_diff(f64::from(recorded[0]), f64::from(replayed[0])) * width;
            let along_y = value_diff(f64::from(recorded[1]), f64::from(replayed[1])) * height;
            along_x.max(along_y)
        })
        .fold(0.0, f64::max);
    Some(worst)
}

/// Сравнивает выходной кадр повтора с записью `stab_frame` (и с полной сеткой, если она есть).
pub fn compare_frame(
    journal: &StabFrameRecord,
    replay: &ReplayedFrame,
    journal_grid: Option<&StabGridRecord>,
    valid_area: [u32; 4],
    tolerances: &Tolerances,
) -> FrameComparison {
    let replayed = &replay.record;
    let mut flags = Vec::new();
    let mut note = |differs: bool, flag: FrameFlag| {
        if differs {
            flags.push(flag);
        }
    };
    note(journal.mode != replayed.mode, FrameFlag::Mode);
    note(journal.outcome != replayed.outcome, FrameFlag::Outcome);
    note(journal.reason != replayed.reason, FrameFlag::Reason);
    note(
        journal.gap_from_ns != replayed.gap_from_ns || journal.gap_to_ns != replayed.gap_to_ns,
        FrameFlag::Gap,
    );
    note(journal.clamped != replayed.clamped, FrameFlag::Clamped);
    note(
        journal.grid_boundary_flag != replayed.grid_boundary_flag,
        FrameFlag::GridBoundary,
    );
    note(journal.grid_source != replayed.grid_source, FrameFlag::GridSource);
    note(
        journal.horizon.at_limit != replayed.horizon.at_limit,
        FrameFlag::AtLimit,
    );
    note(
        journal.horizon.behavior != replayed.horizon.behavior,
        FrameFlag::HorizonBehavior,
    );
    note(
        journal.horizon.reference != replayed.horizon.reference,
        FrameFlag::HorizonReference,
    );
    let (left, right) = (&journal.look_ahead, &replayed.look_ahead);
    note(
        left.future_frames != right.future_frames
            || left.future_span_ns != right.future_span_ns
            || left.past_span_ns != right.past_span_ns
            || left.half_width_ns != right.half_width_ns,
        FrameFlag::LookAheadWindow,
    );

    let (left, right) = (&journal.horizon, &replayed.horizon);
    let horizon_angles = [
        option_diff(left.camera_roll_rad, right.camera_roll_rad),
        value_diff(left.applied_roll_rad, right.applied_roll_rad),
        value_diff(left.leveling_roll_rad, right.leveling_roll_rad),
        value_diff(left.file_tilt_rad, right.file_tilt_rad),
        option_diff(left.residual_roll_rad, right.residual_roll_rad),
    ]
    .into_iter()
    .fold(0.0, f64::max);

    let grid_nodes_px = match (journal_grid, &replay.grid) {
        (Some(recorded), Some(values)) => {
            let diff = grid_nodes_diff_px(recorded, values, valid_area);
            if diff.is_none() {
                flags.push(FrameFlag::GridShape);
            }
            diff
        }
        _ => None,
    };

    let diffs = FrameDiffs {
        correction: largest_diff(&journal.correction, &replayed.correction),
        auto_zoom: value_diff(journal.auto_zoom, replayed.auto_zoom),
        crop_scale: value_diff(journal.crop_scale, replayed.crop_scale),
        limiter: largest_diff(&journal.limiter, &replayed.limiter),
        edge_margin_px: value_diff(journal.edge_margin_px, replayed.edge_margin_px),
        grid_shift_px: value_diff(journal.grid_shift_max_px, replayed.grid_shift_max_px),
        look_ahead_narrowing: value_diff(journal.look_ahead.narrowing, replayed.look_ahead.narrowing),
        angular_speed: value_diff(journal.angular_speed_rad_s, replayed.angular_speed_rad_s),
        horizon_angles,
        grid_nodes_px,
    };
    let exceeded = diffs
        .quantities()
        .into_iter()
        .filter(|(quantity, diff)| *diff > quantity.tolerance(tolerances))
        .map(|(quantity, _)| quantity)
        .collect();
    FrameComparison {
        frame_id: journal.frame_id,
        seq: journal.seq,
        sensor_ns: journal.sensor_ns,
        diffs,
        exceeded,
        flags,
    }
}

/// Что отличается в отчёте о подаче кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushFlag {
    /// Покрытие окна гироскопом.
    Coverage,
    /// Границы дыры.
    Gap,
    /// Проверенный интервал (зависит от времени кадров, а не от гироскопа).
    WindowBounds,
    /// Число отсчётов в окне.
    SampleCount,
    /// Время первого или последнего отсчёта окна.
    FirstLast,
    /// Наибольший промежуток между отсчётами.
    MaxSpacing,
    /// Время между кадрами.
    StepDt,
    /// Исход гравитации.
    GravityGate,
    /// Возраст показания гравитации.
    GravityAge,
    /// Поворот между кадрами вышел за допуск.
    StepRotation,
}

impl PushFlag {
    /// Признак говорит о том, что СЫРЫХ ОТСЧЁТОВ гироскопа в повторе не те, что были у телефона (потеряны,
    /// добавлены лишние), а не о том, что алгоритм посчитал иначе.
    pub fn is_gyro_input(self) -> bool {
        matches!(
            self,
            Self::Coverage | Self::Gap | Self::SampleCount | Self::FirstLast | Self::MaxSpacing
        )
    }
}

/// Итог сравнения отчёта о подаче одного кадра.
#[derive(Debug, Clone, Serialize)]
pub struct PushComparison {
    pub frame_id: u64,
    pub seq: u64,
    pub sensor_ns: i64,
    /// Разность поворота между кадрами, рад.
    pub step_rotation_diff: f64,
    pub flags: Vec<PushFlag>,
}

impl PushComparison {
    /// Отчёты совпали.
    pub fn matches(&self) -> bool {
        self.flags.is_empty()
    }

    /// Расходятся сырые отсчёты гироскопа в окне кадра.
    pub fn gyro_input_differs(&self) -> bool {
        self.flags.iter().any(|flag| flag.is_gyro_input())
    }
}

fn push_flags(
    recorded: &StabPushReport,
    replayed: &StabPushReport,
    step_rotation_diff: f64,
    tolerances: &Tolerances,
) -> Vec<PushFlag> {
    let mut flags = Vec::new();
    let mut note = |differs: bool, flag: PushFlag| {
        if differs {
            flags.push(flag);
        }
    };
    note(recorded.coverage != replayed.coverage, PushFlag::Coverage);
    note(
        recorded.gap_from_ns != replayed.gap_from_ns || recorded.gap_to_ns != replayed.gap_to_ns,
        PushFlag::Gap,
    );
    note(
        recorded.window_from_ns != replayed.window_from_ns || recorded.window_to_ns != replayed.window_to_ns,
        PushFlag::WindowBounds,
    );
    note(recorded.samples != replayed.samples, PushFlag::SampleCount);
    note(
        recorded.first_ns != replayed.first_ns || recorded.last_ns != replayed.last_ns,
        PushFlag::FirstLast,
    );
    note(recorded.max_spacing_ns != replayed.max_spacing_ns, PushFlag::MaxSpacing);
    note(recorded.step_dt_ns != replayed.step_dt_ns, PushFlag::StepDt);
    note(recorded.gravity_gate != replayed.gravity_gate, PushFlag::GravityGate);
    note(recorded.gravity_age_ns != replayed.gravity_age_ns, PushFlag::GravityAge);
    note(step_rotation_diff > tolerances.angle_rad, PushFlag::StepRotation);
    flags
}

/// Сравнивает отчёт о подаче кадра, записанный телефоном, с отчётом повтора.
pub fn compare_push(observation: &PushObservation, tolerances: &Tolerances) -> PushComparison {
    let step_rotation_diff = largest_diff(&observation.recorded.step_rotation, &observation.replayed.step_rotation);
    PushComparison {
        frame_id: observation.frame_id,
        seq: observation.seq,
        sensor_ns: observation.sensor_ns,
        step_rotation_diff,
        flags: push_flags(
            &observation.recorded,
            &observation.replayed,
            step_rotation_diff,
            tolerances,
        ),
    }
}
