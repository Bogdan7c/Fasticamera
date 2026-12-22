//! Общее для тестов часов сцены: стенд, узнавание кадров сцены и проверки непрерывности потока.

// Каждый файл тестов берёт свою часть помощников.
#![allow(dead_code)]

use crate::playback_support::*;
use camera_contract::control::CaptureIntent;
use camera_core::backend::DeviceGeneration;
use camera_core::backend_secondary::SecondarySupport;
use camera_source::{NoticeKind, PlaybackPace, PlaybackTransport, SpeedFactor};
use raw_frame_stream::{CameraLossBeforeFrame, ViewfinderFrames};
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticFrame, SyntheticFrameLayout};
use replay_camera::ReplayConfig;
use replay_camera::device::VirtualDevicePlan;
use shell_contract::motion::{GyroRequest, GyroSubscription, SensorRate};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const LAYOUT: SyntheticFrameLayout = SyntheticFrameLayout::SMALL;

/// Период кадра синтетической сцены, нс.
pub const PERIOD_NS: i64 = 16_666_667;

/// Период синтетического гироскопа (400 Гц), нс.
pub const GYRO_PERIOD_NS: i64 = 2_500_000;

pub const DELIVERY_DELAY: Duration = Duration::from_millis(1);

pub fn rig(scene: &Scene, adjust: impl FnOnce(&mut ReplayConfig)) -> Rig {
    let mut settings = config(&scene.root.0.join("replay.jsonl"));
    adjust(&mut settings);
    Rig::with(&VirtualDevicePlan::single(scene.directory()), settings)
}

pub fn transport(rig: &Rig) -> Arc<dyn PlaybackTransport> {
    rig.source.transport().expect("у сцены есть управление")
}

pub fn speed(factor: f64) -> PlaybackPace {
    PlaybackPace::Speed(SpeedFactor::new(factor).expect("скорость"))
}

/// Пиксели кадров записанной сцены, построенные один раз: по ним узнаётся, какой кадр сцены подан.
///
/// Картинка синтетической сцены повторяется каждые 16 кадров, поэтому кадр ищется ОТ прошлого вперёд: поданное
/// читается по порядку, а пропуски и лишние кадры тесты ловят ещё и по интервалам меток.
pub struct Pictures(Vec<Vec<u8>>);

impl Pictures {
    pub fn of(written: &[SyntheticFrame]) -> Self {
        Self(
            written
                .iter()
                .map(|frame| LAYOUT.frame_bytes(SceneStream::Main, frame.header.frame.sequence))
                .collect(),
        )
    }

    /// Первый кадр сцены не раньше `from`, чьи пиксели несёт поданный кадр.
    pub fn index_from(&self, from: usize, seen: &Seen) -> usize {
        (from..self.0.len())
            .find(|&index| self.0[index] == seen.bytes)
            .expect("пиксели — кадра сцены не раньше прошлого")
    }

    /// Номера кадров сцены у всех поданных по порядку, начиная с начала сцены.
    pub fn indices(&self, seen: &[Seen]) -> Vec<usize> {
        let mut current = 0;
        seen.iter()
            .map(|frame| {
                current = self.index_from(current, frame);
                current
            })
            .collect()
    }

    /// Кадр сцены, поданный последним.
    pub fn last(&self, seen: &[Seen]) -> usize {
        *self.indices(seen).last().expect("кадры есть")
    }

    /// Кадры сцены по порядку без повторов.
    pub fn distinct(&self, seen: &[Seen]) -> Vec<usize> {
        let mut indices = self.indices(seen);
        indices.dedup();
        indices
    }

    /// Берёт кадры, пока сцена не дойдёт до кадра `index`.
    pub fn take_until(&self, viewfinder: &ViewfinderFrames, seen: &mut Vec<Seen>, index: usize) {
        let mut current = self.last(seen);
        wait_for(&format!("кадр сцены {index}"), || {
            let frame = take(viewfinder)?;
            current = self.index_from(current, &frame);
            seen.push(frame);
            (current >= index).then_some(())
        });
    }
}

/// Забирает всё, что приходит за `duration`.
pub fn collect_for(viewfinder: &ViewfinderFrames, duration: Duration) -> Vec<Seen> {
    let until = Instant::now() + duration;
    let mut seen = Vec::new();
    while Instant::now() < until {
        seen.extend(take(viewfinder));
        std::thread::sleep(Duration::from_micros(500));
    }
    seen
}

/// Метки и номера растут, поток один, камера кадров «не теряла».
pub fn assert_one_unbroken_stream(seen: &[Seen]) {
    for pair in seen.windows(2) {
        assert_eq!(pair[1].stream, pair[0].stream, "поток тот же");
        assert!(pair[1].timestamp_ns > pair[0].timestamp_ns, "метки растут");
        let number = |frame: &Seen| frame.details.expect("ответ").result.frame_number.0;
        assert_eq!(number(&pair[1]), number(&pair[0]) + 1, "номера идут подряд");
    }
    assert!(
        seen.iter()
            .all(|frame| !matches!(frame.loss, CameraLossBeforeFrame::Lost { .. })),
        "потеря камеры не названа"
    );
}

pub fn still_notice(rig: &Rig) -> Option<NoticeKind> {
    rig.source
        .notices()
        .snapshot()
        .into_iter()
        .find(|notice| notice.key.as_str() == "playback.still")
        .map(|notice| notice.kind)
}

pub fn gyro(rig: &Rig) -> GyroSubscription {
    rig.source
        .services()
        .motion
        .expect("движение")
        .start_gyro(GyroRequest {
            rate: SensorRate::new(NonZeroU32::new(400).unwrap()),
            retained: Duration::from_secs(30),
        })
        .expect("гироскоп")
}

/// Открывает вторую камеру сцены рядом с уже играющей основной.
pub fn open_second_camera(rig: &mut Rig) {
    let generation = rig.next_generation();
    let ticket = rig.next_ticket();
    let SecondarySupport::Available(secondary) = rig.backend.secondary() else {
        panic!("вторая камера поддерживается")
    };
    secondary
        .open_secondary_device(&camera("1"), DeviceGeneration(2))
        .expect("вторая открылась");
    secondary
        .configure_secondary_session(&stream("1", 60), generation)
        .expect("вторая настроена");
    secondary
        .set_secondary_repeating_request(CaptureIntent::Preview, &auto_controls(), ticket)
        .expect("запрос");
}
