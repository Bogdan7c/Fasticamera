//! Телеметрия уровней звука по каналам (`VA5`) в lock-free атомарном хранилище.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use video_contract::{AudioClipping, AudioLevelSnapshot, MIN_AUDIO_DBFS};

/// Конвертирует линейную амплитуду `[0.0 .. +inf)` в `dBFS` `[-144.0 .. 0.0]`.
pub fn linear_to_dbfs(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        return MIN_AUDIO_DBFS;
    }
    let db = 20.0 * linear.log10();
    if !db.is_finite() {
        MIN_AUDIO_DBFS
    } else {
        db.clamp(MIN_AUDIO_DBFS, 0.0)
    }
}

/// Накапливает статистику одного аудиочанка в `f32` и собирает валидный [`AudioLevelSnapshot`].
pub fn measure_chunk_levels(samples: &[f32], channel_count: usize, prior_clipped: bool) -> AudioLevelSnapshot {
    let channels = channel_count.max(1);
    let frames = samples.len() / channels;
    if frames == 0 {
        return AudioLevelSnapshot::SILENCE;
    }

    let mut peak = [0.0_f32; 2];
    let mut sum_sq = [0.0_f64; 2];
    let mut clipped = prior_clipped;

    if channels == 1 {
        for &raw in &samples[..frames] {
            let s = if raw.is_finite() { raw } else { 0.0 };
            let abs = s.abs();
            if abs > 1.0 {
                clipped = true;
            }
            if abs > peak[0] {
                peak[0] = abs;
            }
            sum_sq[0] += f64::from(s) * f64::from(s);
        }
        peak[1] = peak[0];
        sum_sq[1] = sum_sq[0];
    } else {
        for frame in samples.chunks_exact(channels) {
            for ch in 0..2 {
                let raw = frame[ch];
                let s = if raw.is_finite() { raw } else { 0.0 };
                let abs = s.abs();
                if abs > 1.0 {
                    clipped = true;
                }
                if abs > peak[ch] {
                    peak[ch] = abs;
                }
                sum_sq[ch] += f64::from(s) * f64::from(s);
            }
        }
    }

    let inv_frames = 1.0 / (frames as f64);
    let rms_lin = [
        (sum_sq[0] * inv_frames).sqrt() as f32,
        (sum_sq[1] * inv_frames).sqrt() as f32,
    ];

    let peak_db = [linear_to_dbfs(peak[0]), linear_to_dbfs(peak[1])];
    let rms_db = [
        linear_to_dbfs(rms_lin[0]).min(peak_db[0]),
        linear_to_dbfs(rms_lin[1]).min(peak_db[1]),
    ];
    let flag = if clipped {
        AudioClipping::Clipped
    } else {
        AudioClipping::Clean
    };
    AudioLevelSnapshot::try_new(peak_db, rms_db, flag).unwrap_or(AudioLevelSnapshot::SILENCE)
}

/// Lock-free (seqlock) слот для публикации [`AudioLevelSnapshot`] с потока звука в UI/телеметрию (`VA5`).
#[derive(Debug)]
pub struct AtomicAudioLevelMeter {
    /// Нечётное значение означает активную запись со стороны аудиопотока.
    seq: AtomicU64,
    peak_l_bits: AtomicU32,
    peak_r_bits: AtomicU32,
    rms_l_bits: AtomicU32,
    rms_r_bits: AtomicU32,
    clipped: AtomicBool,
}

impl AtomicAudioLevelMeter {
    /// Создаёт измеритель в состоянии тишины (`-144 dBFS`).
    pub fn new() -> Self {
        let s = AudioLevelSnapshot::SILENCE;
        let peaks = s.peak_dbfs();
        let rms = s.rms_dbfs();
        Self {
            seq: AtomicU64::new(0),
            peak_l_bits: AtomicU32::new(peaks[0].to_bits()),
            peak_r_bits: AtomicU32::new(peaks[1].to_bits()),
            rms_l_bits: AtomicU32::new(rms[0].to_bits()),
            rms_r_bits: AtomicU32::new(rms[1].to_bits()),
            clipped: AtomicBool::new(false),
        }
    }

    /// Публикует свежий снимок без блокировок и аллокаций (вызывает только аудиопоток-писатель).
    pub fn publish(&self, snapshot: AudioLevelSnapshot) {
        let prev = self.seq.load(Ordering::Relaxed);
        self.seq.store(prev.wrapping_add(1), Ordering::Release);
        let peaks = snapshot.peak_dbfs();
        let rms = snapshot.rms_dbfs();
        self.peak_l_bits.store(peaks[0].to_bits(), Ordering::Relaxed);
        self.peak_r_bits.store(peaks[1].to_bits(), Ordering::Relaxed);
        self.rms_l_bits.store(rms[0].to_bits(), Ordering::Relaxed);
        self.rms_r_bits.store(rms[1].to_bits(), Ordering::Relaxed);
        self.clipped.store(snapshot.is_clipped(), Ordering::Relaxed);
        self.seq.store(prev.wrapping_add(2), Ordering::Release);
    }

    /// Считывает согласованный снимок уровней без блокировок и аллокаций.
    pub fn snapshot(&self) -> AudioLevelSnapshot {
        for _ in 0..8 {
            let seq1 = self.seq.load(Ordering::Acquire);
            if seq1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let pl = f32::from_bits(self.peak_l_bits.load(Ordering::Relaxed));
            let pr = f32::from_bits(self.peak_r_bits.load(Ordering::Relaxed));
            let rl = f32::from_bits(self.rms_l_bits.load(Ordering::Relaxed));
            let rr = f32::from_bits(self.rms_r_bits.load(Ordering::Relaxed));
            let clipped = self.clipped.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let seq2 = self.seq.load(Ordering::Acquire);
            if seq1 == seq2 {
                let flag = if clipped {
                    AudioClipping::Clipped
                } else {
                    AudioClipping::Clean
                };
                return AudioLevelSnapshot::try_new([pl, pr], [rl, rr], flag).unwrap_or(AudioLevelSnapshot::SILENCE);
            }
        }
        AudioLevelSnapshot::SILENCE
    }
}

impl Default for AtomicAudioLevelMeter {
    fn default() -> Self {
        Self::new()
    }
}
