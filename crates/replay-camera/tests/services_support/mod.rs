//! Общее для тестов служб: синтетическая сцена на диске, открытые службы и ожидание по часам ПК.

#![allow(dead_code, reason = "каждый файл тестов берёт свою часть помощников")]
#![allow(
    clippy::expect_used,
    reason = "помощники тестов: отказ подготовки роняет тест с причиной"
)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use camera_source::{NoticeBoard, SourceEvent, SourceEventListener, SourceServices};
use raw_series::FrameIndex;
use raw_series::scene::SceneId;
use raw_series::scene::synthetic::{SyntheticScenePlan, SyntheticTruth, write_synthetic_scene};
use replay_camera::services::{ReplayServices, ServiceScene, ServicesConfig, boottime_now_ns};
use replay_camera::timeline::{PlaybackTimeline, SceneName};
use scene_inputs::{SceneInputs, SceneStream};

/// Каталог теста; убирается при сбросе.
pub struct TempScene(pub PathBuf);

impl Drop for TempScene {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Stand {
    pub scene: TempScene,
    pub truth: SyntheticTruth,
    pub name: SceneName,
    /// Метка первого кадра основной камеры.
    pub first_frame_ns: i64,
    pub timeline: PlaybackTimeline,
    pub notices: NoticeBoard,
    pub replay: ReplayServices,
}

impl Stand {
    pub fn services(&self) -> SourceServices {
        self.replay.services()
    }

    /// Начинает отрезок сцены с первого кадра «сейчас».
    pub fn begin_leg(&self) -> replay_camera::timeline::Leg {
        self.timeline
            .begin_leg(self.name.clone(), self.first_frame_ns, boottime_now_ns())
    }
}

/// Синтетическая сцена из `plan` и службы над ней.
pub fn stand(test: &str, adjust: impl FnOnce(&mut SyntheticScenePlan)) -> Stand {
    let directory = TempScene(std::env::temp_dir().join(format!("replay-services-{test}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&directory.0);
    let mut plan = SyntheticScenePlan::plain(SceneId::new(test.replace('_', "-")).expect("имя сцены"), 30);
    plan.content.extra_sensors = true;
    plan.with_audio = true;
    adjust(&mut plan);
    let truth = write_synthetic_scene(&directory.0, &plan).expect("сцена пишется");
    let first_frame_ns = first_frame_ns(&directory.0);
    let name = SceneName(Arc::from(test));
    let timeline = PlaybackTimeline::default();
    let notices = NoticeBoard::default();
    let replay = open(&name, &directory.0, &timeline, &notices);
    Stand {
        scene: directory,
        truth,
        name,
        first_frame_ns,
        timeline,
        notices,
        replay,
    }
}

pub fn open(name: &SceneName, directory: &Path, timeline: &PlaybackTimeline, notices: &NoticeBoard) -> ReplayServices {
    ReplayServices::open(
        &[ServiceScene {
            name: name.clone(),
            directory: directory.to_owned(),
        }],
        timeline.clone(),
        notices.clone(),
        ServicesConfig::default(),
    )
    .expect("службы открываются")
}

pub fn first_frame_ns(directory: &Path) -> i64 {
    let mut inputs = SceneInputs::open(directory).expect("сцена читается");
    inputs
        .frame(SceneStream::Main, FrameIndex(0))
        .expect("первый кадр")
        .passport
        .sensor_timestamp
        .as_nanos()
}

pub fn sleep_until(pc_ns: i64) {
    let wait = pc_ns - boottime_now_ns();
    if wait > 0 {
        thread::sleep(Duration::from_nanos(wait.unsigned_abs()));
    }
}

/// Слушатель, который складывает события.
#[derive(Default)]
pub struct Events(pub Mutex<Vec<SourceEvent>>);

impl SourceEventListener for Events {
    fn deliver(&self, event: SourceEvent) {
        self.0.lock().expect("события").push(event);
    }
}
