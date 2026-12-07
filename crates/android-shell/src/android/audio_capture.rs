//! Реализация [`AudioCaptureService`] для Android: `AAudio UNPROCESSED` (`OwnDsp`) и `AudioRecord CAMCORDER` (`Vendor`).

use std::sync::Arc;

use jni::objects::{JByteArray, JLongArray, JValue};
use jni::{jni_sig, jni_str};
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureBackendKind, AudioCaptureError, AudioCaptureService, AudioCaptureSpec,
    AudioCaptureStream, AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo, AudioSampleEncoding,
};

use super::aaudio_capture::AAudioInputHandle;
use super::runtime::{CountedGlobal, ShellRuntime};
use super::services::AndroidShellServices;
use super::still_jni::{audio_record_bridge_object, audio_router_object, call_jvm, call_platform};
use crate::audio_capture_wire::{
    android_encoding_to_contract, android_preset_to_backend, audio_record_preset_candidates, parse_coexistence_json,
    parse_route_json, source_to_platform_code, validate_capture_spec,
};
use crate::platform_call_error::PlatformCallError;

/// Сервис захвата звука с микрофонов телефона (`OwnUnprocessed` vs `VendorCamcorder`).
pub struct AndroidAudioCaptureService {
    runtime: Arc<ShellRuntime>,
}

impl AndroidAudioCaptureService {
    pub fn new(services: &AndroidShellServices) -> Self {
        Self {
            runtime: Arc::clone(services.runtime()),
        }
    }

    fn resolve_route(&self, spec: &AudioCaptureSpec) -> Result<AudioRouteInfo, AudioCaptureError> {
        let code = source_to_platform_code(spec.source);
        let json = call_platform(&self.runtime, |env, platform| {
            let router = audio_router_object(env, platform)?;
            let res = env
                .call_method(
                    &router,
                    jni_str!("resolveRouteJson"),
                    jni_sig!("(I)Ljava/lang/String;"),
                    &[JValue::Int(code)],
                )?
                .l()?;
            env.cast_local::<jni::objects::JString>(res)?.try_to_string(env)
        })
        .map_err(map_call_error)?;
        parse_route_json(&json, AudioActualBackend::AAudioUnprocessed)
    }

    fn release_bt_route(&self) {
        let _ = call_platform(&self.runtime, |env, platform| {
            let router = audio_router_object(env, platform)?;
            env.call_method(&router, jni_str!("releaseBluetoothRouteIfActive"), jni_sig!("()V"), &[])?;
            Ok(())
        });
    }

    fn open_audio_record_fallback(
        &self,
        spec: &AudioCaptureSpec,
        route: &mut AudioRouteInfo,
    ) -> Result<AudioRecordStreamHandle, AudioCaptureError> {
        let candidates = audio_record_preset_candidates(spec.backend);
        let accounting = Arc::clone(self.runtime.accounting());
        let mut last_err = None;
        for &preset in candidates {
            let opened = call_platform(&self.runtime, |env, platform| {
                let bridge = audio_record_bridge_object(env, platform)?;
                let session = env
                    .call_method(
                        &bridge,
                        jni_str!("open"),
                        jni_sig!("(IIIZI)Ldev/fasticamera/AudioRecordSession;"),
                        &[
                            JValue::Int(preset),
                            JValue::Int(spec.sample_rate_hz as i32),
                            JValue::Int(i32::from(spec.channel_count)),
                            JValue::Bool(
                                spec.prefer_24bit && matches!(spec.backend, AudioCaptureBackendKind::OwnUnprocessed),
                            ),
                            JValue::Int(route.device_id),
                        ],
                    )?
                    .l()?;
                let sample_rate = env
                    .call_method(&session, jni_str!("sampleRate"), jni_sig!("()I"), &[])?
                    .i()? as u32;
                let channels = env
                    .call_method(&session, jni_str!("channels"), jni_sig!("()I"), &[])?
                    .i()? as u8;
                let encoding_code = env
                    .call_method(&session, jni_str!("encodingCode"), jni_sig!("()I"), &[])?
                    .i()?;
                let global = CountedGlobal::new(env.new_global_ref(&session)?, Arc::clone(&accounting));
                Ok((global, sample_rate, channels, encoding_code))
            });
            match opened {
                Ok((session, sample_rate_hz, channel_count, encoding_code)) => {
                    route.actual_backend = android_preset_to_backend(preset);
                    return Ok(AudioRecordStreamHandle {
                        runtime: Arc::clone(&self.runtime),
                        session: Some(session),
                        encoding: android_encoding_to_contract(encoding_code),
                        sample_rate_hz,
                        channel_count,
                        java_buf: None,
                    });
                }
                Err(err) => last_err = Some(map_call_error(err)),
            }
        }
        Err(last_err.unwrap_or_else(|| AudioCaptureError::OpenFailed {
            reason: "ни один профиль AudioRecord не открылся".to_owned(),
        }))
    }
}

impl AudioCaptureService for AndroidAudioCaptureService {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        validate_capture_spec(spec)?;
        let has_perm = call_platform(&self.runtime, |env, platform| {
            let bridge = audio_record_bridge_object(env, platform)?;
            env.call_method(&bridge, jni_str!("hasAudioPermission"), jni_sig!("()Z"), &[])?
                .z()
        })
        .map_err(map_call_error)?;
        if !has_perm {
            return Err(AudioCaptureError::PermissionDenied);
        }

        let mut route = self.resolve_route(spec)?;
        let release_bt_on_drop = route.bluetooth_hfp_warning;

        let inner = match spec.backend {
            AudioCaptureBackendKind::OwnUnprocessed => {
                match AAudioInputHandle::open(
                    spec.sample_rate_hz,
                    spec.channel_count,
                    spec.prefer_24bit,
                    route.device_id,
                ) {
                    Ok(handle) => {
                        route.actual_backend = AudioActualBackend::AAudioUnprocessed;
                        StreamInner::AAudio(handle)
                    }
                    Err(err) => {
                        tracing::warn!(
                            target: "fasticamera::audio",
                            %err,
                            "AAudio UNPROCESSED не открылся, переходим на AudioRecord fallback"
                        );
                        match self.open_audio_record_fallback(spec, &mut route) {
                            Ok(rec) => StreamInner::AudioRecord(rec),
                            Err(rec_err) => {
                                if release_bt_on_drop {
                                    self.release_bt_route();
                                }
                                return Err(rec_err);
                            }
                        }
                    }
                }
            }
            AudioCaptureBackendKind::VendorCamcorder => match self.open_audio_record_fallback(spec, &mut route) {
                Ok(rec) => StreamInner::AudioRecord(rec),
                Err(rec_err) => {
                    if release_bt_on_drop {
                        self.release_bt_route();
                    }
                    return Err(rec_err);
                }
            },
        };

        Ok(Box::new(AndroidAudioCaptureStream {
            runtime: Arc::clone(&self.runtime),
            route,
            inner,
            release_bt_on_drop,
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        let json = call_platform(&self.runtime, |env, platform| {
            let router = audio_router_object(env, platform)?;
            let res = env
                .call_method(
                    &router,
                    jni_str!("queryCoexistenceJson"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            env.cast_local::<jni::objects::JString>(res)?.try_to_string(env)
        });
        match json {
            Ok(s) => parse_coexistence_json(&s).unwrap_or_default(),
            Err(_) => AudioPlaybackCoexistenceState::default(),
        }
    }
}

enum StreamInner {
    AAudio(AAudioInputHandle),
    AudioRecord(AudioRecordStreamHandle),
}

struct AndroidAudioCaptureStream {
    runtime: Arc<ShellRuntime>,
    route: AudioRouteInfo,
    inner: StreamInner,
    release_bt_on_drop: bool,
}

impl AudioCaptureStream for AndroidAudioCaptureStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }

    fn encoding(&self) -> AudioSampleEncoding {
        match &self.inner {
            StreamInner::AAudio(h) => h.encoding(),
            StreamInner::AudioRecord(r) => r.encoding,
        }
    }

    fn sample_rate_hz(&self) -> u32 {
        match &self.inner {
            StreamInner::AAudio(h) => h.sample_rate_hz(),
            StreamInner::AudioRecord(r) => r.sample_rate_hz,
        }
    }

    fn channel_count(&self) -> u8 {
        match &self.inner {
            StreamInner::AAudio(h) => h.channel_count(),
            StreamInner::AudioRecord(r) => r.channel_count,
        }
    }

    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        match &mut self.inner {
            StreamInner::AAudio(h) => h.read_chunk(out_bytes),
            StreamInner::AudioRecord(r) => r.read_chunk(out_bytes),
        }
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        let json = call_platform(&self.runtime, |env, platform| {
            let router = audio_router_object(env, platform)?;
            let res = env
                .call_method(
                    &router,
                    jni_str!("queryCoexistenceJson"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            env.cast_local::<jni::objects::JString>(res)?.try_to_string(env)
        });
        match json {
            Ok(s) => parse_coexistence_json(&s).unwrap_or_default(),
            Err(_) => AudioPlaybackCoexistenceState::default(),
        }
    }
}

impl Drop for AndroidAudioCaptureStream {
    fn drop(&mut self) {
        if self.release_bt_on_drop {
            let _ = call_platform(&self.runtime, |env, platform| {
                let router = audio_router_object(env, platform)?;
                env.call_method(&router, jni_str!("releaseBluetoothRouteIfActive"), jni_sig!("()V"), &[])?;
                Ok(())
            });
        }
    }
}

struct AudioRecordStreamHandle {
    runtime: Arc<ShellRuntime>,
    session: Option<CountedGlobal>,
    encoding: AudioSampleEncoding,
    sample_rate_hz: u32,
    channel_count: u8,
    java_buf: Option<CountedGlobal>,
}

impl AudioRecordStreamHandle {
    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        let Some(session) = &self.session else {
            return Err(AudioCaptureError::ReadFailed {
                reason: "AudioRecord уже закрыт".to_owned(),
            });
        };
        let frame_bytes = self.encoding.bytes_per_sample() * usize::from(self.channel_count);
        let chunk_bytes = 960 * frame_bytes;
        if out_bytes.len() < chunk_bytes {
            out_bytes.resize(chunk_bytes, 0);
        }

        let accounting = Arc::clone(self.runtime.accounting());
        let (bytes_read, ts_ns, ts_ok) = call_jvm(|env| {
            let jbuf = match &self.java_buf {
                Some(existing) => {
                    let local = env.new_local_ref(existing.object())?;
                    env.cast_local::<JByteArray>(local)?
                }
                None => {
                    let arr = env.new_byte_array(chunk_bytes)?;
                    let obj: &jni::objects::JObject<'_> = arr.as_ref();
                    let g = CountedGlobal::new(env.new_global_ref(obj)?, Arc::clone(&accounting));
                    self.java_buf = Some(g);
                    arr
                }
            };
            let result_obj = env
                .call_method(
                    session.object(),
                    jni_str!("readChunk"),
                    jni_sig!("([B)[J"),
                    &[JValue::Object(&jbuf)],
                )?
                .l()?;
            let result_arr = env.cast_local::<JLongArray>(result_obj)?;
            let mut vals = [0_i64; 3];
            result_arr.get_region(env, 0, &mut vals)?;
            let n = usize::try_from(vals[0]).unwrap_or(0).min(chunk_bytes);
            if n > 0 {
                let dst = &mut out_bytes[..n];
                // SAFETY: i8 и u8 имеют одинаковую раскладку и размер.
                let signed_dst: &mut [i8] = unsafe { std::slice::from_raw_parts_mut(dst.as_mut_ptr().cast(), n) };
                jbuf.get_region(env, 0, signed_dst)?;
            }
            Ok((vals[0], vals[1], vals[2] != 0))
        })
        .map_err(|err| match err {
            PlatformCallError::NotAttached => AudioCaptureError::ReadFailed {
                reason: "платформа Android не подключена".to_owned(),
            },
            PlatformCallError::Failed(reason) => AudioCaptureError::ReadFailed { reason },
        })?;

        if bytes_read < 0 {
            return Err(AudioCaptureError::ReadFailed {
                reason: format!("AudioRecord.read вернул {bytes_read}"),
            });
        }
        let bytes_read_u = bytes_read as usize;
        Ok(AudioReadStatus {
            frames_read: (bytes_read_u / frame_bytes) as u32,
            bytes_read: bytes_read_u,
            timestamp_boottime_ns: ts_ns,
            timestamp_available: ts_ok,
        })
    }
}

impl Drop for AudioRecordStreamHandle {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = call_jvm(|env| {
                env.call_method(session.object(), jni_str!("close"), jni_sig!("()V"), &[])?;
                Ok(())
            });
        }
    }
}

fn map_call_error(err: PlatformCallError) -> AudioCaptureError {
    match err {
        PlatformCallError::NotAttached => AudioCaptureError::Platform {
            reason: "платформа Android не подключена".to_owned(),
        },
        PlatformCallError::Failed(msg) => {
            if msg.contains("RECORD_AUDIO") || msg.contains("SecurityException") {
                AudioCaptureError::PermissionDenied
            } else {
                AudioCaptureError::OpenFailed { reason: msg }
            }
        }
    }
}
