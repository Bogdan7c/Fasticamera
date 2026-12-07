//! Фильтр верхних частот от шума ветра (биквад Баттерворта 2-го порядка).

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use video_contract::WindFilterHpf;

/// Порог подавления денормальных значений в IIR-состоянии фильтра.
const DENORMAL_GUARD: f32 = 1.0e-20;

/// Коэффициенты биквад-фильтра в прямой транспонированной форме II.
#[derive(Debug, Clone, Copy)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    fn butterworth_highpass(sample_rate_hz: u32, cutoff_hz: u16) -> Option<Self> {
        let fs = f64::from(sample_rate_hz);
        let fc = f64::from(cutoff_hz);
        if fs <= 0.0 || fc <= 0.0 || fc >= 0.45 * fs {
            return None;
        }
        let w0 = 2.0 * PI * fc / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let b0 = ((1.0 + cos_w0) * 0.5) / a0;
        let b1 = -(1.0 + cos_w0) / a0;
        let b2 = b0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;
        Some(Self {
            b0: b0 as f32,
            b1: b1 as f32,
            b2: b2 as f32,
            a1: a1 as f32,
            a2: a2 as f32,
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ChannelState {
    z1: f32,
    z2: f32,
}

impl ChannelState {
    fn process_sample(&mut self, coeffs: &BiquadCoeffs, input: f32) -> f32 {
        let x = if input.is_finite() { input } else { 0.0 };
        let y = coeffs.b0 * x + self.z1;
        let next_z1 = coeffs.b1 * x - coeffs.a1 * y + self.z2;
        let next_z2 = coeffs.b2 * x - coeffs.a2 * y;
        self.z1 = flush_denormal(next_z1);
        self.z2 = flush_denormal(next_z2);
        if y.is_finite() { y } else { 0.0 }
    }
}

fn flush_denormal(value: f32) -> f32 {
    if !value.is_finite() || value.abs() < DENORMAL_GUARD {
        0.0
    } else {
        value
    }
}

/// Двухканальный ФВЧ фильтра ветра с переключением частоты среза на лету.
#[derive(Debug, Clone)]
pub struct WindHighPassFilter {
    sample_rate_hz: u32,
    mode: WindFilterHpf,
    coeffs: Option<BiquadCoeffs>,
    channels: [ChannelState; 2],
}

impl WindHighPassFilter {
    /// Создаёт фильтр ветра для заданной частоты дискретизации.
    pub fn new(sample_rate_hz: u32, mode: WindFilterHpf) -> Self {
        let coeffs = mode
            .cutoff_hz()
            .and_then(|fc| BiquadCoeffs::butterworth_highpass(sample_rate_hz, fc));
        Self {
            sample_rate_hz,
            mode,
            coeffs,
            channels: [ChannelState::default(); 2],
        }
    }

    /// Обновляет режим фильтра ветра; при смене частоты сбрасывает IIR-состояние во избежание всплеска.
    pub fn set_mode(&mut self, mode: WindFilterHpf) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.coeffs = mode
            .cutoff_hz()
            .and_then(|fc| BiquadCoeffs::butterworth_highpass(self.sample_rate_hz, fc));
        self.channels = [ChannelState::default(); 2];
    }

    /// Фильтрует чередующиеся кадры (`frames * channel_count`, до 2 каналов) на месте без аллокаций.
    pub fn process_in_place(&mut self, samples: &mut [f32], channel_count: usize) {
        let Some(coeffs) = self.coeffs else {
            return;
        };
        if channel_count == 1 {
            for sample in samples {
                *sample = self.channels[0].process_sample(&coeffs, *sample);
            }
        } else if channel_count >= 2 {
            for frame in samples.chunks_exact_mut(channel_count) {
                frame[0] = self.channels[0].process_sample(&coeffs, frame[0]);
                frame[1] = self.channels[1].process_sample(&coeffs, frame[1]);
            }
        }
    }
}
