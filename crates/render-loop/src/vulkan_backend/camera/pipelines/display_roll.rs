//! Контр-вращение показа видеоцепочки («окно в мир») на стороне рендера: из угла стабилизатора в поворот компоновщика
//! и учёт того, что реально ушло на экран.
//!
//! Угол приходит от стабилизатора в осях СЫРОГО БУФЕРА камеры (положительный — по часовой для зрителя буфера),
//! а компоновщик поворачивает в ЭКРАННЫХ координатах (положительный — по часовой для зрителя экрана). Показ с зеркалом
//! меняет направление «по часовой», поэтому знак меняется ровно один раз — в [`screen_clockwise_rad`]. Больше нигде
//! в рендере знак зеркала не пересчитывается.
//!
//! Кодер и файл поворот не видят: окно кодера (`live_full_frame_source`) собирается без него.
//!
//! # Что остаётся без поворота (решения)
//! * `Dual-Cam`: двухслойная композиция поворот не поддерживает, показ идёт без него и каждый такой показ считается
//!   ([`DisplayRollStats::skipped_dual_cam`]). Это открытый вопрос владельцу.
//! * Удержанный кадр (смена объектива): его картинка — копия выхода ISP без горизонта, угол нулевой.
//! * Подложка стекла и приборы при активной цепочке её выход не читают (стекло берёт чёрный фон, приборы пропускают
//!   кадр), поэтому поворота им не нужно.

use gpu_vulkan::compositor::LogicalRect;
use gpu_vulkan::display_roll::DisplayRoll;
use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};

use crate::viewfinder::{AppliedDisplayRoll, VideoHorizonFacts};

/// Что решено про поворот показа кадра цепочки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vulkan_backend::camera) enum RollDecision {
    /// Поворота нет: горизонта нет или угол нулевой.
    Straight,
    /// Показ поворачивается на этот экранный угол.
    Rolled(DisplayRoll),
    /// Угол не принят (не число или за пределом поворота показа): показ без поворота, отказ посчитан.
    Rejected,
}

/// Экранный угол по часовой стрелке для угла стабилизатора в осях буфера (см. модуль).
///
/// Единственное место, где знак зависит от зеркала: зеркальный показ разворачивает «по часовой» в обратную сторону.
pub(in crate::vulkan_backend::camera) fn screen_clockwise_rad(
    counter_rotation_rad: f64,
    mirror: HorizontalMirror,
) -> f64 {
    match mirror {
        HorizontalMirror::Off => counter_rotation_rad,
        HorizontalMirror::On => -counter_rotation_rad,
    }
}

/// Поворот показа для кадра с фактами `horizon`, показанного с зеркалом `mirror`.
pub(in crate::vulkan_backend::camera) fn roll_for(
    horizon: Option<VideoHorizonFacts>,
    mirror: HorizontalMirror,
) -> RollDecision {
    let Some(horizon) = horizon else {
        return RollDecision::Straight;
    };
    let screen_rad = screen_clockwise_rad(horizon.counter_rotation_rad, mirror);
    // Угол стабилизатора — f64, компоновщик считает в f32: не число и слишком большой угол ловит конструктор.
    match DisplayRoll::new(screen_rad as f32) {
        Ok(roll) if roll.is_identity() => RollDecision::Straight,
        Ok(roll) => RollDecision::Rolled(roll),
        Err(error) => {
            tracing::warn!(
                target: "fasticamera::render::display_roll",
                %error,
                counter_rotation_rad = horizon.counter_rotation_rad,
                "угол контр-вращения не принят: показ без поворота"
            );
            RollDecision::Rejected
        }
    }
}

/// Учёт поворота показа: последний реально отданный компоновщику и пропуски по причинам.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct DisplayRollStats {
    last_applied: Option<AppliedDisplayRoll>,
    skipped_dual_cam: u64,
}

impl DisplayRollStats {
    /// Окно, с которым показ пойдёт в компоновщик: двухслойная композиция поворот не поддерживает, поэтому он снимается
    /// и пропуск считается. Без `Dual-Cam` окно возвращается как есть.
    pub(in crate::vulkan_backend::camera) fn window_for_pip(&mut self, window: SourceWindow) -> SourceWindow {
        if window.display_roll().is_some() {
            self.skipped_dual_cam += 1;
        }
        window.without_display_roll()
    }

    /// Компоновка окна `window` на прямоугольник `destination` записана: запоминаем, что реально ушло в компоновщик.
    pub(in crate::vulkan_backend::camera) fn note_composed(&mut self, window: &SourceWindow, destination: LogicalRect) {
        self.last_applied = window.display_roll().map(|roll| AppliedDisplayRoll {
            screen_clockwise_rad: roll.clockwise_rad(),
            zoom: roll.zoom_for(destination.width, destination.height),
        });
    }

    /// Двухслойная композиция записана (поворот не применяется вовсе).
    pub(in crate::vulkan_backend::camera) fn note_composed_without_roll(&mut self) {
        self.last_applied = None;
    }

    /// Последний реально отданный поворот.
    pub(in crate::vulkan_backend::camera) fn last_applied(&self) -> Option<AppliedDisplayRoll> {
        self.last_applied
    }

    /// Показы `Dual-Cam`, где поворот был снят.
    pub(in crate::vulkan_backend::camera) fn skipped_dual_cam(&self) -> u64 {
        self.skipped_dual_cam
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewfinder::HorizonLeveling;

    fn facts(counter_rotation_rad: f64) -> VideoHorizonFacts {
        VideoHorizonFacts {
            counter_rotation_rad,
            file_tilt_rad: Some(0.0),
            leveling: HorizonLeveling::Level,
            missing_reference: false,
        }
    }

    #[test]
    fn mirrored_display_flips_the_clockwise_sign_exactly_once() {
        let counter = (-10.0_f64).to_radians();
        assert_eq!(screen_clockwise_rad(counter, HorizontalMirror::Off), counter);
        assert_eq!(screen_clockwise_rad(counter, HorizontalMirror::On), -counter);
        let off = roll_for(Some(facts(counter)), HorizontalMirror::Off);
        let on = roll_for(Some(facts(counter)), HorizontalMirror::On);
        let angle = |decision: RollDecision| match decision {
            RollDecision::Rolled(roll) => roll.clockwise_rad(),
            other => panic!("ждали поворот, получили {other:?}"),
        };
        assert!(angle(off) < 0.0, "против часовой на экране без зеркала");
        assert!(
            angle(on) > 0.0,
            "то же контр-вращение при зеркале — по часовой на экране"
        );
        assert!((angle(off) + angle(on)).abs() < 1e-6);
    }

    #[test]
    fn no_horizon_or_zero_angle_means_straight_and_bad_angles_are_rejected_not_silenced() {
        assert_eq!(roll_for(None, HorizontalMirror::Off), RollDecision::Straight);
        assert_eq!(roll_for(Some(facts(0.0)), HorizontalMirror::On), RollDecision::Straight);
        for bad in [f64::NAN, f64::INFINITY, 2.0, -3.0] {
            assert_eq!(
                roll_for(Some(facts(bad)), HorizontalMirror::Off),
                RollDecision::Rejected,
                "{bad}"
            );
        }
    }

    #[test]
    fn stats_remember_what_reached_the_compositor_and_count_dual_cam_skips() {
        let mut stats = DisplayRollStats::default();
        let destination = LogicalRect {
            x: 0,
            y: 0,
            width: 640,
            height: 360,
        };
        let content = ash::vk::Extent2D {
            width: 1280,
            height: 720,
        };
        let straight = SourceWindow::of_content(content);
        stats.note_composed(&straight, destination);
        assert_eq!(stats.last_applied(), None);

        let roll = DisplayRoll::new(0.3).unwrap();
        let rolled = straight.with_display_roll(roll);
        stats.note_composed(&rolled, destination);
        let applied = stats.last_applied().expect("поворот отдан");
        assert_eq!(applied.screen_clockwise_rad, 0.3);
        assert_eq!(applied.zoom, roll.zoom_for(640, 360));
        assert!(applied.zoom > 1.0);

        // Dual-Cam: поворот снимается, пропуск считается; окно без поворота пропуском не считается.
        assert_eq!(stats.window_for_pip(rolled), straight);
        assert_eq!(stats.skipped_dual_cam(), 1);
        assert_eq!(stats.window_for_pip(straight), straight);
        assert_eq!(stats.skipped_dual_cam(), 1);
        stats.note_composed_without_roll();
        assert_eq!(stats.last_applied(), None);
    }
}
