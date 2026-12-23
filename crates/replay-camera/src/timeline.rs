//! Шкала воспроизведения: какой метке часов прогона отвечает метка сцены (E55).
//!
//! Часы прогона — это часы сцены ([`crate::scene_time`]): они начинаются перед первой меткой и первым кадром встают
//! ровно на неё, поэтому на первом витке метки идут как записаны, сдвиг равен нулю. Дальше отрезок ([`Leg`]) —
//! «вставка времени»: виток, пауза, простой приложения, другая сцена на второй камере добавляют к меткам постоянный
//! сдвиг. Интервалы внутри отрезка не меняются (по ним поток кадров узнаёт потерю камеры, а стабилизатор — момент
//! кадра), и время назад не идёт.
//!
//! Стоп-кадр — тоже отрезок ([`LegKind::Still`]): в нём время СЦЕНЫ стоит, а время прогона идёт. Службы датчиков и
//! звука по нему понимают, что телефон неподвижен.
//!
//! Шкала держит ещё и насосы датчиков ([`SensorPump`]): после прыжка часов подающий поток прокачивает их сам, чтобы
//! кадр не обогнал свой гироскоп.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::services::SensorPump;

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

/// Какой это отрезок.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegKind {
    /// Сцена идёт с новым отсчётом (старт, виток, перенастройка, смена камеры).
    Running,
    /// Сцена пошла дальше после стоп-кадра в том же потоке: вторая камера не переставляется.
    Resumed,
    /// Стоп-кадр: время сцены стоит на `scene_start_ns`.
    Still {
        /// Метка прогона кадра, на котором стоим (последний кадр, поданный впервые).
        frame_pc_ns: i64,
        /// До какой метки прогона датчики уже могут отдавать «неподвижные» отсчёты: окно последнего повтора.
        horizon_ns: i64,
    },
}

/// Отрезок воспроизведения с одним сдвигом времени.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    pub id: LegId,
    pub scene: SceneName,
    /// Метка сцены (нс, часы телефона), с которой начат отрезок; у стоп-кадра — метка стоящего кадра.
    pub scene_start_ns: i64,
    /// Тот же момент на часах прогона (`CLOCK_BOOTTIME`, нс); у стоп-кадра — когда он начался.
    pub pc_start_ns: i64,
    /// Где отрезок кончился на часах прогона; `None` — ещё идёт.
    pub pc_end_ns: Option<i64>,
    pub kind: LegKind,
}

impl Leg {
    /// Насколько метка прогона больше метки сцены.
    pub const fn shift_ns(&self) -> i64 {
        match self.kind {
            LegKind::Running | LegKind::Resumed => self.pc_start_ns - self.scene_start_ns,
            LegKind::Still { frame_pc_ns, .. } => frame_pc_ns - self.scene_start_ns,
        }
    }

    /// Метка сцены → часы прогона.
    pub const fn to_pc(&self, scene_ns: i64) -> i64 {
        scene_ns + self.shift_ns()
    }

    /// Часы прогона → метка сцены. На стоп-кадре время сцены стоит.
    pub const fn to_scene(&self, pc_ns: i64) -> i64 {
        match self.kind {
            LegKind::Running | LegKind::Resumed => pc_ns - self.shift_ns(),
            LegKind::Still { .. } => self.scene_start_ns,
        }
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
    /// Последний отрезок, в котором сцена ИГРАЛА: по нему кадр, ещё идущий по конвейеру, узнаёт своё время и после
    /// того, как начался стоп-кадр конца материала.
    last_played: Option<Leg>,
    /// Насосы живых подписок датчиков; умершие вычищаются при прокачке.
    pumps: Vec<Weak<SensorPump>>,
}

impl TimelineState {
    fn start(&mut self, scene: SceneName, scene_start_ns: i64, pc_start_ns: i64, kind: LegKind) -> Leg {
        self.legs_started += 1;
        let leg = Leg {
            id: LegId(self.legs_started),
            scene,
            scene_start_ns,
            pc_start_ns,
            pc_end_ns: None,
            kind,
        };
        if !matches!(leg.kind, LegKind::Still { .. }) {
            self.last_played = Some(leg.clone());
        }
        self.current = Some(leg.clone());
        leg
    }

    /// Самая ранняя метка прогона, с которой может начаться следующий отрезок.
    fn not_before(&self) -> i64 {
        self.current.as_ref().map_or(i64::MIN, |previous| {
            previous.pc_end_ns.unwrap_or(previous.pc_start_ns).saturating_add(1)
        })
    }
}

impl PlaybackTimeline {
    /// Начинает отрезок: метка сцены `scene_start_ns` приходится на момент прогона `now_pc_ns`.
    ///
    /// Момент, который не позже начала прежнего отрезка, сдвигается вперёд: метки на шкале не убывают никогда.
    pub fn begin_leg(&self, scene: SceneName, scene_start_ns: i64, now_pc_ns: i64) -> Leg {
        let mut state = self.lock();
        let pc_start_ns = now_pc_ns.max(state.not_before());
        state.start(scene, scene_start_ns, pc_start_ns, LegKind::Running)
    }

    /// Продолжение после стоп-кадра: метке стоящего кадра сцены `scene_start_ns` отвечает метка ПОСЛЕДНЕГО повтора.
    ///
    /// Ограничения «не раньше прежнего отрезка» здесь нет намеренно: стоп-кадр мог начаться позже своего последнего
    /// повтора (кадры отдаются с задержкой), а метки кадров всё равно растут — следующий кадр сцены позже этой.
    pub fn resume_leg(&self, scene: SceneName, scene_start_ns: i64, last_repeat_pc_ns: i64) -> Leg {
        self.lock()
            .start(scene, scene_start_ns, last_repeat_pc_ns, LegKind::Resumed)
    }

    /// Начинает стоп-кадр на метке сцены `scene_ns`: кадр с меткой прогона `frame_pc_ns` дальше повторяется.
    pub fn begin_still(&self, scene: SceneName, scene_ns: i64, now_pc_ns: i64, frame_pc_ns: i64) -> Leg {
        let mut state = self.lock();
        let pc_start_ns = now_pc_ns.max(state.not_before());
        let kind = LegKind::Still {
            frame_pc_ns,
            horizon_ns: frame_pc_ns,
        };
        state.start(scene, scene_ns, pc_start_ns, kind)
    }

    /// Очередной повтор отдаётся: неподвижные отсчёты датчиков нужны до `horizon_ns`. Горизонт только растёт.
    pub fn extend_still(&self, leg: LegId, until_ns: i64) {
        let mut state = self.lock();
        if let Some(current) = state.current.as_mut().filter(|current| current.id == leg)
            && let LegKind::Still { horizon_ns, .. } = &mut current.kind
        {
            *horizon_ns = until_ns.max(*horizon_ns);
        }
    }

    /// Кончает отрезок `leg` в момент `pc_ns`: приложение закрыло камеру или камера сломана. Чужой отрезок (уже начат
    /// следующий) не трогает.
    pub fn end_leg(&self, leg: LegId, pc_ns: i64) {
        let mut state = self.lock();
        if let Some(current) = state.current.as_mut().filter(|current| current.id == leg) {
            current.pc_end_ns = Some(pc_ns.max(current.pc_start_ns));
        }
    }

    /// Метка сцены кадра с меткой прогона `pc_ns` по последнему игравшему отрезку; `None` — сцена ещё не играла
    /// или кадр старше этого отрезка.
    pub fn played_scene_time(&self, pc_ns: i64) -> Option<i64> {
        let state = self.lock();
        let leg = state.last_played.as_ref()?;
        (pc_ns >= leg.pc_start_ns).then(|| leg.to_scene(pc_ns))
    }

    /// Последний отрезок, в том числе уже законченный; `None` — ничего ещё не играло.
    pub fn current(&self) -> Option<Leg> {
        self.lock().current.clone()
    }

    /// Подписывает насос датчика на прокачку.
    pub(crate) fn attach_pump(&self, pump: &Arc<SensorPump>) {
        self.lock().pumps.push(Arc::downgrade(pump));
    }

    /// Отдаёт все отсчёты датчиков, наступившие к этому моменту, не дожидаясь их потоков.
    pub(crate) fn pump_sensors(&self) {
        let pumps: Vec<Arc<SensorPump>> = {
            let mut state = self.lock();
            state.pumps.retain(|pump| pump.strong_count() > 0);
            state.pumps.iter().filter_map(Weak::upgrade).collect()
        };
        // Замок шкалы отпущен: насос сам читает шкалу.
        for pump in pumps {
            pump.run();
        }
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
    fn a_frame_still_in_the_pipeline_learns_its_scene_time_after_the_still_has_begun() {
        let timeline = PlaybackTimeline::default();
        assert_eq!(timeline.played_scene_time(10), None, "ничего ещё не играло");
        let preparation = timeline.begin_still(scene(), 1_000, 100, 100);
        assert_eq!(
            timeline.played_scene_time(preparation.pc_start_ns),
            None,
            "стоп-кадр не игра"
        );
        let running = timeline.begin_leg(scene(), 1_000, 50_000);
        assert_eq!(timeline.played_scene_time(running.to_pc(1_033)), Some(1_033));
        timeline.begin_still(scene(), 1_066, running.to_pc(1_100), running.to_pc(1_066));
        assert_eq!(timeline.played_scene_time(running.to_pc(1_033)), Some(1_033));
        assert_eq!(
            timeline.played_scene_time(running.pc_start_ns - 1),
            None,
            "кадр старше отрезка"
        );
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

    #[test]
    fn a_still_frame_stops_scene_time_and_resumes_from_the_last_repeat() {
        let timeline = PlaybackTimeline::default();
        let running = timeline.begin_leg(scene(), 1_000, 1_000);
        let still = timeline.begin_still(scene(), 1_100, 1_300, running.to_pc(1_100));
        assert_eq!(still.to_scene(9_999), 1_100, "время сцены стоит");
        assert_eq!(still.shift_ns(), 0);
        timeline.extend_still(still.id, 1_200);
        timeline.extend_still(still.id, 1_150);
        let held = timeline.current().expect("отрезок");
        assert_eq!(
            held.kind,
            LegKind::Still {
                frame_pc_ns: 1_100,
                horizon_ns: 1_200
            },
            "горизонт назад не ходит"
        );

        // Последний повтор ушёл с меткой 1_180, то есть раньше начала отрезка стоп-кадра (1_300).
        let resumed = timeline.resume_leg(scene(), 1_100, 1_180);
        assert_eq!(resumed.to_pc(1_116), 1_196, "записанный интервал после повтора");
        assert_eq!(resumed.kind, LegKind::Resumed);
    }
}
