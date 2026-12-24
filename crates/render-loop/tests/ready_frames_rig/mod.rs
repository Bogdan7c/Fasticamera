//! Стенд готовых кадров записи: приёмник с разными повадками, окно поверхности кодера, которое его называет, и сбор
//! картинок кодера, отданных вместе с суммами кадров.

#![allow(dead_code, reason = "общий модуль тестов: каждый тест берёт своё подмножество")]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use render_loop::vulkan_backend::{FrameSumSink, ReadyPicture, ScreenFrameSum, VideoFrameSum};
use shell_contract::ready_frame::{
    ReadyFrame, ReadyFrameMemory, ReadyFramePixels, ReadyFrameReceiver, ReadyFrameRequest,
};
use shell_contract::surface::{NativeSurface, PlatformWindow, PresentedFrame, SurfaceGeneration};

/// Что приёмник делает с буфером принятого кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keeping {
    /// Копирует байты и сразу возвращает буфер.
    Release,
    /// Держит, пока тест не отпустит.
    Hold,
    /// Возвращает с другого потока через указанное время (медленный приёмник).
    ReleaseAfter(Duration),
}

/// Принятый кадр: всё, что в нём было, и копия байтов на момент приёма.
#[derive(Debug, Clone)]
pub struct Taken {
    pub present_id: u32,
    pub pts_ns: i64,
    pub width: u32,
    pub height: u32,
    pub pixels: ReadyFramePixels,
    pub bytes: Vec<u8>,
}

#[derive(Default)]
struct ReceiverState {
    taken: Vec<Taken>,
    held: Vec<Box<dyn ReadyFrameMemory>>,
    /// Порядок вызовов: `accept N` и `presented N`.
    calls: Vec<String>,
}

pub struct Receiver {
    request: ReadyFrameRequest,
    keeping: Mutex<Keeping>,
    state: Mutex<ReceiverState>,
}

impl Receiver {
    pub fn new(request: ReadyFrameRequest, keeping: Keeping) -> Arc<Self> {
        Arc::new(Self {
            request,
            keeping: Mutex::new(keeping),
            state: Mutex::new(ReceiverState::default()),
        })
    }

    pub fn taken(&self) -> Vec<Taken> {
        self.state.lock().expect("приёмник").taken.clone()
    }

    pub fn calls(&self) -> Vec<String> {
        self.state.lock().expect("приёмник").calls.clone()
    }

    /// Отпускает всё удержанное и дальше не держит.
    pub fn release_all(&self) {
        *self.keeping.lock().expect("режим") = Keeping::Release;
        let held = std::mem::take(&mut self.state.lock().expect("приёмник").held);
        drop(held);
    }

    /// Байты удержанных кадров сейчас.
    pub fn held_bytes(&self) -> Vec<Vec<u8>> {
        let state = self.state.lock().expect("приёмник");
        state.held.iter().map(|memory| memory.bytes().to_vec()).collect()
    }
}

impl ReadyFrameReceiver for Receiver {
    fn request(&self) -> ReadyFrameRequest {
        self.request
    }

    fn accept(&self, frame: ReadyFrame) {
        let keeping = *self.keeping.lock().expect("режим");
        let mut state = self.state.lock().expect("приёмник");
        state.calls.push(format!("accept {}", frame.present_id));
        state.taken.push(Taken {
            present_id: frame.present_id,
            pts_ns: frame.pts_ns,
            width: frame.width,
            height: frame.height,
            pixels: frame.pixels,
            bytes: frame.memory.bytes().to_vec(),
        });
        match keeping {
            Keeping::Release => drop(frame.memory),
            Keeping::Hold => state.held.push(frame.memory),
            Keeping::ReleaseAfter(delay) => {
                let memory = frame.memory;
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    drop(memory);
                });
            }
        }
    }
}

/// Окно поверхности кодера: называет приёмник готовых кадров (если он есть) и записывает показы.
struct EncoderWindow {
    receiver: Option<Arc<Receiver>>,
    presented: Arc<Mutex<Vec<PresentedFrame>>>,
}

impl PlatformWindow for EncoderWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }

    fn frame_presented(&self, frame: PresentedFrame) {
        self.presented.lock().expect("показы").push(frame);
        if let Some(receiver) = &self.receiver {
            let mut state = receiver.state.lock().expect("приёмник");
            state.calls.push(format!("presented {}", frame.present_id));
        }
    }

    fn ready_frame_receiver(&self) -> Option<Arc<dyn ReadyFrameReceiver>> {
        self.receiver.clone().map(|receiver| receiver as _)
    }
}

pub fn encoder_surface(receiver: Option<&Arc<Receiver>>) -> (NativeSurface, Arc<Mutex<Vec<PresentedFrame>>>) {
    let presented = Arc::new(Mutex::new(Vec::new()));
    let window = EncoderWindow {
        receiver: receiver.map(Arc::clone),
        presented: Arc::clone(&presented),
    };
    (
        NativeSurface::new(SurfaceGeneration::new(77), Box::new(window)),
        presented,
    )
}

/// Картинки кодера, отданные наружу вместе с суммами.
#[derive(Debug, Default)]
pub struct Pictures(Mutex<Vec<(VideoFrameSum, Option<ReadyPicture>)>>);

impl Pictures {
    pub fn all(&self) -> Vec<(VideoFrameSum, ReadyPicture)> {
        self.0
            .lock()
            .expect("картинки")
            .iter()
            .map(|(sum, picture)| (*sum, picture.clone().expect("за суммой идёт картинка того же кадра")))
            .collect()
    }
}

impl FrameSumSink for Pictures {
    fn video(&self, frame: &VideoFrameSum) {
        self.0.lock().expect("картинки").push((*frame, None));
    }

    fn video_picture(&self, frame: &VideoFrameSum, picture: ReadyPicture) {
        let mut pictures = self.0.lock().expect("картинки");
        let (sum, slot) = pictures.last_mut().expect("картинка идёт после суммы");
        assert_eq!(sum, frame, "картинка того же кадра, что и сумма");
        assert!(slot.replace(picture).is_none());
    }

    fn screen(&self, _frame: &ScreenFrameSum) {}
}
