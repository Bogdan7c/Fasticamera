//! Диагностика шумодава живого видоискателя (сессии `09`, `10c`).

use denoise_model::{MemoryResetCause, ViewfinderPolicyState};

use crate::config::{DenoiseStrength, ViewfinderDenoiseAlignment, ViewfinderDenoiseMode, ViewfinderDenoisePolicy};
use crate::thread::DurationSummary;

/// Снимок состояния, памяти GPU и счётчиков шумодава видоискателя.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewfinderDenoiseDiagnostics {
    /// Настройка режима пользователем.
    pub configured_mode: ViewfinderDenoiseMode,
    /// Фактический режим после учёта рисовальщика, пути мозаики, политики и подавления `ViewfinderDenoise`.
    pub effective_mode: ViewfinderDenoiseMode,
    /// Настройка политики выравнивания пользователем.
    pub configured_alignment: ViewfinderDenoiseAlignment,
    /// Политика шумодава (`Auto` + пресет или `Manual` + ручные слои).
    pub policy: ViewfinderDenoisePolicy,
    /// Выбранная сила базового шумодава (`Light / Standard / Strong`).
    pub strength: DenoiseStrength,
    /// Текущее состояние автомата политики (`Active / DaylightBypass / BurstBypass / ManualOff`).
    pub policy_state: ViewfinderPolicyState,
    /// Удерживается ли VRAM `FusedDenoiser` тёплой во время bypass (защита от фризов на границе).
    pub vram_retained_in_bypass: bool,
    /// Кадров видоискателя, пропущенных по дневной авто-политике (`dp_split`).
    pub frames_bypassed_auto_daylight: u64,
    /// Кадров видоискателя, пропущенных ради быстрой серии снимков (`StillBurst`).
    pub frames_bypassed_burst: u64,
    /// Последний `ISO`, по которому оценивалась политика.
    pub last_iso: Option<u32>,
    /// Последняя доля глубоких теней кадра из статистики AE (`0.0..1.0`).
    pub last_shadow_fraction: Option<f32>,
    /// Байт видеопамяти/буферов, удерживаемых `FusedDenoiser` (0 при `Off` и после простоя в bypass).
    pub denoise_gpu_bytes: u64,
    /// Байт видеопамяти пирамид и буферов совмещения `LiveAlignmentSession` (0 при `Off` или `GyroOnly`).
    pub alignment_gpu_bytes: u64,
    /// Сложенных с памятью кадров.
    pub frames_folded: u64,
    /// Перезапусков временной памяти.
    pub frames_restarted: u64,
    /// Кадров смены сетки превью (план зума), на которых память перенесена в новую сетку, а не сброшена; такой кадр
    /// считается и среди сложенных (`frames_folded`).
    pub frames_grid_carried: u64,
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
