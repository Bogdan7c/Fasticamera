//! Нативный зонд AAudio для проверки входного аудиопотока (`UNPROCESSED` vs `CAMCORDER`,
//! `PCM_I16` / `PCM_I24_PACKED` / `PCM_FLOAT`, `AAudioStream_getTimestamp(CLOCK_BOOTTIME)`).
//!
//! Чистая часть (параметры, статистика пиков/RMS, оценка якоря `CLOCK_BOOTTIME`)
//! собирается и тестируется на хосте без Android.

use serde::Serialize;

pub const AAUDIO_DIRECTION_INPUT: i32 = 1;

pub const AAUDIO_FORMAT_PCM_I16: i32 = 1;
pub const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
pub const AAUDIO_FORMAT_PCM_I24_PACKED: i32 = 3;
pub const AAUDIO_FORMAT_PCM_I32: i32 = 4;

pub const AAUDIO_SHARING_MODE_EXCLUSIVE: i32 = 0;
pub const AAUDIO_SHARING_MODE_SHARED: i32 = 1;

pub const AAUDIO_PERFORMANCE_MODE_NONE: i32 = 10;
pub const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;

pub const AAUDIO_INPUT_PRESET_GENERIC: i32 = 1;
pub const AAUDIO_INPUT_PRESET_CAMCORDER: i32 = 5;
pub const AAUDIO_INPUT_PRESET_VOICE_RECOGNITION: i32 = 6;
pub const AAUDIO_INPUT_PRESET_UNPROCESSED: i32 = 9;

/// Сырые аргументы из JNI перед проверкой границ.
#[derive(Debug, Clone)]
pub struct RawAAudioArgs {
    pub sample_rate: i32,
    pub channels: i32,
    pub format: i32,
    pub input_preset: i32,
    pub performance_mode: i32,
    pub device_id: i32,
    pub duration_ms: i32,
    pub dump_pcm_path: String,
}

/// Проверенные параметры запуска AAudio-захвата.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AAudioProbeParams {
    pub sample_rate: u32,
    pub channels: u32,
    pub format: i32,
    pub input_preset: i32,
    pub performance_mode: i32,
    pub device_id: i32,
    pub duration_ms: u32,
    pub dump_pcm_path: Option<String>,
}

impl AAudioProbeParams {
    pub fn from_raw(raw: RawAAudioArgs) -> Result<Self, String> {
        if raw.sample_rate <= 0 {
            return Err(format!("sample_rate должен быть > 0, получено {}", raw.sample_rate));
        }
        if !(1..=8).contains(&raw.channels) {
            return Err(format!("channels должен быть в 1..=8, получено {}", raw.channels));
        }
        if !matches!(
            raw.format,
            AAUDIO_FORMAT_PCM_I16 | AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I24_PACKED | AAUDIO_FORMAT_PCM_I32
        ) {
            return Err(format!("неподдерживаемый aaudio format={}", raw.format));
        }
        if raw.duration_ms <= 0 {
            return Err(format!("duration_ms должен быть > 0, получено {}", raw.duration_ms));
        }
        Ok(Self {
            sample_rate: raw.sample_rate as u32,
            channels: raw.channels as u32,
            format: raw.format,
            input_preset: raw.input_preset,
            performance_mode: raw.performance_mode,
            device_id: raw.device_id,
            duration_ms: raw.duration_ms as u32,
            dump_pcm_path: if raw.dump_pcm_path.trim().is_empty() {
                None
            } else {
                Some(raw.dump_pcm_path)
            },
        })
    }

    pub fn bytes_per_sample(&self) -> usize {
        bytes_per_sample(self.format)
    }
}

pub fn bytes_per_sample(format: i32) -> usize {
    match format {
        AAUDIO_FORMAT_PCM_I16 => 2,
        AAUDIO_FORMAT_PCM_I24_PACKED => 3,
        AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I32 => 4,
        _ => 2,
    }
}

pub fn format_name(format: i32) -> &'static str {
    match format {
        AAUDIO_FORMAT_PCM_I16 => "PCM_I16",
        AAUDIO_FORMAT_PCM_FLOAT => "PCM_FLOAT",
        AAUDIO_FORMAT_PCM_I24_PACKED => "PCM_I24_PACKED",
        AAUDIO_FORMAT_PCM_I32 => "PCM_I32",
        0 => "UNSPECIFIED",
        -1 => "INVALID",
        _ => "UNKNOWN",
    }
}

pub fn input_preset_name(preset: i32) -> &'static str {
    match preset {
        AAUDIO_INPUT_PRESET_GENERIC => "GENERIC",
        AAUDIO_INPUT_PRESET_CAMCORDER => "CAMCORDER",
        AAUDIO_INPUT_PRESET_VOICE_RECOGNITION => "VOICE_RECOGNITION",
        AAUDIO_INPUT_PRESET_UNPROCESSED => "UNPROCESSED",
        _ => "OTHER",
    }
}

pub fn performance_mode_name(mode: i32) -> &'static str {
    match mode {
        AAUDIO_PERFORMANCE_MODE_NONE => "NONE",
        11 => "POWER_SAVING",
        AAUDIO_PERFORMANCE_MODE_LOW_LATENCY => "LOW_LATENCY",
        _ => "OTHER",
    }
}

/// Вычисляет `CLOCK_BOOTTIME` первого семпла (в наносекундах) по точке `(frame_position, time_ns)`.
pub fn anchor_boottime_ns(frame_position: i64, time_ns: i64, sample_rate: u32) -> Option<i64> {
    if sample_rate == 0 || frame_position < 0 || time_ns <= 0 {
        return None;
    }
    let offset_ns = (frame_position as i128)
        .saturating_mul(1_000_000_000)
        / (sample_rate as i128);
    i64::try_from((time_ns as i128).saturating_sub(offset_ns)).ok()
}

/// Считает линейные пики и сумму квадратов по сырым PCM-байтам в заданном формате.
#[derive(Debug, Default, Clone)]
pub struct AudioLevelAccumulator {
    pub sample_count: u64,
    pub peak_abs: f64,
    pub sum_squares: f64,
}

impl AudioLevelAccumulator {
    pub fn push_bytes(&mut self, format: i32, bytes: &[u8]) {
        match format {
            AAUDIO_FORMAT_PCM_I16 => {
                for chunk in bytes.chunks_exact(2) {
                    let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
                    self.record_sample(s);
                }
            }
            AAUDIO_FORMAT_PCM_I24_PACKED => {
                for chunk in bytes.chunks_exact(3) {
                    let raw = ((chunk[2] as i32) << 24 | (chunk[1] as i32) << 16 | (chunk[0] as i32) << 8) >> 8;
                    let s = raw as f64 / 8_388_608.0;
                    self.record_sample(s);
                }
            }
            AAUDIO_FORMAT_PCM_FLOAT => {
                for chunk in bytes.chunks_exact(4) {
                    let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64;
                    if s.is_finite() {
                        self.record_sample(s);
                    }
                }
            }
            AAUDIO_FORMAT_PCM_I32 => {
                for chunk in bytes.chunks_exact(4) {
                    let raw = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let s = raw as f64 / 2_147_483_648.0;
                    self.record_sample(s);
                }
            }
            _ => {}
        }
    }

    fn record_sample(&mut self, value: f64) {
        let abs = value.abs();
        if abs > self.peak_abs {
            self.peak_abs = abs;
        }
        self.sum_squares += value * value;
        self.sample_count += 1;
    }

    pub fn peak_dbfs(&self) -> Option<f64> {
        if self.sample_count == 0 || self.peak_abs <= 0.0 {
            return None;
        }
        Some(20.0 * self.peak_abs.log10())
    }

    pub fn rms_dbfs(&self) -> Option<f64> {
        if self.sample_count == 0 || self.sum_squares <= 0.0 {
            return None;
        }
        let rms = (self.sum_squares / (self.sample_count as f64)).sqrt();
        Some(20.0 * rms.log10())
    }
}

#[derive(Debug, Serialize, Default)]
pub struct AAudioProbeReport {
    pub ok: bool,
    pub error: Option<String>,
    pub requested: AAudioRequestedInfo,
    pub actual: Option<AAudioActualInfo>,
    pub frames_read: u64,
    pub bytes_written: u64,
    pub read_calls: u64,
    pub xrun_count: i32,
    pub ts_ok: u64,
    pub ts_err: u64,
    pub first_ts_frame_pos: Option<i64>,
    pub first_ts_boottime_ns: Option<i64>,
    pub last_ts_frame_pos: Option<i64>,
    pub last_ts_boottime_ns: Option<i64>,
    pub first_frame_boottime_ns: Option<i64>,
    pub last_anchor_boottime_ns: Option<i64>,
    pub anchor_drift_ns: Option<i64>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub wall_ms: u64,
}

#[derive(Debug, Serialize, Default)]
pub struct AAudioRequestedInfo {
    pub sample_rate: u32,
    pub channels: u32,
    pub format: String,
    pub input_preset: String,
    pub performance_mode: String,
    pub device_id: i32,
    pub duration_ms: u32,
}

#[derive(Debug, Serialize, Default)]
pub struct AAudioActualInfo {
    pub sample_rate: i32,
    pub hardware_sample_rate: i32,
    pub channels: i32,
    pub hardware_channels: i32,
    pub format: String,
    pub format_code: i32,
    pub hardware_format: String,
    pub hardware_format_code: i32,
    pub input_preset: String,
    pub input_preset_code: i32,
    pub performance_mode: String,
    pub performance_mode_code: i32,
    pub sharing_mode: i32,
    pub device_id: i32,
    pub frames_per_burst: i32,
    pub buffer_size_frames: i32,
    pub buffer_capacity_frames: i32,
}

#[cfg(target_os = "android")]
mod android_impl {
    use super::*;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::Write;
    use std::ptr;
    use std::time::{Duration, Instant};

    #[repr(C)]
    struct AAudioStreamBuilder {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct AAudioStream {
        _private: [u8; 0],
    }

    const AAUDIO_OK: i32 = 0;
    const READ_TIMEOUT_NS: i64 = 100_000_000;

    unsafe extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> i32;
        fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> i32;
        fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, direction: i32);
        fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, sample_rate: i32);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channel_count: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: i32);
        fn AAudioStreamBuilder_setInputPreset(builder: *mut AAudioStreamBuilder, preset: i32);
        fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setDeviceId(builder: *mut AAudioStreamBuilder, device_id: i32);
        fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> i32;
        fn AAudioStream_requestStart(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_requestStop(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_close(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_read(
            stream: *mut AAudioStream,
            buffer: *mut c_void,
            num_frames: i32,
            timeout_nanoseconds: i64,
        ) -> i32;
        fn AAudioStream_getTimestamp(
            stream: *mut AAudioStream,
            clockid: libc::clockid_t,
            frame_position: *mut i64,
            time_nanoseconds: *mut i64,
        ) -> i32;
        fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getHardwareSampleRate(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getHardwareChannelCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFormat(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getHardwareFormat(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getInputPreset(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getPerformanceMode(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getSharingMode(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getDeviceId(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFramesPerBurst(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getBufferSizeInFrames(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getBufferCapacityInFrames(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getXRunCount(stream: *mut AAudioStream) -> i32;
    }

    struct BuilderGuard(*mut AAudioStreamBuilder);
    impl Drop for BuilderGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: builder создан через AAudio_createStreamBuilder.
                unsafe { AAudioStreamBuilder_delete(self.0) };
            }
        }
    }

    struct StreamGuard(*mut AAudioStream);
    impl Drop for StreamGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: stream открыт через AAudioStreamBuilder_openStream.
                unsafe {
                    AAudioStream_requestStop(self.0);
                    AAudioStream_close(self.0);
                }
            }
        }
    }

    pub fn run_probe(params: AAudioProbeParams) -> AAudioProbeReport {
        let mut report = AAudioProbeReport {
            requested: AAudioRequestedInfo {
                sample_rate: params.sample_rate,
                channels: params.channels,
                format: format_name(params.format).to_owned(),
                input_preset: input_preset_name(params.input_preset).to_owned(),
                performance_mode: performance_mode_name(params.performance_mode).to_owned(),
                device_id: params.device_id,
                duration_ms: params.duration_ms,
            },
            ..AAudioProbeReport::default()
        };

        let mut raw_builder: *mut AAudioStreamBuilder = ptr::null_mut();
        // SAFETY: out-указатель валиден.
        let rc = unsafe { AAudio_createStreamBuilder(&mut raw_builder) };
        if rc != AAUDIO_OK || raw_builder.is_null() {
            report.error = Some(format!("AAudio_createStreamBuilder: rc={rc}"));
            return report;
        }
        let _builder_guard = BuilderGuard(raw_builder);

        // SAFETY: raw_builder валиден.
        unsafe {
            AAudioStreamBuilder_setDirection(raw_builder, AAUDIO_DIRECTION_INPUT);
            AAudioStreamBuilder_setSampleRate(raw_builder, params.sample_rate as i32);
            AAudioStreamBuilder_setChannelCount(raw_builder, params.channels as i32);
            AAudioStreamBuilder_setFormat(raw_builder, params.format);
            AAudioStreamBuilder_setInputPreset(raw_builder, params.input_preset);
            AAudioStreamBuilder_setPerformanceMode(raw_builder, params.performance_mode);
            AAudioStreamBuilder_setSharingMode(raw_builder, AAUDIO_SHARING_MODE_SHARED);
            if params.device_id > 0 {
                AAudioStreamBuilder_setDeviceId(raw_builder, params.device_id);
            }
        }

        let mut raw_stream: *mut AAudioStream = ptr::null_mut();
        // SAFETY: raw_builder и out-указатель валидны.
        let open_rc = unsafe { AAudioStreamBuilder_openStream(raw_builder, &mut raw_stream) };
        if open_rc != AAUDIO_OK || raw_stream.is_null() {
            report.error = Some(format!("AAudioStreamBuilder_openStream: rc={open_rc}"));
            return report;
        }
        let _stream_guard = StreamGuard(raw_stream);

        // SAFETY: поток успешно открыт.
        let actual = unsafe {
            let fmt = AAudioStream_getFormat(raw_stream);
            let hw_fmt = AAudioStream_getHardwareFormat(raw_stream);
            let preset = AAudioStream_getInputPreset(raw_stream);
            let perf = AAudioStream_getPerformanceMode(raw_stream);
            AAudioActualInfo {
                sample_rate: AAudioStream_getSampleRate(raw_stream),
                hardware_sample_rate: AAudioStream_getHardwareSampleRate(raw_stream),
                channels: AAudioStream_getChannelCount(raw_stream),
                hardware_channels: AAudioStream_getHardwareChannelCount(raw_stream),
                format: format_name(fmt).to_owned(),
                format_code: fmt,
                hardware_format: format_name(hw_fmt).to_owned(),
                hardware_format_code: hw_fmt,
                input_preset: input_preset_name(preset).to_owned(),
                input_preset_code: preset,
                performance_mode: performance_mode_name(perf).to_owned(),
                performance_mode_code: perf,
                sharing_mode: AAudioStream_getSharingMode(raw_stream),
                device_id: AAudioStream_getDeviceId(raw_stream),
                frames_per_burst: AAudioStream_getFramesPerBurst(raw_stream),
                buffer_size_frames: AAudioStream_getBufferSizeInFrames(raw_stream),
                buffer_capacity_frames: AAudioStream_getBufferCapacityInFrames(raw_stream),
            }
        };
        let actual_format = actual.format_code;
        let actual_channels = actual.channels.max(1) as usize;
        let actual_rate = actual.sample_rate.max(1) as u32;
        let block_frames = actual.frames_per_burst.max(256) as usize;
        report.actual = Some(actual);

        let mut pcm_file = match &params.dump_pcm_path {
            Some(path) => match File::create(path) {
                Ok(file) => Some(file),
                Err(err) => {
                    report.error = Some(format!("не удалось создать PCM-файл {path}: {err}"));
                    return report;
                }
            },
            None => None,
        };

        // SAFETY: поток открыт.
        let start_rc = unsafe { AAudioStream_requestStart(raw_stream) };
        if start_rc != AAUDIO_OK {
            report.error = Some(format!("AAudioStream_requestStart: rc={start_rc}"));
            return report;
        }

        let frame_bytes = bytes_per_sample(actual_format) * actual_channels;
        let mut buf = vec![0u8; block_frames * frame_bytes];
        let mut levels = AudioLevelAccumulator::default();
        let started = Instant::now();
        let target_duration = Duration::from_millis(u64::from(params.duration_ms));

        while started.elapsed() < target_duration {
            // SAFETY: buf вмещает block_frames * frame_bytes.
            let read_rc = unsafe {
                AAudioStream_read(
                    raw_stream,
                    buf.as_mut_ptr().cast(),
                    block_frames as i32,
                    READ_TIMEOUT_NS,
                )
            };
            if read_rc < 0 {
                report.error = Some(format!("AAudioStream_read: rc={read_rc}"));
                break;
            }
            if read_rc == 0 {
                continue;
            }
            report.read_calls += 1;
            let frames = read_rc as u64;
            report.frames_read += frames;
            let slice = &buf[..(frames as usize) * frame_bytes];
            levels.push_bytes(actual_format, slice);
            if let Some(file) = pcm_file.as_mut() {
                if let Err(err) = file.write_all(slice) {
                    report.error = Some(format!("ошибка записи PCM: {err}"));
                    break;
                }
                report.bytes_written += slice.len() as u64;
            }

            let mut frame_pos = 0i64;
            let mut time_ns = 0i64;
            // SAFETY: указатели валидны.
            let ts_rc = unsafe {
                AAudioStream_getTimestamp(raw_stream, libc::CLOCK_BOOTTIME, &mut frame_pos, &mut time_ns)
            };
            if ts_rc == AAUDIO_OK {
                report.ts_ok += 1;
                if report.first_ts_frame_pos.is_none() {
                    report.first_ts_frame_pos = Some(frame_pos);
                    report.first_ts_boottime_ns = Some(time_ns);
                    report.first_frame_boottime_ns = anchor_boottime_ns(frame_pos, time_ns, actual_rate);
                }
                report.last_ts_frame_pos = Some(frame_pos);
                report.last_ts_boottime_ns = Some(time_ns);
                report.last_anchor_boottime_ns = anchor_boottime_ns(frame_pos, time_ns, actual_rate);
            } else {
                report.ts_err += 1;
            }
        }

        // SAFETY: поток жив.
        report.xrun_count = unsafe { AAudioStream_getXRunCount(raw_stream) };
        report.peak_dbfs = levels.peak_dbfs();
        report.rms_dbfs = levels.rms_dbfs();
        report.wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let (Some(first_a), Some(last_a)) = (report.first_frame_boottime_ns, report.last_anchor_boottime_ns) {
            report.anchor_drift_ns = Some(last_a - first_a);
        }
        report.ok = report.error.is_none() && report.frames_read > 0;
        report
    }
}

#[cfg(target_os = "android")]
pub fn run_aaudio_probe_json(params: Result<AAudioProbeParams, String>) -> Result<String, crate::error::ProbeError> {
    let report = match params {
        Ok(valid) => android_impl::run_probe(valid),
        Err(reason) => AAudioProbeReport {
            error: Some(reason),
            ..AAudioProbeReport::default()
        },
    };
    Ok(serde_json::to_string(&report)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_validate_bounds() {
        let make = |sr, ch, fmt, dur| {
            AAudioProbeParams::from_raw(RawAAudioArgs {
                sample_rate: sr,
                channels: ch,
                format: fmt,
                input_preset: AAUDIO_INPUT_PRESET_UNPROCESSED,
                performance_mode: AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                device_id: 0,
                duration_ms: dur,
                dump_pcm_path: String::new(),
            })
        };
        assert!(make(0, 1, AAUDIO_FORMAT_PCM_I16, 500).is_err());
        assert!(make(48000, 0, AAUDIO_FORMAT_PCM_I16, 500).is_err());
        assert!(make(48000, 2, 99, 500).is_err());
        assert!(make(48000, 2, AAUDIO_FORMAT_PCM_I24_PACKED, 0).is_err());
        let ok = make(48000, 2, AAUDIO_FORMAT_PCM_I24_PACKED, 500).expect("валидные параметры");
        assert_eq!(ok.bytes_per_sample(), 3);
        assert!(ok.dump_pcm_path.is_none());
    }

    #[test]
    fn anchor_calculation_matches_sample_rate() {
        // 48_000 семплов при 48 кГц = ровно 1 секунда.
        assert_eq!(anchor_boottime_ns(48_000, 10_000_000_000, 48_000), Some(9_000_000_000));
        assert_eq!(anchor_boottime_ns(-1, 10_000_000_000, 48_000), None);
        assert_eq!(anchor_boottime_ns(100, 10_000_000_000, 0), None);
    }

    #[test]
    fn level_accumulator_handles_i16_and_i24() {
        let mut acc16 = AudioLevelAccumulator::default();
        // Половина полной шкалы: 16384 / 32768 = 0.5 -> ~ -6.02 dBFS
        let bytes16 = 16384_i16.to_le_bytes();
        acc16.push_bytes(AAUDIO_FORMAT_PCM_I16, &bytes16);
        let peak = acc16.peak_dbfs().expect("peak");
        assert!((peak - (-6.0206)).abs() < 0.01, "peak={peak}");

        let mut acc24 = AudioLevelAccumulator::default();
        // 0x400000 = 4194304 = 0.5 полной шкалы 24-бит (little-endian: 00 00 40)
        acc24.push_bytes(AAUDIO_FORMAT_PCM_I24_PACKED, &[0x00, 0x00, 0x40]);
        let peak24 = acc24.peak_dbfs().expect("peak24");
        assert!((peak24 - (-6.0206)).abs() < 0.01, "peak24={peak24}");
    }
}
