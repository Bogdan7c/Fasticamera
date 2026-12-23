//! Когда кадр должен быть подан: отрезки времени, стоп-кадр и прыжки часов.
//!
//! Метка прогона кадра и есть его срок (плюс задержка доставки). У нового кадра она берётся из отрезка, у повтора
//! стоп-кадра — на записанный интервал позже прошлой, поэтому поток кадров не видит ни разрыва, ни потери камеры.

use std::sync::Arc;

use super::director::{Position, Take};
use super::feeder::Feeder;
use super::playlist::{Playlist, Shot};
use super::transport::lock_director;
use crate::journal::StreamRole;
use crate::scene_time::LifePaceReason;
use crate::timeline::{Leg, LegKind, PlaybackTimeline};

/// Держит ли вторая камера прыжки основной на предельной скорости и точном шаге.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum FollowerHold {
    /// Приложение берёт её кадры: основная не уходит вперёд, пока вторая не подала наступившие.
    #[default]
    Holds,
    /// Не брало дольше срока простоя: основная не ждёт, пока приложение снова не заберёт поданное.
    Released {
        /// Подано ли хоть что-то после отпускания: пустая очередь только что начатого потока ни о чём не говорит.
        offered: bool,
    },
}

impl FollowerHold {
    pub(super) fn release(&mut self) {
        *self = Self::Released { offered: false };
    }

    /// Кадр принят приложением в очередь.
    pub(super) fn note_offered(&mut self) {
        if let Self::Released { offered } = self {
            *offered = true;
        }
    }

    /// Очередь видоискателя пуста: всё поданное забрали.
    pub(super) fn note_drained(&mut self) {
        if *self == (Self::Released { offered: true }) {
            *self = Self::Holds;
        }
    }
}

/// Где кадр на часах прогона.
#[derive(Debug, Clone)]
pub(super) struct FrameTiming {
    /// Отрезок кадра: его называет журнал.
    pub(super) leg: Leg,
    /// Метка прогона кадра.
    pub(super) pc_ns: i64,
    /// Для повтора на своём стоп-кадре: до какой метки датчики должны отдать неподвижные отсчёты.
    pub(super) still_horizon_ns: Option<i64>,
}

impl Feeder {
    /// Метка кадра позиции. Первому кадру после начала потока, остановки или стоп-кадра заводит отрезок.
    pub(super) fn timing_for(&mut self, position: Position, shot: &Shot) -> FrameTiming {
        match position.take {
            Take::Advance => self.advance_timing(position.index, shot),
            Take::Repeat => self.repeat_timing(position.index, shot),
        }
    }

    /// Вторая камера называет срок своего следующего кадра: раньше него часы основной прыгать могут, позже — нет.
    pub(super) fn note_follower_due(&self, deadline_ns: i64) {
        if self.followed_offset.is_some() && self.follower_hold == FollowerHold::Holds {
            self.stage.set_follower_due(Some(deadline_ns));
        }
    }

    /// Прыгают ли часы к сроку этого кадра вместо ожидания: предельный темп. Стоп-кадр и пауза идут в темпе записи.
    pub(super) fn runs_unlimited(&self, position: Position) -> bool {
        self.role == StreamRole::Primary
            && position.take == Take::Advance
            && self.stage.transport.pace() == camera_source::PlaybackPace::Unlimited
            && !lock_director(&self.source.director).is_paused()
    }

    /// Переносит часы к сроку кадра и отдаёт всё, что датчики к нему накопили. `false` — вторая камера ещё не подала
    /// кадры, чей срок уже наступил: прыгать рано.
    pub(super) fn jump_to(&mut self, deadline_ns: i64) -> bool {
        if self.stage.follower_behind(self.stage.time.boottime_ns()) {
            self.pause(self.stage.config.wait_step);
            return false;
        }
        self.stage.time.advance_to(deadline_ns);
        self.stage.timeline.pump_sensors();
        true
    }

    /// Материал кончился и стоит — или снова идёт: на стоп-кадре часы идут в темпе жизни.
    pub(super) fn note_end_of_scene(&self, holding: bool) {
        if self.role != StreamRole::Primary {
            return;
        }
        if holding {
            self.stage.time.hold_life_pace(LifePaceReason::EndOfScene);
        } else {
            self.stage.time.release_life_pace(LifePaceReason::EndOfScene);
        }
    }

    /// Шкала, на которой эта камера заводит свои отрезки.
    pub(super) fn timeline_of_role(&self) -> &PlaybackTimeline {
        match self.role {
            StreamRole::Secondary => &self.own_timeline,
            StreamRole::Primary | StreamRole::Standby => &self.stage.timeline,
        }
    }

    /// Записанный интервал кадра `index`: с ним повторяется стоп-кадр.
    pub(super) fn period_ns(&self, index: usize, run: usize) -> i64 {
        let fps = self.source.run(run).map_or(0, |run| run.recorded_fps());
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        recorded_period_ns(&playlist, index, 1_000_000_000 / i64::from(fps.max(1)))
    }

    fn advance_timing(&mut self, index: usize, shot: &Shot) -> FrameTiming {
        // Вторая камера рядом с основной своих отрезков не заводит: сдвиг берёт у основной.
        if let Some(shift_ns) = self.followed_offset
            && let Some(leg) = self.anchor.clone()
        {
            let period_ns = self.period_ns(index, shot.run);
            let mapped = shot.scene_ns + shift_ns;
            // Метки потока растут всегда, даже если сдвиг основной ещё не успел дойти.
            let pc_ns = match self.last_pc_ns {
                Some(last) if mapped < last + period_ns / 2 => last + period_ns,
                _ => mapped,
            };
            return FrameTiming {
                leg,
                pc_ns,
                still_horizon_ns: None,
            };
        }
        let leg = match self.anchor.clone() {
            Some(leg) if matches!(leg.kind, LegKind::Still { .. }) => self.leave_still(&leg, shot),
            Some(leg) => leg,
            None => self.begin_running_leg(shot),
        };
        FrameTiming {
            pc_ns: leg.to_pc(shot.scene_ns),
            leg,
            still_horizon_ns: None,
        }
    }

    /// Мир снова пошёл: кадр `shot` встаёт через записанный интервал после последнего повтора.
    fn leave_still(&mut self, still: &Leg, shot: &Shot) -> Leg {
        let Some(last_pc_ns) = self.last_pc_ns.filter(|_| shot.scene_ns > still.scene_start_ns) else {
            return self.begin_running_leg(shot);
        };
        let resumed = self
            .timeline_of_role()
            .resume_leg(still.scene.clone(), still.scene_start_ns, last_pc_ns);
        self.anchor = Some(resumed.clone());
        resumed
    }

    /// Новый отсчёт с этого кадра.
    ///
    /// Основная камера той же сцены сдвиг меток не уменьшает: если кадр «ещё не наступил» (самый первый кадр прогона,
    /// пропущенная запись на паузе, смена объектива вперёд), часы прыгают к нему, и метки идут как записаны.
    fn begin_running_leg(&mut self, shot: &Shot) -> Leg {
        let now = self.stage.time.boottime_ns();
        let scene = self.source.scene();
        let leg = if self.role == StreamRole::Secondary {
            let period_ns = self
                .source
                .run(shot.run)
                .map_or(0, |run| 1_000_000_000 / i64::from(run.recorded_fps().max(1)));
            let start = self.stage.align_to_primary(now, period_ns);
            self.own_timeline.begin_leg(scene, shot.scene_ns, start)
        } else {
            let least_shift_ns = match self.stage.timeline.current() {
                // Самый первый кадр прогона: сдвиг ноль.
                None => Some(0),
                Some(previous) if previous.scene == scene => Some(previous.shift_ns()),
                // Другая сцена — другие часы съёмки: сдвиг какой получится.
                Some(_) => None,
            };
            let start = least_shift_ns.map_or(now, |shift_ns| now.max(shot.scene_ns + shift_ns));
            self.stage.time.advance_to(start);
            self.stage.timeline.begin_leg(scene, shot.scene_ns, start)
        };
        self.anchor = Some(leg.clone());
        leg
    }

    fn repeat_timing(&mut self, index: usize, shot: &Shot) -> FrameTiming {
        let period_ns = self.period_ns(index, shot.run);
        let now = self.stage.time.boottime_ns();
        let standing = self.anchor.clone().filter(|leg| {
            self.followed_offset.is_some()
                || (matches!(leg.kind, LegKind::Still { .. }) && leg.scene_start_ns == shot.scene_ns)
        });
        // Поток, начатый прямо на стоп-кадре (перенастройка на паузе, подготовка пошагового прогона), начинается
        // «сейчас». Срок первого повтора называется один раз — отрезком стоп-кадра: брать «сейчас» на каждой проверке
        // значило бы отодвигать срок вечно.
        let pc_ns = match (self.last_pc_ns, &standing) {
            (Some(last), _) => last + period_ns,
            (None, Some(still)) if matches!(still.kind, LegKind::Still { .. }) => still.to_pc(shot.scene_ns),
            (None, _) => now,
        };
        let leg = match standing {
            Some(leg) => leg,
            None => {
                let frame_pc_ns = self.last_pc_ns.unwrap_or(pc_ns);
                let still = self
                    .timeline_of_role()
                    .begin_still(self.source.scene(), shot.scene_ns, now, frame_pc_ns);
                self.anchor = Some(still.clone());
                still
            }
        };
        FrameTiming {
            leg,
            pc_ns,
            still_horizon_ns: self.followed_offset.is_none().then_some(pc_ns + period_ns),
        }
    }

    /// Стоит ли вторая камера вместе с основной, идущей по отрезку `primary`.
    pub(super) fn stands_with_primary(&self, primary: &Leg) -> bool {
        let (next_index, next) = {
            let director = lock_director(&self.source.director);
            let index = director.next_index();
            (
                index,
                director
                    .playlist()
                    .shots
                    .get(index)
                    .map(|shot| (shot.scene_ns, shot.run)),
            )
        };
        let Some((scene_ns, run)) = next else {
            return false;
        };
        let period_ns = self.period_ns(next_index.saturating_sub(1), run);
        match primary.kind {
            // Кадры, снятые не позже стоящего кадра основной, сначала подаются: пара остаётся парой.
            LegKind::Still { .. } => scene_ns > primary.scene_start_ns + period_ns / 2,
            // Основная пошла дальше после своих повторов: столько же повторяет и вторая.
            LegKind::Resumed => self
                .last_pc_ns
                .is_some_and(|last| primary.to_pc(scene_ns) >= last + period_ns + period_ns / 2),
            LegKind::Running => false,
        }
    }
}

/// Интервал съёмки у кадра `index`: до следующего или от предыдущего, если там не дыра; иначе `nominal_ns`.
fn recorded_period_ns(playlist: &Playlist, index: usize, nominal_ns: i64) -> i64 {
    let regular = |from: usize, to: usize| {
        let gap = playlist.shots.get(to)?.scene_ns - playlist.shots.get(from)?.scene_ns;
        (gap > 0 && gap <= nominal_ns + nominal_ns / 2).then_some(gap)
    };
    regular(index, index + 1)
        .or_else(|| regular(index.checked_sub(1)?, index))
        .unwrap_or(nominal_ns)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(timestamps: &[i64]) -> Playlist {
        Playlist {
            shots: timestamps
                .iter()
                .map(|&scene_ns| Shot {
                    run: 0,
                    item: 0,
                    scene_ns,
                    recorded_frame_number: None,
                    gaps_before: Vec::new(),
                    phone_queue: crate::phone_tempo::PhoneQueue::Kept,
                })
                .collect(),
            run_cameras: Vec::new(),
            first_useful_ns: None,
        }
    }

    #[test]
    fn a_still_frame_repeats_at_the_recorded_interval_and_never_at_a_hole() {
        let shots = playlist(&[1_000, 1_101, 1_200, 1_600]);
        assert_eq!(recorded_period_ns(&shots, 0, 100), 101);
        // Следующий интервал — дыра (потерянные кадры): берётся предыдущий.
        assert_eq!(recorded_period_ns(&shots, 2, 100), 99);
        // Дыра с обеих сторон последнего кадра — номинал.
        assert_eq!(recorded_period_ns(&shots, 3, 100), 100);
        assert_eq!(recorded_period_ns(&playlist(&[5]), 0, 100), 100);
    }
}
