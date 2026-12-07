//! Плавное ручное усиление и мягкий защитный лимитер (`-1 dBFS`) без «дыхания» фона.

use video_contract::{AudioGainDb, AudioLimiterToggle};

/// Порог срабатывания мягкого колена (`-4.0 dBFS` ≈ `10^(-4/20)`).
const KNEE_START_LINEAR: f32 = 0.630_957_3;
/// Жёстко не преступаемый мягкий потолок (`-1.0 dBFS` ≈ `10^(-1/20)`).
pub const LIMITER_CEILING_LINEAR: f32 = 0.891_250_9;
/// Начало области гладкого $C^1$ насыщения `tanh` перед потолком (`0.80 * LIMITER_CEILING_LINEAR`).
const SOFT_SAT_THRESHOLD: f32 = 0.713_000_7;
/// Допустимый запас над порогом насыщения до потолка (`LIMITER_CEILING_LINEAR - SOFT_SAT_THRESHOLD`).
const SOFT_SAT_SPAN: f32 = LIMITER_CEILING_LINEAR - SOFT_SAT_THRESHOLD;
/// Порог подавления денормальных значений в огибающей.
const DENORMAL_GUARD: f32 = 1.0e-20;

/// Преобразует усиление в дБ в линейный множитель.
pub fn gain_db_to_linear(gain: AudioGainDb) -> f32 {
    10.0_f32.powf(f32::from(gain.value()) / 20.0)
}

/// Плавный регулятор усиления: перестраивается за ~10 мс без щелчков на стыках.
#[derive(Debug, Clone)]
pub struct SmoothGain {
    current: f32,
    target: f32,
    coeff: f32,
}

impl SmoothGain {
    /// Создаёт регулятор усиления для заданной частоты дискретизации.
    pub fn new(sample_rate_hz: u32, initial_gain: AudioGainDb) -> Self {
        let initial = gain_db_to_linear(initial_gain);
        let sr = (sample_rate_hz.max(1)) as f32;
        let coeff = 1.0 - (-1.0 / (0.010 * sr)).exp();
        Self {
            current: initial,
            target: initial,
            coeff: coeff.clamp(0.0001, 1.0),
        }
    }

    /// Задаёт новое целевое усиление для плавного перехода на лету.
    pub fn set_gain(&mut self, gain: AudioGainDb) {
        self.target = gain_db_to_linear(gain);
    }

    /// Применяет сглаженное усиление на месте к буферу `[frames * channels]`.
    pub fn process_in_place(&mut self, samples: &mut [f32], channel_count: usize) {
        if (self.current - self.target).abs() < 1.0e-6 {
            self.current = self.target;
            if (self.current - 1.0).abs() < 1.0e-6 {
                return;
            }
            for sample in samples.iter_mut() {
                let s = if sample.is_finite() { *sample } else { 0.0 };
                *sample = s * self.current;
            }
            return;
        }
        let channels = channel_count.max(1);
        for frame in samples.chunks_exact_mut(channels) {
            self.current += (self.target - self.current) * self.coeff;
            for sample in frame.iter_mut() {
                let s = if sample.is_finite() { *sample } else { 0.0 };
                *sample = s * self.current;
            }
        }
    }
}

/// Мягкий лимитер перегрузки (`soft-knee` с быстрой огибающей и гладким потолком `-1 dBFS`).
#[derive(Debug, Clone)]
pub struct SoftLimiter {
    enabled: bool,
    envelope: f32,
    attack_coeff: f32,
    release_coeff: f32,
}

impl SoftLimiter {
    /// Создаёт мягкий лимитер для заданной частоты дискретизации.
    pub fn new(sample_rate_hz: u32, mode: AudioLimiterToggle) -> Self {
        let sr = (sample_rate_hz.max(1)) as f32;
        let attack_coeff = 1.0 - (-1.0 / (0.0005 * sr)).exp();
        let release_coeff = 1.0 - (-1.0 / (0.060 * sr)).exp();
        Self {
            enabled: mode.is_enabled(),
            envelope: 0.0,
            attack_coeff: attack_coeff.clamp(0.01, 1.0),
            release_coeff: release_coeff.clamp(0.0001, 1.0),
        }
    }

    /// Включает или отключает лимитер.
    pub fn set_enabled(&mut self, mode: AudioLimiterToggle) {
        self.enabled = mode.is_enabled();
        if !self.enabled {
            self.envelope = 0.0;
        }
    }

    /// Ограничивает пики в буфере `[frames * channels]` на месте; сигналы ниже `-4 dBFS` не искажаются.
    pub fn process_in_place(&mut self, samples: &mut [f32], channel_count: usize) {
        if !self.enabled {
            return;
        }
        let channels = channel_count.max(1);
        for frame in samples.chunks_exact_mut(channels) {
            let mut peak = 0.0_f32;
            for sample in frame.iter() {
                let s = if sample.is_finite() { sample.abs() } else { 0.0 };
                if s > peak {
                    peak = s;
                }
            }
            let coeff = if peak > self.envelope {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.envelope += (peak - self.envelope) * coeff;
            if self.envelope < DENORMAL_GUARD || !self.envelope.is_finite() {
                self.envelope = 0.0;
            }

            let gain = if self.envelope > KNEE_START_LINEAR {
                // Плавное сжатие огибающей к потолку `-1 dBFS` без резкого излома.
                let over = self.envelope - KNEE_START_LINEAR;
                let max_over = LIMITER_CEILING_LINEAR - KNEE_START_LINEAR;
                let compressed = KNEE_START_LINEAR + max_over * (over / max_over).tanh();
                (compressed / self.envelope).min(1.0)
            } else {
                1.0
            };

            for sample in frame.iter_mut() {
                let s = if sample.is_finite() { *sample * gain } else { 0.0 };
                *sample = soft_ceiling_saturate(s);
            }
        }
    }
}

/// Гладкий $C^1$-ограничитель на `SOFT_SAT_THRESHOLD..LIMITER_CEILING_LINEAR`: гарантирует,
/// что даже мгновенный скачок до `+6 dBFS` не выйдет за `-1 dBFS` и не даст жёстких ступенек.
fn soft_ceiling_saturate(sample: f32) -> f32 {
    let abs = sample.abs();
    if abs <= SOFT_SAT_THRESHOLD {
        return sample;
    }
    let excess = (abs - SOFT_SAT_THRESHOLD) / SOFT_SAT_SPAN;
    let shaped = SOFT_SAT_THRESHOLD + SOFT_SAT_SPAN * excess.tanh();
    sample.signum() * shaped.min(LIMITER_CEILING_LINEAR)
}
