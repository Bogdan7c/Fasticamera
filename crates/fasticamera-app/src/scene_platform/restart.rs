//! Порт «перезапусти поток камеры»: единственное, что управление потоком сцены берёт у движка камеры.
//!
//! Решение о чтении кадров процессором принимается при создании потока (E100), поэтому смена тумблера «RAW Scene»
//! требует пересборки идущей сессии. Движок камеры отвечает на команду только «поставлена в очередь»: настоящий
//! исход (в том числе отказ «идёт запись») приходит позже событием, а успех виден по новому потоку кадров. Поэтому
//! порт отдаёт лишь исход постановки, а сверку «собран как надо» делает [`SceneStreamControl`](super::SceneStreamControl)
//! по самому потоку.

use camera_core::{CameraHandle, CommandRejected};

/// Исход постановки команды перезапуска в очередь движка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartRequest {
    /// Команда принята очередью; перестройка идёт асинхронно.
    Queued,
    /// Очередь движка полна: повторить позже.
    QueueFull,
    /// Движок остановлен или камеры в сборке нет: перезапускать некому.
    EngineGone,
}

/// Кто умеет перезапускать поток камеры.
pub trait StreamRestarter: Send + Sync {
    /// Просит пересоздать сессию потока при неизменном желаемом.
    fn request_restart(&self) -> RestartRequest;
}

/// Перезапуск через ручку настоящего движка камеры.
pub struct HandleStreamRestarter {
    handle: CameraHandle,
}

impl HandleStreamRestarter {
    pub fn new(handle: CameraHandle) -> Self {
        Self { handle }
    }
}

impl StreamRestarter for HandleStreamRestarter {
    fn request_restart(&self) -> RestartRequest {
        match self.handle.restart_stream() {
            Ok(_) => RestartRequest::Queued,
            Err(CommandRejected::QueueFull) => RestartRequest::QueueFull,
            Err(CommandRejected::EngineStopped) => RestartRequest::EngineGone,
        }
    }
}
