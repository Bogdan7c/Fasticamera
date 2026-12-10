//! Пробуждение потока рендера событиями, а не только тактом экрана.
//!
//! # Зачем
//! Поток рендера спит либо на часах кадров (тик экрана), либо на почтовом ящике (экрана нет). Раньше кадр камеры
//! ждал начала обработки до следующего такта (в среднем 8 мс): будил поток только экран. Теперь приход кадра камеры
//! будит поток сразу, где бы он ни спал.
//!
//! # Устройство
//! [`RenderWake`] — «пульт» пробуждения: владелец очереди кадров (`raw-frame-stream`) зовёт у него
//! `frame_arrived()` ([`FrameArrivalListener`]), не зная, кто и на чём спит. Пульт будит всех, кто зарегистрирован как
//! [`WakeTarget`]: часы кадров (их ожидание тика прерывается) и почтовый ящик (ожидание без показа прерывается).
//! Просьбы схлопываются на стороне цели: сто приходов до пробуждения — одно пробуждение.
//!
//! Пока видеопуть не взведён, приходы кадров поток не интересуют (видоискатель фото берёт кадр на тике): пульт
//! молчит ([`RenderWake::note_video_workload`]), чтобы фото-режим не просыпался на каждый кадр камеры зря.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use raw_frame_stream::FrameArrivalListener;

use crate::viewfinder::VideoWorkload;

/// Что можно разбудить: ожидание на часах кадров или на почтовом ящике.
pub trait WakeTarget: Send + Sync {
    /// Прервать ожидание цели, если она сейчас спит (или сделать так, чтобы следующее ожидание не заснуло).
    /// Вызывается из любых потоков (колбэк камеры); не блокируется.
    fn wake(&self);
}

struct RenderWakeShared {
    targets: Vec<Arc<dyn WakeTarget>>,
    /// Взведён ли видеопуть: только тогда приход кадра камеры будит поток.
    video_armed: AtomicBool,
}

/// Пульт пробуждения потока рендера. Дёшево клонируется.
#[derive(Clone)]
pub struct RenderWake {
    shared: Arc<RenderWakeShared>,
}

impl RenderWake {
    /// Пульт, будящий перечисленные цели.
    pub fn new(targets: Vec<Arc<dyn WakeTarget>>) -> Self {
        Self {
            shared: Arc::new(RenderWakeShared {
                targets,
                video_armed: AtomicBool::new(false),
            }),
        }
    }

    /// Пульт без целей: часы без поддержки пробуждения (тестовые), приходы кадров поток замечает на тиках.
    pub fn inert() -> Self {
        Self::new(Vec::new())
    }

    /// Поток сообщает, взведён ли видеопуть (читает на каждой итерации у бэкенда): пока `Idle`, приходы кадров молчат.
    pub fn note_video_workload(&self, workload: VideoWorkload) {
        self.shared
            .video_armed
            .store(workload == VideoWorkload::Armed, Ordering::Release);
    }

    /// Будит поток безусловно (например, закончилась работа GPU, которую ждёт отдача кодеру).
    pub fn wake_now(&self) {
        for target in &self.shared.targets {
            target.wake();
        }
    }
}

impl FrameArrivalListener for RenderWake {
    fn frame_arrived(&self) {
        if self.shared.video_armed.load(Ordering::Acquire) {
            self.wake_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    struct CountingTarget(AtomicUsize);

    impl WakeTarget for CountingTarget {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counting() -> (Arc<CountingTarget>, RenderWake) {
        let target = Arc::new(CountingTarget(AtomicUsize::new(0)));
        let wake = RenderWake::new(vec![target.clone() as Arc<dyn WakeTarget>]);
        (target, wake)
    }

    #[test]
    fn arrivals_wake_every_target_only_while_the_video_path_is_armed() {
        let (target, wake) = counting();
        wake.frame_arrived();
        assert_eq!(
            target.0.load(Ordering::SeqCst),
            0,
            "фото-режим: кадр камеры поток не будит"
        );
        wake.note_video_workload(VideoWorkload::Armed);
        wake.frame_arrived();
        wake.frame_arrived();
        assert_eq!(target.0.load(Ordering::SeqCst), 2, "взведён: каждый приход будит");
        wake.note_video_workload(VideoWorkload::Idle);
        wake.frame_arrived();
        assert_eq!(target.0.load(Ordering::SeqCst), 2, "снят взвод: снова молчит");
    }

    #[test]
    fn wake_now_ignores_the_armed_flag_and_an_inert_remote_does_nothing() {
        let (target, wake) = counting();
        wake.wake_now();
        assert_eq!(target.0.load(Ordering::SeqCst), 1);
        RenderWake::inert().wake_now();
    }
}
