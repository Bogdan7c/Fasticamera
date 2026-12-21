//! Журнал обращений сборки к частям платформы: в каком порядке и сколько раз она их звала.

use std::sync::{Arc, Mutex, PoisonError};

/// Общий журнал: каждая часть платформы записывает в него своё имя, когда сборка её вызывает.
#[derive(Clone, Default)]
pub struct CallLog {
    calls: Arc<Mutex<Vec<&'static str>>>,
}

impl CallLog {
    /// Записывает обращение к части платформы.
    pub fn note(&self, call: &'static str) {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push(call);
    }

    /// Все обращения по порядку.
    pub fn all(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Сколько раз звали часть `call`.
    pub fn count(&self, call: &str) -> usize {
        self.all().iter().filter(|noted| **noted == call).count()
    }
}

/// Имена обращений: по одному на каждую границу платформы, которую зовёт сборка.
pub mod names {
    pub const SHELL_INSTALL: &str = "shell.install";
    pub const DISPLAY_OPEN_CAMERA_PREVIEW: &str = "display.open_camera_preview";
    pub const DISPLAY_GPU_DIAGNOSTICS: &str = "display.gpu_diagnostics";
    pub const CAMERA_BACKEND_PARTS: &str = "camera.backend_parts";
}
