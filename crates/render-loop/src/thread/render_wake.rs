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
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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
    /// Какие события разбудили поток с прошлого `take_causes` (битовая маска `CAUSE_*`): по ней измеритель делит
    /// пробуждения на «пришёл кадр» и «GPU закончил».
    causes: AtomicU8,
}

/// Бит причины: пришёл кадр камеры.
const CAUSE_FRAME_ARRIVAL: u8 = 0b01;
/// Бит причины: GPU закончил работу, завершение которой ждёт видеопуть.
const CAUSE_GPU_DONE: u8 = 0b10;

/// Что разбудило поток с прошлого опроса (оба события могут совпасть: два пробуждения схлопнулись в одно).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeCauses {
    /// Пришёл кадр камеры (взведённый видеопуть).
    pub frame_arrival: bool,
    /// GPU закончил отслеживаемую работу (шаг видео, кадр экрана с отложенным показом).
    pub gpu_done: bool,
}

impl WakeCauses {
    /// Не было ни одного события пульта (разбудили часы или ящик иначе).
    pub fn is_empty(self) -> bool {
        !self.frame_arrival && !self.gpu_done
    }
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
                causes: AtomicU8::new(0),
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

    /// Будит поток безусловно, без пометки причины (команды, тесты).
    pub fn wake_now(&self) {
        for target in &self.shared.targets {
            target.wake();
        }
    }

    /// GPU закончил работу, завершение которой ждёт видеопуть (шаг, кадр экрана с отложенным показом): будит поток и
    /// помечает причину. Зовётся с потока-ожидателя (`GpuCompletionWatch`); не блокируется.
    pub fn gpu_completed(&self) {
        self.shared.causes.fetch_or(CAUSE_GPU_DONE, Ordering::AcqRel);
        self.wake_now();
    }

    /// Забирает и сбрасывает причины пробуждений, накопленные с прошлого вызова. Зовёт поток рендера после
    /// пробуждения `Woken`.
    pub fn take_causes(&self) -> WakeCauses {
        let bits = self.shared.causes.swap(0, Ordering::AcqRel);
        WakeCauses {
            frame_arrival: bits & CAUSE_FRAME_ARRIVAL != 0,
            gpu_done: bits & CAUSE_GPU_DONE != 0,
        }
    }
}

impl FrameArrivalListener for RenderWake {
    fn frame_arrived(&self) {
        if self.shared.video_armed.load(Ordering::Acquire) {
            self.shared.causes.fetch_or(CAUSE_FRAME_ARRIVAL, Ordering::AcqRel);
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

    #[test]
    fn causes_tell_a_frame_arrival_from_a_finished_gpu_and_reset_on_take() {
        let (target, wake) = counting();
        wake.note_video_workload(VideoWorkload::Armed);
        assert!(wake.take_causes().is_empty(), "до событий причин нет");
        wake.frame_arrived();
        assert_eq!(
            wake.take_causes(),
            WakeCauses {
                frame_arrival: true,
                gpu_done: false
            }
        );
        wake.gpu_completed();
        assert_eq!(
            wake.take_causes(),
            WakeCauses {
                frame_arrival: false,
                gpu_done: true
            }
        );
        // Оба события до одного опроса схлопываются в одно пробуждение, но обе причины видны.
        wake.frame_arrived();
        wake.gpu_completed();
        assert_eq!(
            wake.take_causes(),
            WakeCauses {
                frame_arrival: true,
                gpu_done: true
            }
        );
        assert!(wake.take_causes().is_empty(), "опрос сбрасывает причины");
        assert_eq!(target.0.load(Ordering::SeqCst), 4, "каждое событие будит цель");
    }
}
