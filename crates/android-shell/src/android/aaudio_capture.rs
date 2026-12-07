//! Safety-модуль NDK `AAudio` (`aaudio/AAudio.h`) для «Своей» аудиосистемы (`UNPROCESSED`).
//!
//! По результатам разведки 00 на OnePlus 11 (`CPH2447`) обязательно открывается
//! в `AAUDIO_PERFORMANCE_MODE_NONE` (в `LOW_LATENCY` `AAudioStream_getTimestamp` всегда падает),
//! сначала пробуется `PCM_I24_PACKED`, затем `PCM_I16` с единой шкалой `CLOCK_BOOTTIME`.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use shell_contract::audio_capture::{AudioCaptureError, AudioReadStatus, AudioSampleEncoding};

#[repr(C)]
struct AAudioStreamBuilder {
    _private: [u8; 0],
}

#[repr(C)]
struct AAudioStream {
    _private: [u8; 0],
}

const AAUDIO_OK: i32 = 0;
const AAUDIO_DIRECTION_INPUT: i32 = 1;
const AAUDIO_FORMAT_PCM_I16: i32 = 1;
const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
const AAUDIO_FORMAT_PCM_I24_PACKED: i32 = 3;
const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
const AAUDIO_PERFORMANCE_MODE_NONE: i32 = 10;
const AAUDIO_INPUT_PRESET_UNPROCESSED: i32 = 9;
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
    fn AAudioStreamBuilder_openStream(builder: *mut AAudioStreamBuilder, stream: *mut *mut AAudioStream) -> i32;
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
    fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getFormat(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getFramesPerBurst(stream: *mut AAudioStream) -> i32;
}

struct BuilderGuard(NonNull<AAudioStreamBuilder>);
impl Drop for BuilderGuard {
    fn drop(&mut self) {
        // SAFETY: builder создан через AAudio_createStreamBuilder и освобождается один раз.
        unsafe { AAudioStreamBuilder_delete(self.0.as_ptr()) };
    }
}

/// Открытый NDK-поток `AAudio` в режиме `UNPROCESSED + PERFORMANCE_MODE_NONE`.
pub struct AAudioInputHandle {
    stream: NonNull<AAudioStream>,
    sample_rate_hz: u32,
    channel_count: u8,
    encoding: AudioSampleEncoding,
    block_frames: usize,
    total_frames_read: i64,
    last_anchor_frame: Option<i64>,
    last_anchor_ns: Option<i64>,
}

// SAFETY: AAudioStream не привязан к конкретному потоку; им владеет ровно один поток чтения.
unsafe impl Send for AAudioInputHandle {}

impl Drop for AAudioInputHandle {
    fn drop(&mut self) {
        // SAFETY: поток создан AAudioStreamBuilder_openStream и закрывается ровно один раз.
        unsafe {
            AAudioStream_requestStop(self.stream.as_ptr());
            AAudioStream_close(self.stream.as_ptr());
        }
    }
}

impl AAudioInputHandle {
    pub fn open(
        sample_rate_hz: u32,
        channel_count: u8,
        prefer_24bit: bool,
        device_id: i32,
    ) -> Result<Self, AudioCaptureError> {
        let formats: &[i32] = if prefer_24bit {
            &[AAUDIO_FORMAT_PCM_I24_PACKED, AAUDIO_FORMAT_PCM_I16]
        } else {
            &[AAUDIO_FORMAT_PCM_I16]
        };

        let mut last_err = String::new();
        for &fmt in formats {
            match Self::try_open_format(sample_rate_hz, channel_count, fmt, device_id) {
                Ok(handle) => return Ok(handle),
                Err(reason) => last_err = reason,
            }
        }
        Err(AudioCaptureError::OpenFailed { reason: last_err })
    }

    fn try_open_format(sample_rate_hz: u32, channel_count: u8, format: i32, device_id: i32) -> Result<Self, String> {
        let mut raw_builder: *mut AAudioStreamBuilder = ptr::null_mut();
        // SAFETY: out-указатель на локальный слот валиден.
        let rc = unsafe { AAudio_createStreamBuilder(&mut raw_builder) };
        let Some(builder) = NonNull::new(raw_builder) else {
            return Err(format!("AAudio_createStreamBuilder rc={rc}"));
        };
        let _builder_guard = BuilderGuard(builder);

        // SAFETY: builder валиден до конца области видимости.
        unsafe {
            AAudioStreamBuilder_setDirection(builder.as_ptr(), AAUDIO_DIRECTION_INPUT);
            AAudioStreamBuilder_setSampleRate(builder.as_ptr(), sample_rate_hz as i32);
            AAudioStreamBuilder_setChannelCount(builder.as_ptr(), i32::from(channel_count));
            AAudioStreamBuilder_setFormat(builder.as_ptr(), format);
            AAudioStreamBuilder_setInputPreset(builder.as_ptr(), AAUDIO_INPUT_PRESET_UNPROCESSED);
            AAudioStreamBuilder_setPerformanceMode(builder.as_ptr(), AAUDIO_PERFORMANCE_MODE_NONE);
            AAudioStreamBuilder_setSharingMode(builder.as_ptr(), AAUDIO_SHARING_MODE_SHARED);
            if device_id > 0 {
                AAudioStreamBuilder_setDeviceId(builder.as_ptr(), device_id);
            }
        }

        let mut raw_stream: *mut AAudioStream = ptr::null_mut();
        // SAFETY: builder и out-указатель валидны.
        let open_rc = unsafe { AAudioStreamBuilder_openStream(builder.as_ptr(), &mut raw_stream) };
        let Some(stream) = NonNull::new(raw_stream) else {
            return Err(format!("AAudioStreamBuilder_openStream(fmt={format}) rc={open_rc}"));
        };

        // SAFETY: поток успешно открыт; читаем его фактические параметры и запускаем захват.
        let (actual_rate, actual_ch, actual_fmt, burst) = unsafe {
            (
                AAudioStream_getSampleRate(stream.as_ptr()),
                AAudioStream_getChannelCount(stream.as_ptr()),
                AAudioStream_getFormat(stream.as_ptr()),
                AAudioStream_getFramesPerBurst(stream.as_ptr()),
            )
        };
        let encoding = match actual_fmt {
            AAUDIO_FORMAT_PCM_I24_PACKED => AudioSampleEncoding::Pcm24PackedLe,
            AAUDIO_FORMAT_PCM_FLOAT => AudioSampleEncoding::PcmFloatLe,
            AAUDIO_FORMAT_PCM_I16 => AudioSampleEncoding::Pcm16Le,
            other => {
                // SAFETY: несовместимый формат — закрываем поток перед возвратом ошибки.
                unsafe { AAudioStream_close(stream.as_ptr()) };
                return Err(format!("неподдерживаемый формат AAudio: {other}"));
            }
        };

        // SAFETY: поток настроен.
        let start_rc = unsafe { AAudioStream_requestStart(stream.as_ptr()) };
        if start_rc != AAUDIO_OK {
            // SAFETY: запуск не удался — закрываем открытый поток.
            unsafe { AAudioStream_close(stream.as_ptr()) };
            return Err(format!("AAudioStream_requestStart rc={start_rc}"));
        }

        Ok(Self {
            stream,
            sample_rate_hz: actual_rate.max(1) as u32,
            channel_count: actual_ch.clamp(1, 2) as u8,
            encoding,
            block_frames: burst.max(256) as usize,
            total_frames_read: 0,
            last_anchor_frame: None,
            last_anchor_ns: None,
        })
    }

    pub const fn encoding(&self) -> AudioSampleEncoding {
        self.encoding
    }

    pub const fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    pub const fn channel_count(&self) -> u8 {
        self.channel_count
    }

    pub fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        let frame_bytes = self.encoding.bytes_per_sample() * usize::from(self.channel_count);
        let target_bytes = self.block_frames * frame_bytes;
        if out_bytes.len() < target_bytes {
            out_bytes.resize(target_bytes, 0);
        }

        // SAFETY: out_bytes вмещает block_frames * frame_bytes.
        let frames_read = unsafe {
            AAudioStream_read(
                self.stream.as_ptr(),
                out_bytes.as_mut_ptr().cast(),
                self.block_frames as i32,
                READ_TIMEOUT_NS,
            )
        };
        if frames_read < 0 {
            return Err(AudioCaptureError::ReadFailed {
                reason: format!("AAudioStream_read rc={frames_read}"),
            });
        }
        if frames_read == 0 {
            return Ok(AudioReadStatus {
                frames_read: 0,
                bytes_read: 0,
                timestamp_boottime_ns: current_boottime_ns(),
                timestamp_available: false,
            });
        }

        let chunk_start_frame = self.total_frames_read;
        self.total_frames_read += i64::from(frames_read);
        let bytes_read = (frames_read as usize) * frame_bytes;

        let mut ts_frame_pos = 0_i64;
        let mut ts_time_ns = 0_i64;
        // SAFETY: указатели валидны, CLOCK_BOOTTIME поддерживается в PERFORMANCE_MODE_NONE.
        let ts_rc = unsafe {
            AAudioStream_getTimestamp(
                self.stream.as_ptr(),
                libc::CLOCK_BOOTTIME,
                &mut ts_frame_pos,
                &mut ts_time_ns,
            )
        };
        let (timestamp_boottime_ns, timestamp_available) = if ts_rc == AAUDIO_OK && ts_time_ns > 0 {
            self.last_anchor_frame = Some(ts_frame_pos);
            self.last_anchor_ns = Some(ts_time_ns);
            let offset_ns =
                (i128::from(chunk_start_frame - ts_frame_pos) * 1_000_000_000) / i128::from(self.sample_rate_hz.max(1));
            (ts_time_ns.saturating_add(offset_ns as i64), true)
        } else if let (Some(af), Some(an)) = (self.last_anchor_frame, self.last_anchor_ns) {
            let offset_ns =
                (i128::from(chunk_start_frame - af) * 1_000_000_000) / i128::from(self.sample_rate_hz.max(1));
            (an.saturating_add(offset_ns as i64), false)
        } else {
            (current_boottime_ns(), false)
        };

        Ok(AudioReadStatus {
            frames_read: frames_read as u32,
            bytes_read,
            timestamp_boottime_ns,
            timestamp_available,
        })
    }
}

fn current_boottime_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts валиден, CLOCK_BOOTTIME присутствует на Android/Linux.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    if rc == 0 {
        ts.tv_sec.saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec)
    } else {
        0
    }
}
