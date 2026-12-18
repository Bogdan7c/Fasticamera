//! Память пути второй камеры на границе RAW-сцены (sim-04, E91, E99, FR87).
//!
//! # Что помнит путь второй камеры
//! Только удержание белого: белая по подсказкам HAL второй камеры держится на прежнем значении, пока новое не вышло
//! из полосы нечувствительности ([`super::stabilize_secondary_white`]), и срока давности у удержания нет. Шумодава,
//! совмещения, нашего AE и стабилизатора у второй камеры нет; её 3A вендорские, запросов к её сенсору рендер не ведёт.
//! Остальное — чистые кэши (параметры ISP, печь LUT, кольцо кадров) или память показа (пары кадров, PiP), которая
//! на картинку кадра второй камеры не влияет.
//!
//! # Граница
//! Номера кадров у потоков свои, поэтому граница второй камеры — метка сенсора первого кадра сцены основной камеры
//! (то же правило, что у ворот вторичного потока рекордера): память сбрасывается перед первым обработанным кадром
//! второй камеры с меткой не раньше неё. Метку рендер узнаёт, когда основная камера приняла первый кадр сцены;
//! кадры второй камеры в этот момент могут как не прийти ещё (обычно), так и уже быть обработанными (если они
//! доставлены раньше основных) — второй случай называется в событии, а не прячется
//! ([`SecondaryResetTiming::AfterSceneFramesWereProcessed`]).
//!
//! # Владелец
//! Автомат [`SecondarySceneReset`] владеет только состоянием границы; саму память сбрасывает координатор
//! ([`DualCamCoordinator::note_frame_for_scene_reset`]), а событие и запись журнала делает сессия камеры
//! (`session/scene_secondary.rs`).

use camera_contract::frame_passport::RawFramePassport;

use super::DualCamCoordinator;
use crate::viewfinder::{SceneFrameStamp, SecondaryResetTiming};

/// Сделанный сброс, ожидающий забора сессией камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct SecondaryResetDone {
    /// Метка первого кадра сцены основной камеры, нс.
    pub boundary_sensor_timestamp_ns: i64,
    /// Первый обработанный кадр второй камеры не раньше границы.
    pub frame: SceneFrameStamp,
    /// Успел ли сброс до первого кадра сцены второй камеры.
    pub timing: SecondaryResetTiming,
}

/// Что делать с памятью перед этим кадром второй камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SecondaryMemoryAction {
    /// Память остаётся (границы нет, кадр до неё или сброс уже сделан).
    Keep,
    /// Это первый кадр сцены второй камеры: память начинается заново перед ним.
    Reset,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    /// Границы нет.
    #[default]
    Idle,
    /// Метка границы известна, первый кадр второй камеры не раньше неё ещё не обработан.
    Waiting {
        boundary_sensor_timestamp_ns: i64,
        timing: SecondaryResetTiming,
    },
    /// Сброс сделан, сессия его ещё не забрала.
    Done(SecondaryResetDone),
    /// Сброс сделан и забран: до конца сцены новых решений нет.
    Reported,
}

/// Автомат границы сцены для второй камеры (только состояние, без GPU).
#[derive(Debug, Default)]
pub(super) struct SecondarySceneReset {
    phase: Phase,
    /// Наибольшая метка среди уже обработанных кадров второй камеры: по ней видно, что кадры сцены были обработаны
    /// раньше, чем рендер узнал границу.
    latest_processed_sensor_ns: Option<i64>,
}

impl SecondarySceneReset {
    /// Основная камера приняла первый кадр сцены с меткой `boundary_sensor_timestamp_ns`: граница известна.
    pub(super) fn begin(&mut self, boundary_sensor_timestamp_ns: i64) {
        let timing = match self.latest_processed_sensor_ns {
            Some(latest) if latest >= boundary_sensor_timestamp_ns => {
                SecondaryResetTiming::AfterSceneFramesWereProcessed
            }
            _ => SecondaryResetTiming::BeforeFirstSceneFrame,
        };
        self.phase = Phase::Waiting {
            boundary_sensor_timestamp_ns,
            timing,
        };
    }

    /// Сцена кончилась или путь снят: граница и невостребованный итог отменяются.
    pub(super) fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }

    /// Кадр второй камеры подготавливается к обработке: решает, сбрасывать ли память перед ним, и учитывает метку.
    pub(super) fn on_frame(&mut self, frame: SceneFrameStamp) -> SecondaryMemoryAction {
        let action = match self.phase {
            Phase::Waiting {
                boundary_sensor_timestamp_ns,
                timing,
            } if frame.sensor_timestamp_ns >= boundary_sensor_timestamp_ns => {
                self.phase = Phase::Done(SecondaryResetDone {
                    boundary_sensor_timestamp_ns,
                    frame,
                    timing,
                });
                SecondaryMemoryAction::Reset
            }
            Phase::Idle | Phase::Waiting { .. } | Phase::Done(_) | Phase::Reported => SecondaryMemoryAction::Keep,
        };
        self.latest_processed_sensor_ns = Some(
            self.latest_processed_sensor_ns
                .map_or(frame.sensor_timestamp_ns, |latest| {
                    latest.max(frame.sensor_timestamp_ns)
                }),
        );
        action
    }

    /// Забирает сделанный сброс (каждый выдаётся один раз).
    pub(super) fn take_done(&mut self) -> Option<SecondaryResetDone> {
        let Phase::Done(done) = self.phase else {
            return None;
        };
        self.phase = Phase::Reported;
        Some(done)
    }
}

impl DualCamCoordinator {
    /// Основная камера приняла первый кадр сцены: граница второй камеры известна.
    pub(in crate::vulkan_backend::camera) fn begin_scene_reset(&mut self, boundary_sensor_timestamp_ns: i64) {
        self.scene_reset.begin(boundary_sensor_timestamp_ns);
    }

    /// Сцена кончилась или путь снят.
    pub(in crate::vulkan_backend::camera) fn cancel_scene_reset(&mut self) {
        self.scene_reset.cancel();
    }

    /// Сделанный сброс, ещё не отданный сессии (каждый выдаётся один раз).
    pub(in crate::vulkan_backend::camera) fn take_finished_scene_reset(&mut self) -> Option<SecondaryResetDone> {
        self.scene_reset.take_done()
    }

    /// Вызывается для каждого нового кадра второй камеры ДО того, как по нему считается белая: первый кадр сцены
    /// начинает удержание белого заново. Сброс не трогает ничего, что является входом: белая подсказок HAL читается
    /// из самого кадра, а запасная белая задней камеры приходит снаружи и не затрагивается.
    pub(super) fn note_frame_for_scene_reset(&mut self, passport: &RawFramePassport) {
        let stamp = SceneFrameStamp {
            sequence: passport.sequence.0,
            sensor_timestamp_ns: passport.sensor_timestamp.as_nanos(),
        };
        if self.scene_reset.on_frame(stamp) == SecondaryMemoryAction::Reset {
            self.hal_white.reset();
            self.applied_white = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sequence: u64, sensor_timestamp_ns: i64) -> SceneFrameStamp {
        SceneFrameStamp {
            sequence,
            sensor_timestamp_ns,
        }
    }

    #[test]
    fn without_a_boundary_no_frame_resets_anything() {
        let mut reset = SecondarySceneReset::default();
        for index in 0..5 {
            assert_eq!(
                reset.on_frame(frame(index, 1_000 + index as i64)),
                SecondaryMemoryAction::Keep
            );
        }
        assert_eq!(reset.take_done(), None);
    }

    #[test]
    fn the_first_frame_not_earlier_than_the_boundary_resets_once_and_names_itself() {
        let mut reset = SecondarySceneReset::default();
        assert_eq!(reset.on_frame(frame(0, 900)), SecondaryMemoryAction::Keep);
        reset.begin(1_000);
        // Кадры раньше метки границы — до сцены: память им остаётся, сброса нет.
        assert_eq!(reset.on_frame(frame(1, 990)), SecondaryMemoryAction::Keep);
        assert_eq!(reset.take_done(), None, "сброс ещё не случился");
        // Кадр РОВНО с меткой границы уже сцена («не раньше»).
        assert_eq!(reset.on_frame(frame(2, 1_000)), SecondaryMemoryAction::Reset);
        assert_eq!(
            reset.on_frame(frame(3, 1_033)),
            SecondaryMemoryAction::Keep,
            "сброс один"
        );
        assert_eq!(
            reset.take_done(),
            Some(SecondaryResetDone {
                boundary_sensor_timestamp_ns: 1_000,
                frame: frame(2, 1_000),
                timing: SecondaryResetTiming::BeforeFirstSceneFrame,
            })
        );
        assert_eq!(reset.take_done(), None, "итог выдаётся один раз");
    }

    #[test]
    fn frames_processed_before_the_boundary_became_known_are_named_in_the_timing() {
        let mut reset = SecondarySceneReset::default();
        // Вторая камера доставила кадр с меткой 1_020 раньше, чем основная приняла кадр границы с меткой 1_000.
        assert_eq!(reset.on_frame(frame(0, 1_020)), SecondaryMemoryAction::Keep);
        reset.begin(1_000);
        assert_eq!(reset.on_frame(frame(1, 1_053)), SecondaryMemoryAction::Reset);
        assert_eq!(
            reset.take_done().map(|done| done.timing),
            Some(SecondaryResetTiming::AfterSceneFramesWereProcessed)
        );
    }

    #[test]
    fn a_cancelled_boundary_does_not_fire_and_drops_an_untaken_result() {
        let mut reset = SecondarySceneReset::default();
        reset.begin(1_000);
        reset.cancel();
        assert_eq!(reset.on_frame(frame(0, 2_000)), SecondaryMemoryAction::Keep);
        assert_eq!(reset.take_done(), None);

        reset.begin(3_000);
        assert_eq!(reset.on_frame(frame(1, 3_000)), SecondaryMemoryAction::Reset);
        reset.cancel();
        assert_eq!(reset.take_done(), None, "сцена кончилась: итог не нужен");
    }

    #[test]
    fn a_new_boundary_after_a_finished_scene_fires_again() {
        let mut reset = SecondarySceneReset::default();
        reset.begin(1_000);
        assert_eq!(reset.on_frame(frame(0, 1_000)), SecondaryMemoryAction::Reset);
        reset.take_done();
        reset.cancel();
        reset.begin(5_000);
        assert_eq!(reset.on_frame(frame(1, 4_999)), SecondaryMemoryAction::Keep);
        assert_eq!(reset.on_frame(frame(2, 5_010)), SecondaryMemoryAction::Reset);
    }
}
