//! Скользящий планировщик траектории с **симметричным** окном сглаживания и очередью `look-ahead`.
//!
//! Ключевые свойства:
//! * Вся траектория ведётся в **угловом пространстве `SO(3)` (в радианах, в осях устройства)**,
//!   поэтому при переключении объектива (`wide ↔ ultrawide` или смене фокусного/кропа)
//!   не возникает скачков в пикселях.
//! * Сглаженная поза кадра — взвешенное риманово среднее [`UnitQuat::geodesic_mean`] сырых поз из окна
//!   `[t₀ − H, t₀ + H]`: прошлое и будущее входят с одинаковыми весами
//!   ([`crate::trajectory_filter::TrajectoryKernel`]). Следствия:
//!   1. **Нулевая фаза** — равномерная проводка не отстаёт ни на кадр;
//!   2. **Нет ползучести** — через `H` после остановки руки сглаженная поза равна сырой, картинка стоит;
//!   3. **Нет перехлёста** — веса неотрицательны, поэтому сглаженная поза лежит в выпуклой оболочке окна.
//! * Глубина очереди задаётся временем (бюджет режима, [`LookAheadWindow::time_budget`]), поэтому
//!   характеристика одинакова на `24…60 к/с`; число кадров, выданное пулом, остаётся жёстким потолком.
//! * Кривая реакции на панораму [`video_contract::PanResponseCurve`]: `AdaptiveRelease` плавно сужает
//!   окно по устойчивой скорости поворота (начиная с `12°/с`), `LockedHold` держит окно полным.

use std::collections::VecDeque;

use video_contract::{StabilizationMode, StabilizationSettings};

use crate::latency_budget::LookAheadWindow;
use crate::rotation::{UnitQuat, vec_norm};
use crate::trajectory_filter::{PAN_SPEED_BASELINE_S, TrajectoryKernel, pan_narrowing_fraction};

/// Сколько секунд прошлых поз хранит планировщик: покрывает и самое широкое окно (потолок бюджета
/// `0.2 с` плюс период кадра — `≈ 0.24 с` при `24 к/с`),
/// и базу оценки скорости проводки ([`PAN_SPEED_BASELINE_S`]).
const PAST_RETENTION_S: f64 = 0.6;

/// Потолок числа хранимых прошлых поз (`0.6 с` при `120 к/с` — `72` позы; запас на дрожание меток).
const MAX_PAST_SAMPLES: usize = 96;

/// Период кадра, принимаемый до появления второго кадра (`60 к/с`), секунды.
const FALLBACK_FRAME_PERIOD_S: f64 = 1.0 / 60.0;

/// Допустимый шаг времени между кадрами для оценки скорости, секунды (защита от нулевого и рваного шага).
const FRAME_STEP_LIMITS_S: (f64, f64) = (1e-4, 0.25);

/// Наименьший и наибольший вес-интервал одного отсчёта при численном интегрировании окна, секунды:
/// не даёт слипшимся меткам времени обнулить кадр, а дыре в потоке — раздуть вес соседей.
const QUADRATURE_SPAN_LIMITS_S: (f64, f64) = (0.004, 0.10);

/// Наименьшая длина участка, по которому оценивается устойчивая скорость проводки, секунды:
/// на более коротком участке чистое смещение неотличимо от дрожи, окно не сужаем.
const PAN_SPEED_MIN_SPAN_S: f64 = 0.1;

/// Отсчёт траектории: момент центра кадра и сырая поза корпуса.
#[derive(Debug, Clone, Copy)]
struct PoseSample {
    center_time_ns: i64,
    raw_device_pose: UnitQuat,
}

/// Запись одного кадра в очереди `look-ahead`.
#[derive(Debug, Clone)]
struct PendingTrajectoryNode<T> {
    payload: T,
    sample: PoseSample,
    angular_speed_rad_s: f64,
    /// Кадр — первый кадр сцены: перед его сглаживанием прошлые позы забываются
    /// ([`LookAheadPlanner::start_fresh_window_at_next_frame`]).
    starts_fresh_window: bool,
}

/// Факты фильтра траектории на одном кадре: сколько будущего и прошлого было у окна и какой ширины окно
/// выбрано. Считаются в том же месте, где окно выбирается, — второго расчёта ради журнала нет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothingWindowFacts {
    /// Сколько кадров стояло в очереди после сглаживаемого (будущее окна).
    pub future_frames: usize,
    /// Сколько нс будущего было у кадра: от его центра до центра самого нового кадра очереди.
    pub future_span_ns: i64,
    /// Сколько нс прошлого хранилось перед кадром: от самой старой хранимой позы до центра кадра.
    pub past_span_ns: i64,
    /// Полуширина окна `H`, нс. `0` — окно не использовалось (режим `Off`).
    pub half_width_ns: i64,
    /// Доля, на которую окно сужено из-за проводки: `1.0` — полное окно, меньше — сужено
    /// (функция `pan_narrowing_fraction` в `trajectory_filter`).
    pub narrowing: f64,
}

impl SmoothingWindowFacts {
    /// Окно не использовалось: кадр выдан без очереди `look-ahead` (режим `Off`, `Passthrough`).
    pub const UNUSED: Self = Self {
        future_frames: 0,
        future_span_ns: 0,
        past_span_ns: 0,
        half_width_ns: 0,
        narrowing: 1.0,
    };
}

/// Полуширина окна и доля сужения, из которых она получена.
#[derive(Debug, Clone, Copy)]
struct KernelWidth {
    half_width_s: f64,
    narrowing: f64,
}

/// Долгая память планировщика (см. [`crate::StabilizerLongMemory`]): очереди кадров и прошлых поз — короткая
/// память и сюда не входят, они наполняются повтором тех же вызовов.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlannerMemory {
    /// Накопленная сырая поза корпуса: сумма всех шагов гироскопа с момента создания планировщика. Поза
    /// «абсолютная» — на неё опираются поза прошлого кадра ограничителя и все будущие шаги, поэтому без неё
    /// повтор получит другие числа в последних битах и разные «нули» поз.
    pub current_pose: UnitQuat,
    /// Момент прошлого кадра, нс: по нему считается шаг для скорости поворота.
    pub last_time_ns: Option<i64>,
}

/// Результат планирования для одного готового кадра.
#[derive(Debug, Clone)]
pub struct PlannedFramePose<T> {
    /// Исходная нагрузка кадра (в строгом порядке FIFO).
    pub payload: T,
    /// Фактическая поза корпуса в момент центра кадра.
    pub raw_device_pose: UnitQuat,
    /// Сглаженная виртуальная поза корпуса (без учёта крена горизонта — крен добавляется далее).
    pub smoothed_device_pose: UnitQuat,
    /// Поправка стабилизатора «реальная поза относительно виртуальной» в осях устройства:
    /// `Δq_dev = q_raw⁻¹ · q_smooth`.
    pub device_stabilization_delta: UnitQuat,
    /// Измеренная локальная скорость движения вокруг этого кадра, рад/с.
    pub local_speed_rad_s: f64,
    /// Факты окна сглаживания, которым получена поза этого кадра.
    pub window: SmoothingWindowFacts,
}

/// Потоковый планировщик траектории со скользящим `look-ahead` буфером.
#[derive(Debug, Clone)]
pub struct LookAheadPlanner<T> {
    past: VecDeque<PoseSample>,
    pending: VecDeque<PendingTrajectoryNode<T>>,
    current_pose: UnitQuat,
    last_time_ns: Option<i64>,
    /// Следующий поданный кадр начинает новое окно: его узел получит `starts_fresh_window`.
    fresh_window_at_next_frame: bool,
}

impl<T> Default for LookAheadPlanner<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> LookAheadPlanner<T> {
    /// Создаёт пустой планировщик с начальной позой `IDENTITY`.
    pub fn new() -> Self {
        Self {
            past: VecDeque::with_capacity(MAX_PAST_SAMPLES),
            pending: VecDeque::with_capacity(16),
            current_pose: UnitQuat::IDENTITY,
            last_time_ns: None,
            fresh_window_at_next_frame: false,
        }
    }

    /// Сбрасывает все очереди и накопленную позу.
    pub fn reset(&mut self) {
        self.past.clear();
        self.pending.clear();
        self.current_pose = UnitQuat::IDENTITY;
        self.last_time_ns = None;
        self.fresh_window_at_next_frame = false;
    }

    /// Следующий поданный кадр начинает сцену: перед его сглаживанием забываются прошлые позы окна, как у свежего
    /// планировщика на его первом кадре. Очередь `look-ahead` и накопленная поза НЕ трогаются: кадры, уже стоящие в
    /// очереди, выходят с прежним окном (рывка в выходе поставленных кадров нет), а сырые позы остаются непрерывными
    /// (фильтр смотрит на разности поз, абсолютная поза значения не имеет).
    pub fn start_fresh_window_at_next_frame(&mut self) {
        self.fresh_window_at_next_frame = true;
    }

    /// Забывает прошлые позы окна фильтра (очередь и накопленная поза остаются).
    pub fn forget_past(&mut self) {
        self.past.clear();
    }

    /// Число кадров, ожидающих в окне `look-ahead`.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Последняя известная сырая поза устройства.
    pub const fn current_pose(&self) -> UnitQuat {
        self.current_pose
    }

    /// Снимок долгой памяти планировщика.
    #[must_use]
    pub const fn memory(&self) -> PlannerMemory {
        PlannerMemory {
            current_pose: self.current_pose,
            last_time_ns: self.last_time_ns,
        }
    }

    /// Возвращает планировщик к снимку долгой памяти (только для повтора на ПК). Очереди кадров и прошлых
    /// поз не трогаются: они — короткая память.
    #[cfg(feature = "replay")]
    pub fn restore_memory(&mut self, memory: PlannerMemory) {
        self.current_pose = memory.current_pose;
        self.last_time_ns = memory.last_time_ns;
    }

    /// Добавляет новый кадр по угловому приращению `delta_device_from_prev` (в осях устройства)
    /// и, если самому старому кадру очереди уже хватает будущего, возвращает его сглаженную позу.
    ///
    /// Кадр отпускается, когда выполнено любое из условий:
    /// * перед ним накоплено больше `window.max_frames` кадров — это **жёсткий потолок**, выданный пулом
    ///   кадров: держать больше нельзя, иначе очередь рендера вытеснит самый старый кадр;
    /// * перед ним накоплено будущее на бюджет `window.time_budget` с точностью до половины периода
    ///   кадра — при росте частоты кадров задержка в секундах не растёт.
    ///
    /// На номинальной частоте оба условия совпадают, если потолок посчитан через
    /// [`crate::look_ahead_frames`]. При `max_frames = 0` будущего нет, и симметричное окно
    /// вырождается в один кадр: поза выдаётся без сглаживания.
    pub fn push_and_pop_ready(
        &mut self,
        payload: T,
        center_time_ns: i64,
        delta_device_from_prev: UnitQuat,
        window: LookAheadWindow,
        settings: StabilizationSettings,
    ) -> Option<PlannedFramePose<T>> {
        let dt_s = self
            .last_time_ns
            .map(|prev| ((center_time_ns - prev) as f64 / 1e9).clamp(FRAME_STEP_LIMITS_S.0, FRAME_STEP_LIMITS_S.1))
            .unwrap_or(FALLBACK_FRAME_PERIOD_S);
        self.last_time_ns = Some(center_time_ns);

        let rot_vec = delta_device_from_prev.to_rotation_vector();
        let angular_speed_rad_s = vec_norm(rot_vec) / dt_s;
        self.current_pose = self.current_pose.then(delta_device_from_prev);

        self.pending.push_back(PendingTrajectoryNode {
            payload,
            sample: PoseSample {
                center_time_ns,
                raw_device_pose: self.current_pose,
            },
            angular_speed_rad_s,
            starts_fresh_window: std::mem::take(&mut self.fresh_window_at_next_frame),
        });

        if self.pending.len() <= window.max_frames && !self.front_has_budgeted_future(window) {
            return None;
        }
        self.pop_smoothed_front(window, settings)
    }

    /// Честно довыдаёт весь остаток очереди `look-ahead` при остановке записи (`flush`).
    ///
    /// Будущее у хвостовых кадров убывает, и симметричное окно сужается вместе с ним: последние кадры
    /// плавно сходятся к сырой позе, без рывка и без дотягивания «по прошлому».
    pub fn flush(&mut self, window: LookAheadWindow, settings: StabilizationSettings) -> Vec<PlannedFramePose<T>> {
        let mut drained = Vec::with_capacity(self.pending.len());
        while let Some(frame) = self.pop_smoothed_front(window, settings) {
            drained.push(frame);
        }
        drained
    }

    /// Накоплено ли перед самым старым кадром будущее на бюджет очереди (с точностью до полупериода кадра).
    fn front_has_budgeted_future(&self, window: LookAheadWindow) -> bool {
        let budget_s = window.time_budget.as_secs_f64();
        if budget_s <= 0.0 || self.pending.len() < 2 {
            return false;
        }
        let future_s = self.future_span_s();
        let mean_period_s = future_s / (self.pending.len() - 1) as f64;
        future_s + 0.5 * mean_period_s >= budget_s
    }

    /// Сколько секунд будущего есть у самого старого кадра очереди.
    fn future_span_s(&self) -> f64 {
        match (self.pending.front(), self.pending.back()) {
            (Some(front), Some(back)) => {
                seconds_between(front.sample.center_time_ns, back.sample.center_time_ns).max(0.0)
            }
            _ => 0.0,
        }
    }

    /// Сколько секунд прошлого хранится перед кадром с моментом `target_time_ns`.
    fn past_span_s(&self, target_time_ns: i64) -> f64 {
        self.past.front().map_or(0.0, |oldest| {
            seconds_between(oldest.center_time_ns, target_time_ns).max(0.0)
        })
    }

    /// Средний период кадра вокруг сглаживаемого кадра, секунды (по очереди, иначе по последнему шагу).
    fn local_frame_period_s(&self, target_time_ns: i64) -> f64 {
        let period_s = if self.pending.len() >= 2 {
            self.future_span_s() / (self.pending.len() - 1) as f64
        } else if let Some(previous) = self.past.back() {
            seconds_between(previous.center_time_ns, target_time_ns)
        } else {
            FALLBACK_FRAME_PERIOD_S
        };
        if period_s > 0.0 {
            period_s
        } else {
            FALLBACK_FRAME_PERIOD_S
        }
    }

    /// Полуширина окна `H` для самого старого кадра очереди, секунды.
    ///
    /// `H = min((W + T) · доля_проводки, min(будущее, прошлое) + T)`, где `W` — бюджет очереди, `T` — период
    /// кадра. Слагаемое `T` ставит нуль окна на один кадр дальше последнего доступного, чтобы крайний кадр
    /// бюджета входил с ненулевым весом. Взятие минимума по прошлому и будущему и делает окно симметричным:
    /// в начале потока и на хвосте `flush` оно сужается, а не становится однобоким.
    fn kernel_width(
        &self,
        target_time_ns: i64,
        window: LookAheadWindow,
        settings: StabilizationSettings,
    ) -> KernelWidth {
        let period_s = self.local_frame_period_s(target_time_ns);
        let budget_s = window.time_budget.as_secs_f64();
        let narrowing = pan_narrowing_fraction(self.sustained_pan_speed_rad_s(), settings.pan_response);
        let wanted_s = (budget_s + period_s) * narrowing;
        let available_s = self.future_span_s().min(self.past_span_s(target_time_ns)) + period_s;
        KernelWidth {
            half_width_s: wanted_s.min(available_s),
            narrowing,
        }
    }

    /// Факты окна для самого старого кадра очереди при выбранной полуширине `half_width_s`.
    fn window_facts(&self, target: PoseSample, half_width_s: f64, narrowing: f64) -> SmoothingWindowFacts {
        let newest_ns = self
            .pending
            .back()
            .map_or(target.center_time_ns, |node| node.sample.center_time_ns);
        let oldest_past_ns = self
            .past
            .front()
            .map_or(target.center_time_ns, |oldest| oldest.center_time_ns);
        SmoothingWindowFacts {
            future_frames: self.pending.len().saturating_sub(1),
            future_span_ns: newest_ns.saturating_sub(target.center_time_ns).max(0),
            past_span_ns: target.center_time_ns.saturating_sub(oldest_past_ns).max(0),
            half_width_ns: (half_width_s * 1e9).round() as i64,
            narrowing,
        }
    }

    /// Устойчивая скорость поворота: чистый угол между самой новой позой и позой на
    /// [`PAN_SPEED_BASELINE_S`] раньше, делённый на это время. Колебания (шаг, дрожь) за базу взаимно
    /// гасятся, проводка — накапливается.
    fn sustained_pan_speed_rad_s(&self) -> f64 {
        let Some(newest) = self.pending.back().map(|node| node.sample) else {
            return 0.0;
        };
        let baseline_ns = (PAN_SPEED_BASELINE_S * 1e9) as i64;
        let earliest_ns = newest.center_time_ns.saturating_sub(baseline_ns);
        let oldest = self
            .timeline()
            .find(|sample| sample.center_time_ns >= earliest_ns)
            .unwrap_or(newest);
        let span_s = seconds_between(oldest.center_time_ns, newest.center_time_ns);
        if span_s < PAN_SPEED_MIN_SPAN_S {
            return 0.0;
        }
        oldest.raw_device_pose.angular_distance(newest.raw_device_pose) / span_s
    }

    /// Все известные отсчёты траектории по возрастанию времени: прошлое, затем очередь `look-ahead`.
    fn timeline(&self) -> impl Iterator<Item = PoseSample> + '_ {
        self.past
            .iter()
            .copied()
            .chain(self.pending.iter().map(|node| node.sample))
    }

    /// Сглаженная поза самого старого кадра очереди и факты окна, которым она получена
    /// (`None`, если очередь пуста).
    fn smoothed_front(
        &self,
        window: LookAheadWindow,
        settings: StabilizationSettings,
    ) -> Option<(UnitQuat, SmoothingWindowFacts)> {
        let target = self.pending.front()?.sample;
        if settings.mode == StabilizationMode::Off {
            // Окно не используется: поза сырая, ширина окна нулевая, сужения нет.
            return Some((target.raw_device_pose, self.window_facts(target, 0.0, 1.0)));
        }
        let width = self.kernel_width(target.center_time_ns, window, settings);
        let facts = self.window_facts(target, width.half_width_s, width.narrowing);
        let kernel = TrajectoryKernel::new(width.half_width_s, settings);
        let samples: Vec<PoseSample> = self.timeline().collect();
        let weighted = symmetric_window_weights(&samples, target.center_time_ns, kernel);
        if weighted.len() <= 1 {
            return Some((target.raw_device_pose, facts));
        }
        Some((UnitQuat::geodesic_mean(weighted.iter().copied()), facts))
    }

    fn pop_smoothed_front(
        &mut self,
        window: LookAheadWindow,
        settings: StabilizationSettings,
    ) -> Option<PlannedFramePose<T>> {
        // Первый кадр сцены смотрит в прошлое так же, как первый кадр свежего планировщика: прошлого у него нет.
        if self.pending.front().is_some_and(|front| front.starts_fresh_window) {
            self.past.clear();
        }
        let (smoothed, window_facts) = self.smoothed_front(window, settings)?;
        let target = self.pending.pop_front()?;
        // Поправка стабилизатора «реальная поза -> сглаженная виртуальная поза»:
        // d_world = R_raw · (R_raw⁻¹ · R_smooth) · d_virt = R_smooth · d_virt.
        let delta = target.sample.raw_device_pose.inverse().then(smoothed);
        self.push_past_sample(target.sample);

        Some(PlannedFramePose {
            payload: target.payload,
            raw_device_pose: target.sample.raw_device_pose,
            smoothed_device_pose: smoothed,
            device_stabilization_delta: delta,
            local_speed_rad_s: target.angular_speed_rad_s,
            window: window_facts,
        })
    }

    fn push_past_sample(&mut self, sample: PoseSample) {
        self.past.push_back(sample);
        let retention_ns = (PAST_RETENTION_S * 1e9) as i64;
        let oldest_kept_ns = sample.center_time_ns.saturating_sub(retention_ns);
        while self.past.len() > MAX_PAST_SAMPLES
            || self
                .past
                .front()
                .is_some_and(|oldest| oldest.center_time_ns < oldest_kept_ns)
        {
            self.past.pop_front();
        }
    }
}

/// Веса отсчётов симметричного окна вокруг момента `target_time_ns`.
///
/// Вес отсчёта `i` со сдвигом `dᵢ = tᵢ − t₀`: `wᵢ = K(dᵢ) · Δᵢ`, где `Δᵢ` — полусумма расстояний до соседних
/// отсчётов (формула трапеций: окно интегрируется по **времени**, а не по номерам кадров, поэтому
/// пропущенный кадр не перекашивает среднее в сторону плотной половины).
///
/// Затем веса поправляются до **нулевого первого момента**: `wᵢ' = wᵢ · (S₂ − S₁·dᵢ)`, где
/// `S₁ = Σ wᵢ·dᵢ`, `S₂ = Σ wᵢ·dᵢ²` (локально-линейная регрессия). После поправки `Σ wᵢ'·dᵢ = 0`, то есть
/// линейная по времени траектория воспроизводится точно даже при дрожащих метках времени и выпавших
/// кадрах. Отрицательные веса обнуляются, чтобы сохранить выпуклость (нет перехлёста); при почти
/// симметричном окне `S₁·dᵢ ≪ S₂`, и обнуление не срабатывает.
fn symmetric_window_weights(
    samples: &[PoseSample],
    target_time_ns: i64,
    kernel: TrajectoryKernel,
) -> Vec<(UnitQuat, f64)> {
    let mut window: Vec<(UnitQuat, f64, f64)> = Vec::with_capacity(samples.len());
    let mut first_moment = 0.0_f64;
    let mut second_moment = 0.0_f64;
    for (index, sample) in samples.iter().enumerate() {
        let offset_s = seconds_between(target_time_ns, sample.center_time_ns);
        if offset_s.abs() >= kernel.half_width_s() {
            continue;
        }
        let weight = kernel.weight(offset_s) * quadrature_span_s(samples, index);
        if weight <= 0.0 {
            continue;
        }
        first_moment += weight * offset_s;
        second_moment += weight * offset_s * offset_s;
        window.push((sample.raw_device_pose, offset_s, weight));
    }
    window
        .into_iter()
        .filter_map(|(pose, offset_s, weight)| {
            let corrected = if second_moment > 0.0 {
                weight * (second_moment - first_moment * offset_s)
            } else {
                weight
            };
            (corrected > 0.0).then_some((pose, corrected))
        })
        .collect()
}

/// Вес-интервал отсчёта `index` для формулы трапеций: полусумма расстояний до соседей по времени.
fn quadrature_span_s(samples: &[PoseSample], index: usize) -> f64 {
    let time_ns = samples[index].center_time_ns;
    let before = index
        .checked_sub(1)
        .and_then(|previous| samples.get(previous))
        .map(|previous| seconds_between(previous.center_time_ns, time_ns));
    let after = samples
        .get(index + 1)
        .map(|next| seconds_between(time_ns, next.center_time_ns));
    let span_s = match (before, after) {
        (Some(before_s), Some(after_s)) => 0.5 * (before_s + after_s),
        (Some(single_s), None) | (None, Some(single_s)) => single_s,
        (None, None) => FALLBACK_FRAME_PERIOD_S,
    };
    span_s.clamp(QUADRATURE_SPAN_LIMITS_S.0, QUADRATURE_SPAN_LIMITS_S.1)
}

/// Время от `from_ns` до `to_ns` в секундах (отрицательное, если `to_ns` раньше).
fn seconds_between(from_ns: i64, to_ns: i64) -> f64 {
    to_ns.saturating_sub(from_ns) as f64 / 1e9
}

#[cfg(test)]
#[path = "trajectory_tests.rs"]
mod tests;
