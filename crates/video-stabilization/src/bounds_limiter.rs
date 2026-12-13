//! Ограничитель поправки кадра границами сенсора **с памятью между кадрами** (`ContainInSensorBounds`).
//!
//! Гарантия прежняя — «0 чёрных пикселей»: итоговая поправка каждого кадра проходит проверку попадания
//! всей сетки варпа в безопасную рамку сенсора. Изменилось то, *как* поправка отступает от желаемой, когда
//! запаса сенсора не хватает.
//!
//! # Почему нужна память
//! Раньше каждый кадр решался отдельно: вся поправка целиком (сдвиг и крен вместе) ужималась к нулю ровно
//! настолько, чтобы влезть. У края это давало два дефекта: дрожь руки «протекала» в картинку на каждом
//! ударе о край, а крен горизонта дёргался вместе со сдвигом.
//!
//! Теперь ограничитель хранит **смещение виртуальной камеры** — насколько применённая поправка отличается
//! от желаемой: отдельно сдвиг по `pitch/yaw` (вектор, радианы) и отдельно крен (радианы).
//! * Желаемая поправка кадра складывается с этим смещением. Пока результат влезает, смещение не меняется,
//!   и картинка остаётся такой же гладкой, как желаемая траектория, — просто окно кропа стоит не по центру.
//! * Если не влезает, смещение меняется ровно настолько, чтобы влезло (мгновенно: чёрных пикселей нет).
//!   Дрожь, упёршаяся в край один раз, дальше помещается целиком и не протекает.
//! * Сначала отступает только сдвиг, крен держится. Крен уменьшается лишь тогда, когда с этим креном не
//!   влезает даже нулевой сдвиг.
//! * Назад к центру смещение возвращается **только вместе с собственным движением картинки**: не больше
//!   [`RECENTER_PER_PATH`] радиана на радиан пути виртуальной камеры, и только когда она движется быстрее
//!   [`STILL_SPEED_RAD_S`]. Рука остановилась — возврат остановился, картинка не ползёт (инвариант
//!   владельца «после остановки руки картинка стоит»).

use video_contract::{DynamicFramingCenter, FramingTrackToggle, NormalizedCoord};

use crate::bounds::AutoZoomState;
use crate::config::AutoZoomPolicy;
use crate::rotation::{UnitQuat, vec_norm};

/// Доля собственного пути виртуальной камеры, на которую смещение может вернуться к центру: на каждый
/// градус движения картинки окно кропа возвращается не больше чем на `0.25°`.
///
/// Это компромисс, измеренный на стенде, а не истина — кандидат на подстройку по съёмке с телефона:
/// * дрожь, сидящая за краем со сдвигом в одну сторону, при медленном движении камеры (доля дрожи,
///   протёкшая в картинку; без памяти — `100 %`): при `0.25` — `5 %` на `2°/с`, `18 %` на `5°/с`, `51 %` на
///   `15°/с`; при `1.0` — `18 %`, `58 %`, `100 %`. Чем быстрее возврат, тем меньше толку от памяти;
/// * симметричная тряска, бьющая в оба края (крен `20°` + `±10°` на `4 Гц`, шаг картинки в пикселях на
///   кадр; без памяти — `93`): при `0.25` — `103`, при `1.0` — `88`. Медленный возврат держит окно кропа у
///   края, и встречный размах бьётся о него на большей скорости.
///
/// Выбрано `0.25`: оно сохраняет смысл памяти (первый случай), а проигрыш во втором — `11 %` на тряске,
/// которой нет ни в одной реальной записи ходьбы. Возврат не согласован с направлением панорамы, поэтому
/// на быстром движении он может быть заметен как лёгкий увод кадра — отсюда малая доля.
const RECENTER_PER_PATH: f64 = 0.25;

/// Скорость виртуальной камеры, ниже которой картинка считается стоящей (`1°/с`): у телефона в неподвижных
/// руках сглаженная траектория движется на `0.25–0.5°/с`, и это движение возврат к центру разрешать не должно.
const STILL_SPEED_RAD_S: f64 = 0.017_453_292_5;

/// Шаг времени между кадрами, принимаемый за разумный при оценке «стоит ли картинка», секунды
/// (от `240` кадр/с до паузы в четверть секунды; за пределами — сбой меток времени).
const FRAME_STEP_LIMITS_S: (f64, f64) = (1.0 / 240.0, 0.25);

/// Число шагов деления пополам при поиске границы: точность `2⁻¹⁴ ≈ 0.006 %` от величины отступа.
const BOUNDARY_SEARCH_STEPS: usize = 14;

/// Смещение меньше этого считается нулевым при выставлении признака «поправка ограничена» (`0.001°`).
const NEGLIGIBLE_OFFSET_RAD: f64 = 1.75e-5;

/// Желаемая поправка кадра, разложенная на сдвиг и крен: `R_corr = swing · R_z(roll)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CorrectionDemand {
    /// Сдвиг картинки по `pitch/yaw`: поворот без кручения вокруг оптической оси.
    pub swing: UnitQuat,
    /// Крен вокруг оптической оси `z` камеры, радианы.
    pub roll_rad: f64,
}

impl CorrectionDemand {
    /// Раскладывает произвольную поправку камеры на сдвиг и крен.
    #[must_use]
    pub fn from_correction(correction: UnitQuat) -> Self {
        let (swing, roll_rad) = correction.swing_twist_z();
        Self { swing, roll_rad }
    }
}

/// Входные данные ограничителя для одного кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainRequest {
    /// Желаемая поправка кадра.
    pub demand: CorrectionDemand,
    /// Сглаженная (виртуальная) поза кадра в любых неподвижных осях: по её приращению между кадрами
    /// меряется собственный путь картинки, разрешающий возврат смещения к центру.
    pub virtual_pose: UnitQuat,
    /// Желаемый виртуальный центр `VA4`.
    pub framing: DynamicFramingCenter,
    /// Момент кадра, нс (для плавного отпускания авто-зума).
    pub frame_time_ns: i64,
    /// Политика страховочного авто-зума для этого кадра.
    pub auto_zoom: AutoZoomPolicy,
}

/// Итог подгонки параметров кадра в границы сенсора.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundedWarpParams {
    /// Окончательная поправка камеры `R_corr`.
    pub camera_correction: UnitQuat,
    /// Эффективный виртуальный центр `VA4` (может быть поджат к центру при нехватке запаса).
    pub framing: DynamicFramingCenter,
    /// Фактический множитель авто-зума (`1.0`, если не требовался).
    pub applied_auto_zoom: f64,
    /// Отличается ли применённая поправка от желаемой из-за границ сенсора (в этом кадре или из-за
    /// ещё не вернувшегося смещения).
    pub boundary_clamped: bool,
    /// Крен, вошедший в окончательную поправку, радианы.
    pub applied_roll_rad: f64,
    /// Пришлось ли границам сенсора уменьшить крен (а не только сдвиг).
    pub roll_limited: bool,
}

/// Долгая память ограничителя: смещения не затухают сами никогда (см. [`crate::StabilizerLongMemory`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundsLimiterMemory {
    /// Смещение сдвига `(x, y)`, радианы (оси камеры).
    pub swing_offset_rad: [f64; 2],
    /// Смещение крена, радианы.
    pub roll_offset_rad: f64,
    /// Виртуальная поза и момент прошлого кадра (`None` — кадров ещё не было).
    pub last_frame: Option<LimiterLastFrame>,
}

/// Виртуальная поза и момент прошлого кадра ограничителя.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterLastFrame {
    /// Сглаженная поза кадра в осях планировщика, компоненты кватерниона `(w, x, y, z)`.
    pub virtual_pose_wxyz: [f64; 4],
    /// Момент кадра, нс.
    pub time_ns: i64,
}

/// Состояние ограничителя между кадрами.
#[derive(Debug, Clone, Default)]
pub struct BoundsLimiter {
    /// Смещение применённого сдвига от желаемого: вектор поворота `(x, y)` в осях камеры, радианы.
    swing_offset_rad: [f64; 2],
    /// Смещение применённого крена от желаемого, радианы.
    roll_offset_rad: f64,
    /// Виртуальная поза и момент прошлого кадра: по ним меряется собственный путь картинки.
    last_frame: Option<(UnitQuat, i64)>,
}

impl BoundsLimiter {
    /// Ограничитель без накопленного смещения.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Забывает накопленное смещение (новый поток, переворот камеры, смена режима).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Текущее смещение сдвига от желаемого: вектор поворота `(x, y)` в осях камеры, радианы
    /// (для диагностики и тестов).
    #[must_use]
    pub const fn swing_offset_rad(&self) -> [f64; 2] {
        self.swing_offset_rad
    }

    /// Текущее смещение крена от желаемого, радианы (для диагностики и тестов).
    #[must_use]
    pub const fn roll_offset_rad(&self) -> f64 {
        self.roll_offset_rad
    }

    /// Снимок долгой памяти ограничителя.
    #[must_use]
    pub fn memory(&self) -> BoundsLimiterMemory {
        BoundsLimiterMemory {
            swing_offset_rad: self.swing_offset_rad,
            roll_offset_rad: self.roll_offset_rad,
            last_frame: self.last_frame.map(|(pose, time_ns)| LimiterLastFrame {
                virtual_pose_wxyz: pose.components(),
                time_ns,
            }),
        }
    }

    /// Возвращает ограничитель к снимку долгой памяти (только для повтора на ПК).
    #[cfg(feature = "replay")]
    pub fn restore_memory(&mut self, memory: BoundsLimiterMemory) {
        self.swing_offset_rad = memory.swing_offset_rad;
        self.roll_offset_rad = memory.roll_offset_rad;
        self.last_frame = memory
            .last_frame
            .map(|last| (UnitQuat::from_wxyz(last.virtual_pose_wxyz), last.time_ns));
    }

    /// Подгоняет желаемую поправку кадра в границы сенсора.
    ///
    /// `fits_in_bounds(correction, framing, auto_zoom)` обязана вернуть `true`, если сетка варпа с такими
    /// параметрами целиком лежит в безопасной рамке. Порядок отступления:
    /// 1. желаемая поправка плюс накопленное смещение — если влезает, готово;
    /// 2. страховочный авто-зум (`A2`) до своего предела;
    /// 3. поджим виртуального центра `VA4` к середине;
    /// 4. уменьшение сдвига при неизменном крене (по одной оси, если этого достаточно);
    /// 5. уменьшение крена — только если с ним не влезает даже нулевой сдвиг.
    pub fn contain<F>(
        &mut self,
        request: ContainRequest,
        auto_zoom_state: &mut AutoZoomState,
        mut fits_in_bounds: F,
    ) -> BoundedWarpParams
    where
        F: FnMut(UnitQuat, DynamicFramingCenter, f64) -> bool,
    {
        let zoom_floor = auto_zoom_state.advance_floor(request.frame_time_ns, request.auto_zoom);
        self.recenter_along_path(request.virtual_pose, request.frame_time_ns);

        let desired_swing = swing_vector(request.demand.swing);
        let mut probe = FitProbe {
            fits_in_bounds: &mut fits_in_bounds,
            swing_rad: [
                desired_swing[0] + self.swing_offset_rad[0],
                desired_swing[1] + self.swing_offset_rad[1],
            ],
            roll_rad: request.demand.roll_rad + self.roll_offset_rad,
            framing: request.framing,
            auto_zoom: zoom_floor,
        };

        if !probe.fits() {
            probe.raise_auto_zoom(request.auto_zoom);
        }
        if !probe.fits() {
            probe.pull_framing_to_center();
        }
        if !probe.fits() {
            probe.retreat_swing_then_roll();
        }

        auto_zoom_state.record_applied_zoom(probe.auto_zoom, request.auto_zoom);
        self.swing_offset_rad = [
            probe.swing_rad[0] - desired_swing[0],
            probe.swing_rad[1] - desired_swing[1],
        ];
        self.roll_offset_rad = probe.roll_rad - request.demand.roll_rad;

        let roll_limited = self.roll_offset_rad.abs() > NEGLIGIBLE_OFFSET_RAD;
        let swing_limited = self.swing_offset_rad[0].hypot(self.swing_offset_rad[1]) > NEGLIGIBLE_OFFSET_RAD;
        BoundedWarpParams {
            camera_correction: compose_correction(probe.swing_rad, probe.roll_rad),
            framing: probe.framing,
            applied_auto_zoom: probe.auto_zoom,
            boundary_clamped: roll_limited || swing_limited || probe.framing != request.framing,
            applied_roll_rad: probe.roll_rad,
            roll_limited,
        }
    }

    /// Возвращает смещение к центру не больше чем на [`RECENTER_PER_PATH`] от пути, который виртуальная
    /// камера сама прошла с прошлого кадра сверх «стояния на месте». Неподвижная картинка смещение не меняет.
    fn recenter_along_path(&mut self, virtual_pose: UnitQuat, frame_time_ns: i64) {
        let previous = self.last_frame.replace((virtual_pose, frame_time_ns));
        let Some((previous_pose, previous_time_ns)) = previous else {
            return;
        };
        let path_rad = vec_norm(previous_pose.inverse().then(virtual_pose).to_rotation_vector());
        let step_s = (frame_time_ns.saturating_sub(previous_time_ns) as f64 / 1e9)
            .clamp(FRAME_STEP_LIMITS_S.0, FRAME_STEP_LIMITS_S.1);
        let allowance_rad = RECENTER_PER_PATH * (path_rad - STILL_SPEED_RAD_S * step_s).max(0.0);
        if allowance_rad <= 0.0 {
            return;
        }

        let swing_norm = self.swing_offset_rad[0].hypot(self.swing_offset_rad[1]);
        if swing_norm > 0.0 {
            let remaining = (swing_norm - allowance_rad).max(0.0) / swing_norm;
            self.swing_offset_rad = [
                self.swing_offset_rad[0] * remaining,
                self.swing_offset_rad[1] * remaining,
            ];
        }
        let roll_norm = self.roll_offset_rad.abs();
        if roll_norm > 0.0 {
            self.roll_offset_rad *= (roll_norm - allowance_rad).max(0.0) / roll_norm;
        }
    }
}

/// Кандидат поправки одного кадра и доступ к проверке «влезает ли».
struct FitProbe<'a, F> {
    fits_in_bounds: &'a mut F,
    swing_rad: [f64; 2],
    roll_rad: f64,
    framing: DynamicFramingCenter,
    auto_zoom: f64,
}

impl<F> FitProbe<'_, F>
where
    F: FnMut(UnitQuat, DynamicFramingCenter, f64) -> bool,
{
    fn fits(&mut self) -> bool {
        self.fits_with(self.swing_rad, self.roll_rad)
    }

    fn fits_with(&mut self, swing_rad: [f64; 2], roll_rad: f64) -> bool {
        (self.fits_in_bounds)(compose_correction(swing_rad, roll_rad), self.framing, self.auto_zoom)
    }

    /// Шаг 2: наименьший страховочный зум, при котором кандидат влезает; если не влезает и на пределе —
    /// зум остаётся на пределе, чтобы следующим шагам досталось как можно больше запаса.
    fn raise_auto_zoom(&mut self, policy: AutoZoomPolicy) {
        let AutoZoomPolicy::Enabled { max_zoom, .. } = policy else {
            return;
        };
        let floor = self.auto_zoom;
        if max_zoom <= floor + 1e-5 {
            return;
        }
        self.auto_zoom = max_zoom;
        if !self.fits() {
            return;
        }
        let (mut too_small, mut enough) = (floor, max_zoom);
        for _ in 0..BOUNDARY_SEARCH_STEPS {
            self.auto_zoom = 0.5 * (too_small + enough);
            if self.fits() {
                enough = self.auto_zoom;
            } else {
                too_small = self.auto_zoom;
            }
        }
        self.auto_zoom = enough;
    }

    /// Шаг 3: если активен `VA4`, подтягивает виртуальный центр к середине кадра ровно настолько, чтобы
    /// кандидат влез; если не влезает и с центром посередине — оставляет центр посередине.
    fn pull_framing_to_center(&mut self) {
        let desired = self.framing;
        if desired.active != FramingTrackToggle::On {
            return;
        }
        let centered = DynamicFramingCenter {
            active: FramingTrackToggle::On,
            center_x: NormalizedCoord::CENTER,
            center_y: NormalizedCoord::CENTER,
            zoom: desired.zoom,
        };
        self.framing = centered;
        if !self.fits() {
            return;
        }
        let (mut too_little, mut enough) = (0.0_f64, 1.0_f64);
        for _ in 0..BOUNDARY_SEARCH_STEPS {
            let pull = 0.5 * (too_little + enough);
            self.framing = lerp_framing(desired, centered, pull);
            if self.fits() {
                enough = pull;
            } else {
                too_little = pull;
            }
        }
        self.framing = lerp_framing(desired, centered, enough);
    }

    /// Шаги 4–5: уменьшает сдвиг при неизменном крене, а если с этим креном не влезает даже нулевой
    /// сдвиг — обнуляет сдвиг и уменьшает крен.
    fn retreat_swing_then_roll(&mut self) {
        let roll_rad = self.roll_rad;
        if self.fits_with([0.0, 0.0], roll_rad) {
            self.swing_rad = self.nearest_fitting_swing();
            return;
        }
        self.swing_rad = [0.0, 0.0];
        if !self.fits_with([0.0, 0.0], 0.0) {
            // Не влезает даже тождественная поправка (у сенсора нет запаса под этот кадр): отдаём её как
            // самую безопасную; запасную тождественную сетку подставит владелец кадра.
            self.roll_rad = 0.0;
            return;
        }
        let kept = self.largest_fitting_fraction(|probe, fraction| probe.fits_with([0.0, 0.0], roll_rad * fraction));
        self.roll_rad = roll_rad * kept;
    }

    /// Ближайший к кандидату влезающий сдвиг: сначала пробуем ужать только одну ось (вторая сохраняется
    /// целиком и её стабилизация не страдает), иначе ужимаем обе оси пропорционально.
    fn nearest_fitting_swing(&mut self) -> [f64; 2] {
        let [x, y] = self.swing_rad;
        let roll_rad = self.roll_rad;
        let shrink_x_only = self.fits_with([0.0, y], roll_rad).then(|| {
            let kept = self.largest_fitting_fraction(|probe, fraction| probe.fits_with([x * fraction, y], roll_rad));
            ([x * kept, y], (1.0 - kept) * x.abs())
        });
        let shrink_y_only = self.fits_with([x, 0.0], roll_rad).then(|| {
            let kept = self.largest_fitting_fraction(|probe, fraction| probe.fits_with([x, y * fraction], roll_rad));
            ([x, y * kept], (1.0 - kept) * y.abs())
        });
        match (shrink_x_only, shrink_y_only) {
            (Some((by_x, moved_x)), Some((by_y, moved_y))) => {
                if moved_x <= moved_y {
                    by_x
                } else {
                    by_y
                }
            }
            (Some((swing, _)), None) | (None, Some((swing, _))) => swing,
            (None, None) => {
                let kept = self.largest_fitting_fraction(|probe, fraction| {
                    probe.fits_with([x * fraction, y * fraction], roll_rad)
                });
                [x * kept, y * kept]
            }
        }
    }

    /// Наибольшая доля `0..=1`, при которой `fits_at(доля)` ещё истинно (при доле `0` обязано быть истинно).
    fn largest_fitting_fraction(&mut self, mut fits_at: impl FnMut(&mut Self, f64) -> bool) -> f64 {
        let (mut fitting, mut overflowing) = (0.0_f64, 1.0_f64);
        for _ in 0..BOUNDARY_SEARCH_STEPS {
            let middle = 0.5 * (fitting + overflowing);
            if fits_at(self, middle) {
                fitting = middle;
            } else {
                overflowing = middle;
            }
        }
        fitting
    }
}

/// Вектор поворота сдвига `(x, y)` в осях камеры (составляющая `z` у чистого сдвига нулевая).
fn swing_vector(swing: UnitQuat) -> [f64; 2] {
    let vector = swing.to_rotation_vector();
    [vector[0], vector[1]]
}

/// Собирает поправку камеры из сдвига и крена: `R_corr = swing · R_z(roll)`.
fn compose_correction(swing_rad: [f64; 2], roll_rad: f64) -> UnitQuat {
    UnitQuat::from_rotation_vector([swing_rad[0], swing_rad[1], 0.0])
        .then(UnitQuat::from_axis_angle([0.0, 0.0, 1.0], roll_rad))
}

fn lerp_framing(a: DynamicFramingCenter, b: DynamicFramingCenter, t: f64) -> DynamicFramingCenter {
    let clamp_coord = |v: f64| NormalizedCoord::try_new(v.clamp(0.0, 1.0) as f32).unwrap_or(NormalizedCoord::CENTER);
    let cx = f64::from(a.center_x.value()) + t * (f64::from(b.center_x.value()) - f64::from(a.center_x.value()));
    let cy = f64::from(a.center_y.value()) + t * (f64::from(b.center_y.value()) - f64::from(a.center_y.value()));
    DynamicFramingCenter {
        active: a.active,
        center_x: clamp_coord(cx),
        center_y: clamp_coord(cy),
        zoom: a.zoom,
    }
}

#[cfg(test)]
#[path = "bounds_limiter_tests.rs"]
mod tests;
