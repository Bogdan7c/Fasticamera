//! Интеграционные проверки DSP-тракта `audio-engine` (лимитер, ФВЧ ветра, VA5, каналы, формат).

use std::f64::consts::PI;

use audio_engine::{
    AtomicAudioLevelMeter, AudioClockPolicy, AudioDspConfig, AudioDspProcessor, LIMITER_CEILING_LINEAR,
    PcmSampleFormat, linear_to_dbfs,
};
use video_contract::{
    AudioChannelLayout, AudioDspSettings, AudioGainDb, AudioLimiterToggle, AudioPipelineMode, WindFilterHpf,
};

fn sine_i16_stereo(sample_rate_hz: u32, freq_hz: f64, amplitude: f64, frames: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames * 4);
    for idx in 0..frames {
        let phase = 2.0 * PI * freq_hz * (idx as f64) / f64::from(sample_rate_hz);
        let value = (amplitude * phase.sin() * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
        let bytes = value.to_le_bytes();
        out.extend_from_slice(&bytes);
        out.extend_from_slice(&bytes);
    }
    out
}

fn sine_f32_stereo(sample_rate_hz: u32, freq_hz: f64, amplitude: f64, frames: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames * 8);
    for idx in 0..frames {
        let phase = 2.0 * PI * freq_hz * (idx as f64) / f64::from(sample_rate_hz);
        let value = (amplitude * phase.sin()) as f32;
        let bytes = value.to_le_bytes();
        out.extend_from_slice(&bytes);
        out.extend_from_slice(&bytes);
    }
    out
}

fn decode_i16_peak_and_rms(bytes: &[u8]) -> (f64, f64) {
    let mut peak = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for chunk in bytes.chunks_exact(2) {
        let s = f64::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32_768.0;
        peak = peak.max(s.abs());
        sum_sq += s * s;
        count += 1;
    }
    let rms = if count > 0 {
        (sum_sq / (count as f64)).sqrt()
    } else {
        0.0
    };
    (peak, rms)
}

#[test]
fn soft_limiter_keeps_gain_boost_and_plus_6dbfs_peaks_below_minus_1dbfs_without_nans() {
    let sample_rate = 48_000;
    let mut processor = AudioDspProcessor::new(AudioDspConfig {
        sample_rate_hz: sample_rate,
        input_channels: 2,
        pipeline: AudioPipelineMode::OwnDsp,
        dsp: AudioDspSettings {
            gain_db: AudioGainDb::try_from(12).expect("+12 dB"),
            limiter: AudioLimiterToggle::On,
            wind_hpf: WindFilterHpf::Off,
            channels: AudioChannelLayout::Stereo,
        },
        input_format: PcmSampleFormat::F32Le,
        output_format: PcmSampleFormat::I16Le,
        clock_policy: AudioClockPolicy::new(0),
        initial_mute_ms: 0,
        max_frames_per_chunk: 4096,
    })
    .expect("processor");

    // -12 dBFS синус (amp ~ 0.2512) + отдельные пики до +6 dBFS (amp ~ 0.501 до усиления +12 dB -> ~2.0 после +12 dB).
    let frames = 2048;
    let mut input = sine_f32_stereo(sample_rate, 1000.0, 0.251_188_6, frames);
    // Вставляем серию перегруженных пиков +6 dBFS (2.0 после +12 dB = 0.501187 * 3.981) в середину кадра.
    for frame_idx in (512..540).step_by(2) {
        let peak_f32 = 0.501_187_2_f32;
        let offset = frame_idx * 8;
        input[offset..offset + 4].copy_from_slice(&peak_f32.to_le_bytes());
        input[offset + 4..offset + 8].copy_from_slice(&(-peak_f32).to_le_bytes());
    }

    let meter = AtomicAudioLevelMeter::new();
    let mut out = vec![0_u8; frames * 4];
    let info = processor.process_chunk(&input, 50_000_000, 0, &mut out, Some(&meter));
    assert_eq!(info.frames, frames);

    let (peak, _) = decode_i16_peak_and_rms(&out[..info.bytes_written]);
    let ceiling_dbfs = 20.0 * f64::from(LIMITER_CEILING_LINEAR).log10();
    let peak_dbfs = 20.0 * peak.log10();
    assert!(
        peak_dbfs <= -0.99,
        "пик {peak_dbfs:.3} дБFS не должен превышать порог -1 dBFS ({ceiling_dbfs:.3})"
    );
    // Убеждаемся, что верхушка волны не превратилась в «полку» жёсткого цифрового клиппинга +-32767.
    let max_i16 = out[..info.bytes_written]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]).abs())
        .max()
        .unwrap_or(0);
    assert!(
        max_i16 < 29_500,
        "ожидался мягкий потолок <= ~29204, получено {max_i16}"
    );
    let snap = meter.snapshot();
    assert!(!snap.is_clipped(), "при активном лимитере клиппинга быть не должно");
}

#[test]
fn wind_hpf_attenuates_40hz_and_preserves_1khz_voice() {
    let sample_rate = 48_000;
    let measure_gain_db = |hpf: WindFilterHpf, freq_hz: f64| -> f64 {
        let mut proc_inst = AudioDspProcessor::new(AudioDspConfig {
            sample_rate_hz: sample_rate,
            input_channels: 2,
            pipeline: AudioPipelineMode::OwnDsp,
            dsp: AudioDspSettings {
                gain_db: AudioGainDb::default(),
                limiter: AudioLimiterToggle::Off,
                wind_hpf: hpf,
                channels: AudioChannelLayout::Stereo,
            },
            input_format: PcmSampleFormat::I16Le,
            output_format: PcmSampleFormat::I16Le,
            clock_policy: AudioClockPolicy::new(0),
            initial_mute_ms: 0,
            max_frames_per_chunk: 4096,
        })
        .expect("processor");

        // 3600 кадров при 48 кГц = ровно 3 периода 40 Гц и 75 периодов 1 кГц (непрерывная фаза между чанками).
        let frames = 3600;
        let input = sine_i16_stereo(sample_rate, freq_hz, 0.5, frames);
        let (_, in_rms) = decode_i16_peak_and_rms(&input);
        let mut out = vec![0_u8; frames * 4];
        // Два чанка на разогрев IIR-состояния, третий — точный установившийся отклик.
        let _ = proc_inst.process_chunk(&input, 0, 0, &mut out, None);
        let _ = proc_inst.process_chunk(&input, 75_000_000, 0, &mut out, None);
        let info = proc_inst.process_chunk(&input, 150_000_000, 0, &mut out, None);
        let (_, out_rms) = decode_i16_peak_and_rms(&out[..info.bytes_written]);
        20.0 * (out_rms / in_rms).log10()
    };

    let wind_off = measure_gain_db(WindFilterHpf::Off, 40.0);
    let wind_80 = measure_gain_db(WindFilterHpf::Hz80, 40.0);
    let wind_120 = measure_gain_db(WindFilterHpf::Hz120, 40.0);
    let voice_80 = measure_gain_db(WindFilterHpf::Hz80, 1000.0);
    let voice_120 = measure_gain_db(WindFilterHpf::Hz120, 1000.0);

    assert!(
        wind_off.abs() < 0.05,
        "без ФВЧ 40 Гц должен проходить: {wind_off:.3} дБ"
    );
    assert!(
        wind_80 <= -12.0,
        "ФВЧ 80 Гц должен гасить 40 Гц >= 12 дБ: {wind_80:.2} дБ"
    );
    assert!(
        wind_120 <= -18.0,
        "ФВЧ 120 Гц должен гасить 40 Гц сильнее: {wind_120:.2} дБ"
    );
    assert!(
        voice_80.abs() < 0.5,
        "голос 1 кГц с 80 Гц ФВЧ потерялся: {voice_80:.3} дБ"
    );
    assert!(
        voice_120.abs() < 0.5,
        "голос 1 кГц с 120 Гц ФВЧ потерялся: {voice_120:.3} дБ"
    );
}

#[test]
fn va5_level_meter_matches_theoretical_peak_and_rms_within_0_1_db() {
    let sample_rate = 48_000;
    let meter = AtomicAudioLevelMeter::new();
    let mut processor = AudioDspProcessor::new(AudioDspConfig {
        sample_rate_hz: sample_rate,
        input_channels: 2,
        pipeline: AudioPipelineMode::OwnDsp,
        dsp: AudioDspSettings {
            gain_db: AudioGainDb::default(),
            limiter: AudioLimiterToggle::Off,
            wind_hpf: WindFilterHpf::Off,
            channels: AudioChannelLayout::Stereo,
        },
        input_format: PcmSampleFormat::I16Le,
        output_format: PcmSampleFormat::I16Le,
        clock_policy: AudioClockPolicy::new(0),
        initial_mute_ms: 0,
        max_frames_per_chunk: 4096,
    })
    .expect("processor");

    // 48000 / 1000 * 48 = целое число периодов за 2304 кадра (1 кГц).
    let frames = 2304;
    let amp = 0.5_f64;
    let input = sine_i16_stereo(sample_rate, 1000.0, amp, frames);
    let mut out = vec![0_u8; frames * 4];
    let _ = processor.process_chunk(&input, 0, 0, &mut out, Some(&meter));

    let snap = meter.snapshot();
    let expected_peak_db = linear_to_dbfs(amp as f32);
    let expected_rms_db = linear_to_dbfs((amp / std::f64::consts::SQRT_2) as f32);
    assert!(
        (snap.peak_dbfs()[0] - expected_peak_db).abs() < 0.1,
        "peak {} vs {expected_peak_db}",
        snap.peak_dbfs()[0]
    );
    assert!(
        (snap.rms_dbfs()[0] - expected_rms_db).abs() < 0.1,
        "rms {} vs {expected_rms_db}",
        snap.rms_dbfs()[0]
    );
    assert!(!snap.is_clipped());
}

#[test]
fn supports_24bit_packed_mono_routing_vendor_bypass_mute_and_clock_offset() {
    let sample_rate = 48_000;
    let frames = 960; // ровно 20 мс
    let mut proc_24 = AudioDspProcessor::new(AudioDspConfig {
        sample_rate_hz: sample_rate,
        input_channels: 2,
        pipeline: AudioPipelineMode::OwnDsp,
        dsp: AudioDspSettings {
            gain_db: AudioGainDb::default(),
            limiter: AudioLimiterToggle::Off,
            wind_hpf: WindFilterHpf::Off,
            channels: AudioChannelLayout::Mono,
        },
        input_format: PcmSampleFormat::I16Le,
        output_format: PcmSampleFormat::I24PackedLe,
        clock_policy: AudioClockPolicy::new(-5_000_000), // -5 мс сдвиг
        initial_mute_ms: 20,
        max_frames_per_chunk: 2048,
    })
    .expect("proc_24");

    let input = sine_i16_stereo(sample_rate, 1000.0, 0.5, frames);
    let mut out = vec![0_u8; frames * 3];

    // Первый чанк (20 мс) глушится стартовой защитой от звука старта.
    let first = proc_24.process_chunk(&input, 100_000_000, 10_000_000, &mut out, None);
    assert!(first.muted_by_startup_guard);
    assert_eq!(first.bytes_written, frames * 3);
    assert_eq!(first.pts_us, 85_000); // (100ms - 5ms - 10ms) = 85ms
    assert!(out[..first.bytes_written].iter().all(|&b| b == 0));

    // Второй чанк содержит реальный 24-бит моно сигнал (проверяем точность 0.5 шкалы = 4194304).
    let second = proc_24.process_chunk(&input, 120_000_000, 10_000_000, &mut out, None);
    assert!(!second.muted_by_startup_guard);
    let max_24 = out[..second.bytes_written]
        .chunks_exact(3)
        .map(|c| (((i32::from(c[2]) << 24) | (i32::from(c[1]) << 16) | (i32::from(c[0]) << 8)) >> 8).abs())
        .max()
        .unwrap_or(0);
    assert!((max_24 - 4_194_304).abs() <= 256, "24-bit max={max_24}");

    // В режиме Vendor настройки Gain +24 dB и HPF игнорируются, чтобы не портить звук Qualcomm.
    let mut vendor = AudioDspProcessor::new(AudioDspConfig {
        sample_rate_hz: sample_rate,
        input_channels: 2,
        pipeline: AudioPipelineMode::Vendor,
        dsp: AudioDspSettings {
            gain_db: AudioGainDb::try_from(24).expect("+24"),
            limiter: AudioLimiterToggle::On,
            wind_hpf: WindFilterHpf::Hz120,
            channels: AudioChannelLayout::Stereo,
        },
        input_format: PcmSampleFormat::I16Le,
        output_format: PcmSampleFormat::I16Le,
        clock_policy: AudioClockPolicy::new(0),
        initial_mute_ms: 0,
        max_frames_per_chunk: 2048,
    })
    .expect("vendor");
    let mut vendor_out = vec![0_u8; frames * 4];
    let v_info = vendor.process_chunk(&input, 0, 0, &mut vendor_out, None);
    assert_eq!(&vendor_out[..v_info.bytes_written], &input[..v_info.bytes_written]);
}
