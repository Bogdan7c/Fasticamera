//! Шкала воспроизведения: единственное место, где время сцены переводится на часы ПК (E55).
//!
//! Метки сцены записаны в `CLOCK_BOOTTIME` телефона. Запись видео, гироскоп, звук и журнал сравнивают их с часами
//! устройства, поэтому все они получают метку, сдвинутую ОДНИМ числом. Интервалы между метками не меняются: по ним
//! поток кадров узнаёт потерю камеры, а стабилизатор — момент кадра.
//!
//! Сдвиг постоянен внутри отрезка ([`Leg`]). Новый отрезок начинается там, где на телефоне начался бы новый поток:
//! старт, виток петли, смена камеры, долгий простой приложения. Часы ПК идут только вперёд, поэтому метки нового
//! отрезка всегда позже меток прежнего.

use std::sync::{Arc, Mutex, PoisonError};

/// Номер отрезка: растёт с каждым новым.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LegId(u64);

impl LegId {
    /// Число для журнала прогона.
    pub const fn number(self) -> u64 {
        self.0
    }
}

/// Имя сцены (её каталога): звук и датчики играют из той же сцены, что и кадры.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SceneName(pub Arc<str>);

/// Отрезок воспроизведения с одним сдвигом времени.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    pub id: LegId,
    pub scene: SceneName,
    /// Метка сцены (нс, часы телефона), с которой начат отрезок.
    pub scene_start_ns: i64,
    /// Тот же момент на часах ПК (`CLOCK_BOOTTIME`, нс).
    pub pc_start_ns: i64,
    /// Где отрезок кончился на часах ПК; `None` — ещё идёт.
    pub pc_end_ns: Option<i64>,
}

impl Leg {
    /// Метка сцены → часы ПК.
    pub const fn to_pc(&self, scene_ns: i64) -> i64 {
        scene_ns - self.scene_start_ns + self.pc_start_ns
    }

    /// Часы ПК → метка сцены.
    pub const fn to_scene(&self, pc_ns: i64) -> i64 {
        pc_ns - self.pc_start_ns + self.scene_start_ns
    }
}

/// Шкала воспроизведения одного источника. Клоны смотрят на одну шкалу.
///
/// Пишет в неё поток подачи кадров основной камеры, читают датчики, звук и вторая камера.
#[derive(Debug, Clone, Default)]
pub struct PlaybackTimeline {
    state: Arc<Mutex<TimelineState>>,
}

#[derive(Debug, Default)]
struct TimelineState {
    legs_started: u64,
    current: Option<Leg>,
}

impl PlaybackTimeline {
    /// Начинает отрезок: метка сцены `scene_start_ns` приходится на момент ПК `now_pc_ns`.
    ///
    /// Момент, который не позже начала прежнего отрезка, сдвигается вперёд: метки на шкале ПК не убывают никогда.
    pub fn begin_leg(&self, scene: SceneName, scene_start_ns: i64, now_pc_ns: i64) -> Leg {
        let mut state = self.lock();
        let not_before = state.current.as_ref().map_or(i64::MIN, |previous| {
            previous.pc_end_ns.unwrap_or(previous.pc_start_ns).saturating_add(1)
        });
        state.legs_started += 1;
        let leg = Leg {
            id: LegId(state.legs_started),
            scene,
            scene_start_ns,
            pc_start_ns: now_pc_ns.max(not_before),
            pc_end_ns: None,
        };
        state.current = Some(leg.clone());
        leg
    }

    /// Кончает отрезок `leg` в момент `pc_ns`: материал замер или приложение закрыло камеру. Чужой отрезок (уже
    /// начат следующий) не трогает.
    pub fn end_leg(&self, leg: LegId, pc_ns: i64) {
        let mut state = self.lock();
        if let Some(current) = state.current.as_mut().filter(|current| current.id == leg) {
            current.pc_end_ns = Some(pc_ns.max(current.pc_start_ns));
        }
    }

    /// Последний отрезок, в том числе уже законченный; `None` — ничего ещё не играло.
    pub fn current(&self) -> Option<Leg> {
        self.lock().current.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TimelineState> {
        // Состояние меняется целиком под замком: чужая паника не оставляет его наполовину записанным.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> SceneName {
        SceneName(Arc::from("20261219T064114Z"))
    }

    #[test]
    fn intervals_survive_and_translation_is_reversible() {
        let leg = PlaybackTimeline::default().begin_leg(scene(), 1_000, 50_000);
        assert_eq!(leg.to_pc(1_000), 50_000);
        assert_eq!(leg.to_pc(1_033) - leg.to_pc(1_000), 33);
        assert_eq!(leg.to_scene(leg.to_pc(777)), 777);
    }

    #[test]
    fn next_lap_never_goes_back_in_time() {
        let timeline = PlaybackTimeline::default();
        let first = timeline.begin_leg(scene(), 1_000, 50_000);
        timeline.end_leg(first.id, 90_000);
        // Часы «отстали»: новый отрезок всё равно начинается позже конца прежнего.
        let second = timeline.begin_leg(scene(), 1_000, 80_000);
        assert!(second.id > first.id);
        assert_eq!(second.to_pc(1_000), 90_001);
    }

    #[test]
    fn late_end_of_an_old_leg_does_not_stop_the_new_one() {
        let timeline = PlaybackTimeline::default();
        let first = timeline.begin_leg(scene(), 0, 10);
        let second = timeline.begin_leg(scene(), 0, 20);
        timeline.end_leg(first.id, 30);
        assert_eq!(timeline.current(), Some(second));
    }
}
