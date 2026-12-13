//! Живая ориентация ролика: куда в кадре направлен «верх для зрителя» и как он плавно меняется.
//!
//! До записи поворот телефона **не пересобирает** стабилизатор: новая четверть оборота приходит как
//! обычный вход [`LiveOrientation::set_live`], и «верх» плавно переезжает к ней за
//! [`UP_TRANSITION_DURATION`]. В момент нажатия «Запись» ориентация замораживается
//! ([`LiveOrientation::freeze_for_recording`]) — файл целиком пишется с одним «верхом», тем же, что уходит
//! в метатег поворота контейнера.
//!
//! # Что переход делает с траекторией
//! Ничего. Траектория сглаживания живёт в осях корпуса и от «верха» не зависит; меняется только цель
//! выравнивания крена в режиме `Horizon`. Очередь `look-ahead`, история поз и авто-зум не сбрасываются.
//!
//! # Часы перехода
//! Переход идёт по **времени кадров** (момент середины экспозиции кадра, который сейчас выдаётся), а не
//! по настенным часам: результат детерминирован и не зависит от того, как быстро крутится поток рендера.

use std::time::Duration;

use crate::config::VideoOrientationHint;

/// Длительность плавного переезда «верха» при повороте телефона на четверть оборота.
/// Близка к системной анимации поворота интерфейса (`0.3–0.4 с`).
pub const UP_TRANSITION_DURATION: Duration = Duration::from_millis(400);

/// Направление «верх для зрителя» в плоскости буфера камеры как непрерывный угол.
///
/// Угол — это поворот ролика для зрителя по часовой стрелке, тот же, что у
/// [`VideoOrientationHint`] и у метатега поворота MP4: `0` — альбом, `π/2` — портрет и так далее.
/// В осях буфера (`+x` вправо, `+y` вниз) вектор «верх» равен `(−sin α, −cos α)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpDirection {
    clockwise_rad: f64,
}

impl UpDirection {
    /// «Верх» при повороте ролика на `clockwise_rad` радиан по часовой стрелке.
    #[must_use]
    pub const fn from_clockwise_rad(clockwise_rad: f64) -> Self {
        Self { clockwise_rad }
    }

    /// Угол поворота ролика по часовой стрелке, радианы (не приведён к одному обороту).
    #[must_use]
    pub const fn clockwise_rad(self) -> f64 {
        self.clockwise_rad
    }

    /// Единичный вектор «верх для зрителя» в осях сырого буфера камеры (`+x` вправо, `+y` вниз).
    #[must_use]
    pub fn in_buffer(self) -> [f64; 2] {
        [-self.clockwise_rad.sin(), -self.clockwise_rad.cos()]
    }
}

impl From<VideoOrientationHint> for UpDirection {
    fn from(hint: VideoOrientationHint) -> Self {
        Self::from_clockwise_rad(hint.clockwise_rad())
    }
}

/// Что стало с запросом новой живой ориентации.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrientationUpdate {
    /// Ориентация та же, что уже установлена: ничего не изменилось.
    Unchanged,
    /// Начат плавный переезд «верха» к новой ориентации.
    TransitionStarted,
    /// Идёт запись, ориентация заморожена: запрос проигнорирован, файл пишется с прежним «верхом».
    IgnoredWhileFrozen,
}

/// Закреплена ли ориентация за идущей записью.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrientationLock {
    /// Ориентация следует за телефоном.
    Live,
    /// Ориентация заморожена на время записи.
    FrozenForRecording,
}

/// Незавершённый переезд «верха» между двумя углами.
#[derive(Debug, Clone, Copy, PartialEq)]
struct UpTransition {
    from_rad: f64,
    start_ns: i64,
}

/// Закреплена ли ориентация за идущей записью (для снимка долгой памяти).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrientationLockMemory {
    /// Ориентация следует за телефоном.
    Live,
    /// Ориентация заморожена на время записи.
    FrozenForRecording,
}

/// Незавершённый переезд «верха» в снимке долгой памяти.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpTransitionMemory {
    /// Угол «верха» в начале переезда, радианы (по часовой, «развёрнутый»).
    pub from_rad: f64,
    /// Момент начала переезда, нс.
    pub start_ns: i64,
}

/// Долгая память живой ориентации (см. [`crate::StabilizerLongMemory`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrientationMemory {
    /// Четверть оборота, к которой идёт или пришёл «верх».
    pub target: VideoOrientationHint,
    /// Угол цели в «развёрнутом» виде, радианы.
    pub target_rad: f64,
    /// Незавершённый переезд.
    pub transition: Option<UpTransitionMemory>,
    /// Заморожена ли ориентация на запись.
    pub lock: OrientationLockMemory,
    /// Момент последнего выданного кадра, нс.
    pub last_frame_ns: Option<i64>,
}

/// Владелец ориентации ролика внутри стабилизатора.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveOrientation {
    target: VideoOrientationHint,
    /// Угол цели в «развёрнутом» виде (может выходить за один оборот, чтобы путь всегда был кратчайшим).
    target_rad: f64,
    transition: Option<UpTransition>,
    lock: OrientationLock,
    last_frame_ns: Option<i64>,
}

impl LiveOrientation {
    /// Ориентация без перехода и без заморозки (старый путь: ориентация из конфигурации при создании).
    #[must_use]
    pub fn new(initial: VideoOrientationHint) -> Self {
        Self {
            target: initial,
            target_rad: initial.clockwise_rad(),
            transition: None,
            lock: OrientationLock::Live,
            last_frame_ns: None,
        }
    }

    /// Снимок долгой памяти ориентации.
    #[must_use]
    pub const fn memory(&self) -> OrientationMemory {
        OrientationMemory {
            target: self.target,
            target_rad: self.target_rad,
            transition: match self.transition {
                Some(transition) => Some(UpTransitionMemory {
                    from_rad: transition.from_rad,
                    start_ns: transition.start_ns,
                }),
                None => None,
            },
            lock: match self.lock {
                OrientationLock::Live => OrientationLockMemory::Live,
                OrientationLock::FrozenForRecording => OrientationLockMemory::FrozenForRecording,
            },
            last_frame_ns: self.last_frame_ns,
        }
    }

    /// Возвращает ориентацию к снимку долгой памяти (только для повтора на ПК).
    #[cfg(feature = "replay")]
    pub fn restore_memory(&mut self, memory: OrientationMemory) {
        self.target = memory.target;
        self.target_rad = memory.target_rad;
        self.transition = memory.transition.map(|transition| UpTransition {
            from_rad: transition.from_rad,
            start_ns: transition.start_ns,
        });
        self.lock = match memory.lock {
            OrientationLockMemory::Live => OrientationLock::Live,
            OrientationLockMemory::FrozenForRecording => OrientationLock::FrozenForRecording,
        };
        self.last_frame_ns = memory.last_frame_ns;
    }

    /// Ориентация, к которой сейчас идёт или уже пришёл «верх».
    #[must_use]
    pub const fn target(&self) -> VideoOrientationHint {
        self.target
    }

    /// Заморожена ли ориентация на время записи.
    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        matches!(self.lock, OrientationLock::FrozenForRecording)
    }

    /// Сообщает новую ориентацию телефона. Вне записи запускает плавный переезд «верха» по кратчайшей
    /// дуге; переворот ровно на `180°` идёт по часовой стрелке. Если переезд уже шёл, новый стартует из
    /// текущего промежуточного угла — без скачка.
    pub fn set_live(&mut self, orientation: VideoOrientationHint) -> OrientationUpdate {
        if self.is_frozen() {
            return OrientationUpdate::IgnoredWhileFrozen;
        }
        if orientation == self.target {
            return OrientationUpdate::Unchanged;
        }
        let current_rad = self
            .last_frame_ns
            .map_or(self.target_rad, |now_ns| self.angle_at(now_ns));
        self.retarget(orientation, current_rad);
        // До первого кадра показывать нечего: переезд не нужен, «верх» сразу на месте.
        self.transition = self.last_frame_ns.map(|start_ns| UpTransition {
            from_rad: current_rad,
            start_ns,
        });
        OrientationUpdate::TransitionStarted
    }

    /// Замораживает ориентацию на время записи ровно в том значении, которое получает контейнер файла.
    ///
    /// Незавершённый переезд **обрывается сразу**: все кадры, выданные после этого вызова (в том числе уже
    /// стоявшие в очереди `look-ahead`), получают замороженный «верх», поэтому в файле он постоянен с первого
    /// кадра. Плата — один скачок превью на остаток переезда, и только если «Запись» нажата в первые
    /// [`UP_TRANSITION_DURATION`] после поворота телефона.
    pub fn freeze_for_recording(&mut self, file_orientation: VideoOrientationHint) {
        let current_rad = self.target_rad;
        self.retarget(file_orientation, current_rad);
        self.transition = None;
        self.lock = OrientationLock::FrozenForRecording;
    }

    /// Снимает заморозку после остановки записи: ориентация снова следует за телефоном.
    pub fn release_after_recording(&mut self) {
        self.lock = OrientationLock::Live;
    }

    /// Забывает время кадров (сброс потока): ориентация и заморозка сохраняются, переезд завершается.
    pub fn reset_frame_clock(&mut self) {
        self.transition = None;
        self.last_frame_ns = None;
    }

    /// «Верх для зрителя» для кадра с моментом середины экспозиции `frame_time_ns`.
    pub fn up_direction_at(&mut self, frame_time_ns: i64) -> UpDirection {
        let angle_rad = self.angle_at(frame_time_ns);
        self.last_frame_ns = Some(frame_time_ns);
        if self
            .transition
            .is_some_and(|transition| transition_progress(transition, frame_time_ns) >= 1.0)
        {
            self.transition = None;
        }
        UpDirection::from_clockwise_rad(angle_rad)
    }

    /// Угол «верха» в момент `time_ns`: `α(t) = α₀ + (α₁ − α₀) · s(x)`, где `x` — доля прошедшего времени
    /// переезда, `s(x) = x²·(3 − 2x)` — `smoothstep` (нулевая скорость в начале и в конце).
    fn angle_at(&self, time_ns: i64) -> f64 {
        let Some(transition) = self.transition else {
            return self.target_rad;
        };
        let progress = transition_progress(transition, time_ns);
        let eased = progress * progress * (3.0 - 2.0 * progress);
        transition.from_rad + (self.target_rad - transition.from_rad) * eased
    }

    /// Ставит новую цель, выбирая её «развёрнутый» угол ближайшим к `from_rad` (кратчайшая дуга).
    fn retarget(&mut self, orientation: VideoOrientationHint, from_rad: f64) {
        self.target = orientation;
        self.target_rad = from_rad + shortest_arc_rad(from_rad, orientation.clockwise_rad());
    }
}

/// Доля переезда `0..=1`, пройденная к моменту `time_ns`.
fn transition_progress(transition: UpTransition, time_ns: i64) -> f64 {
    let elapsed_s = time_ns.saturating_sub(transition.start_ns) as f64 / 1e9;
    (elapsed_s / UP_TRANSITION_DURATION.as_secs_f64()).clamp(0.0, 1.0)
}

/// Кратчайший поворот от угла `from_rad` к углу `to_rad`, радианы в `(−π, π]`: ровно пол-оборота — по часовой.
fn shortest_arc_rad(from_rad: f64, to_rad: f64) -> f64 {
    let full_turn = 2.0 * std::f64::consts::PI;
    let wrapped = (to_rad - from_rad).rem_euclid(full_turn);
    // Допуск ловит «ровно 180°» с погрешностью вычислений, чтобы направление было предсказуемым.
    if wrapped > std::f64::consts::PI + 1e-9 {
        wrapped - full_turn
    } else {
        wrapped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_NS: i64 = 16_666_667;

    #[test]
    fn up_vector_matches_quarter_turn_table_of_the_container_hint() {
        for hint in [
            VideoOrientationHint::Landscape0,
            VideoOrientationHint::Portrait90,
            VideoOrientationHint::ReverseLandscape180,
            VideoOrientationHint::ReversePortrait270,
        ] {
            let continuous = UpDirection::from(hint).in_buffer();
            let table = hint.target_up_in_buffer();
            assert!(
                (continuous[0] - table[0]).abs() < 1e-12 && (continuous[1] - table[1]).abs() < 1e-12,
                "{hint:?}: {continuous:?} против {table:?}"
            );
        }
    }

    #[test]
    fn quarter_turn_moves_up_smoothly_and_ends_exactly_on_target() {
        let mut orientation = LiveOrientation::new(VideoOrientationHint::Portrait90);
        assert_eq!(
            orientation.up_direction_at(0).clockwise_rad(),
            std::f64::consts::FRAC_PI_2
        );
        assert_eq!(
            orientation.set_live(VideoOrientationHint::Landscape0),
            OrientationUpdate::TransitionStarted
        );

        let frames = (UP_TRANSITION_DURATION.as_nanos() as i64 / FRAME_NS) + 3;
        // Самый быстрый шаг smoothstep: 1.5 · (90° / длительность) за один кадр.
        let max_step = 1.5 * std::f64::consts::FRAC_PI_2 * FRAME_NS as f64 / UP_TRANSITION_DURATION.as_nanos() as f64;
        let mut previous = std::f64::consts::FRAC_PI_2;
        for frame in 1..=frames {
            let angle = orientation.up_direction_at(frame * FRAME_NS).clockwise_rad();
            assert!(angle <= previous + 1e-12, "кадр {frame}: «верх» пошёл назад");
            assert!(
                previous - angle <= max_step + 1e-9,
                "кадр {frame}: скачок {}°",
                (previous - angle).to_degrees()
            );
            previous = angle;
        }
        assert!(
            previous.abs() < 1e-12,
            "после перехода «верх» ровно в альбомной: {previous}"
        );
        assert_eq!(orientation.target(), VideoOrientationHint::Landscape0);
        assert_eq!(
            orientation.set_live(VideoOrientationHint::Landscape0),
            OrientationUpdate::Unchanged
        );
    }

    #[test]
    fn retarget_in_flight_continues_from_current_angle_along_shortest_arc() {
        let mut orientation = LiveOrientation::new(VideoOrientationHint::Landscape0);
        orientation.up_direction_at(0);
        orientation.set_live(VideoOrientationHint::ReversePortrait270);
        // Кратчайшая дуга 0° → 270° идёт против часовой: через −90°, а не через +270°.
        let mid = orientation.up_direction_at(12 * FRAME_NS).clockwise_rad();
        assert!(mid < 0.0 && mid > -std::f64::consts::FRAC_PI_2, "середина пути {mid}");

        // Телефон вернули обратно на полпути: новый переезд стартует из достигнутого угла.
        orientation.set_live(VideoOrientationHint::Landscape0);
        let right_after = orientation.up_direction_at(12 * FRAME_NS).clockwise_rad();
        assert!(
            (right_after - mid).abs() < 1e-12,
            "скачок при смене цели: {mid} → {right_after}"
        );
        let settled = orientation
            .up_direction_at(12 * FRAME_NS + 1_000_000_000)
            .clockwise_rad();
        assert!(settled.abs() < 1e-12);

        // Переворот ровно на 180° идёт по часовой стрелке.
        orientation.set_live(VideoOrientationHint::ReverseLandscape180);
        let half_turn_mid = orientation
            .up_direction_at(12 * FRAME_NS + 1_200_000_000)
            .clockwise_rad();
        assert!(half_turn_mid > 0.0 && half_turn_mid < std::f64::consts::PI);
    }

    #[test]
    fn freeze_snaps_to_file_orientation_and_ignores_rotation_until_released() {
        let mut orientation = LiveOrientation::new(VideoOrientationHint::Portrait90);
        orientation.up_direction_at(0);
        orientation.set_live(VideoOrientationHint::Landscape0);
        let in_flight = orientation.up_direction_at(6 * FRAME_NS).clockwise_rad();
        assert!(in_flight > 0.1, "переезд ещё идёт: {in_flight}");

        // Нажата «Запись»: «верх» сразу равен ориентации файла, переезд оборван.
        orientation.freeze_for_recording(VideoOrientationHint::Landscape0);
        assert!(orientation.is_frozen());
        assert!(orientation.up_direction_at(7 * FRAME_NS).clockwise_rad().abs() < 1e-12);

        // Поворот телефона во время записи не меняет «верх» файла.
        assert_eq!(
            orientation.set_live(VideoOrientationHint::Portrait90),
            OrientationUpdate::IgnoredWhileFrozen
        );
        assert!(orientation.up_direction_at(60 * FRAME_NS).clockwise_rad().abs() < 1e-12);
        assert_eq!(orientation.target(), VideoOrientationHint::Landscape0);

        // После остановки записи ориентация снова живая.
        orientation.release_after_recording();
        assert_eq!(
            orientation.set_live(VideoOrientationHint::Portrait90),
            OrientationUpdate::TransitionStarted
        );
    }

    #[test]
    fn orientation_set_before_the_first_frame_applies_without_a_transition() {
        let mut orientation = LiveOrientation::new(VideoOrientationHint::Landscape0);
        orientation.set_live(VideoOrientationHint::Portrait90);
        assert!((orientation.up_direction_at(0).clockwise_rad() - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    }
}
