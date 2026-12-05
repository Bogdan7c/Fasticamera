//! Диагностика шумодава живого видоискателя (сессия `09`).

use denoise_model::MemoryResetCause;

use crate::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use crate::thread::DurationSummary;

/// Снимок состояния, памяти GPU и счётчиков шумодава видоискателя.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewfinderDenoiseDiagnostics {
    /// Настройка режима пользователем.
    pub configured_mode: ViewfinderDenoiseMode,
    /// Фактический режим после учёта рисовальщика, пути мозаики и подавления `ViewfinderDenoise`.
    pub effective_mode: ViewfinderDenoiseMode,
    /// Настройка политики выравнивания пользователем.
    pub configured_alignment: ViewfinderDenoiseAlignment,
    /// Байт видеопамяти/буферов, удерживаемых `FusedDenoiser` (0 при `Off`).
    pub denoise_gpu_bytes: u64,
    /// Байт видеопамяти пирамид и буферов совмещения `LiveAlignmentSession` (0 при `Off` или `GyroOnly`).
    pub alignment_gpu_bytes: u64,
    /// Сложенных с памятью кадров.
    pub frames_folded: u64,
    /// Перезапусков временной памяти.
    pub frames_restarted: u64,
    /// Байпас-кадров (отсутствие модели шума).
    pub frames_bypassed_no_noise: u64,
    /// Кадров, где движение не сошлось или было недоступно.
    pub frames_motion_unavailable: u64,
    /// Переключений скользящего ключевого кадра для длинных панорам.
    pub keyframe_promotions: u64,
    /// Успешных 2-DOF фолбэков (`Translation`) на узкой/тёмной фактуре.
    pub translation_fallbacks: u64,
    /// Мягких перевязок `SoftRebase` без сброса памяти в ноль.
    pub soft_rebases: u64,
    /// Динамических сбросов памяти на GPU (`FallbackReset`).
    pub gpu_fallback_resets: u64,
    /// Последняя причина явного или вынужденного сброса памяти (`None` — только холодный старт).
    pub last_reset_cause: Option<MemoryResetCause>,
    /// Время GPU шумодава + AWB (окно замеров).
    pub gpu_time: Option<DurationSummary>,
    /// Время GPU/ожидания живого совмещения по картинке (окно замеров; `None` в `GyroOnly` / `Off`).
    pub alignment_time: Option<DurationSummary>,
}
