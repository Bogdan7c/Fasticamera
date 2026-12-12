//! Платформенный видеорекордер (сессия 02): JNI-обёртка над Kotlin `VideoMediaCodecBridge`
//! и управление жизненным циклом `VideoRecordingForegroundService`.

use std::sync::Arc;
use std::time::Duration;

use jni::objects::JValue;
use jni::{jni_sig, jni_str};
use shell_contract::commands::CommandOutcome;
use shell_contract::surface::{NativeSurface, SurfaceGeneration};
use shell_contract::video_recorder::{
    AudioPcmQueue, ForegroundMicUsage, VideoOutputTarget, VideoPauseUpdate, VideoRecorderFailure,
    VideoRecorderRuntimeState, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec, VideoRecorderStats,
};

use super::mov_recorder::AndroidMovRecorderSession;
use super::native_window::NativeWindowRef;
use super::platform_calls::PlatformCall;
use super::runtime::{CountedGlobal, ShellRuntime};
use super::services::AndroidShellServices;
use super::still_jni::{call_jvm, call_platform, video_recorder_object};
use crate::platform_call_error::PlatformCallError;
use crate::video_recorder_wire::{
    AUDIO_MODE_EXTERNAL_MOV_LPCM, AUDIO_MODE_EXTERNAL_RUST_MP4_AAC, TARGET_MODE_FILE_PATH, TARGET_MODE_MEDIA_STORE,
    TARGET_MODE_SAF_TREE, classify_recorder_failure, finish_timeout_millis, parse_recorder_stats,
    prepare_video_recorder_request,
};

const VIDEO_RECORDER_SURFACE_GENERATION: SurfaceGeneration = SurfaceGeneration::new(0);

/// Продуктовый сервис видеозаписи на телефоне.
pub struct AndroidVideoRecorderService {
    runtime: Arc<ShellRuntime>,
}

impl AndroidVideoRecorderService {
    pub fn new(services: &AndroidShellServices) -> Self {
        Self {
            runtime: Arc::clone(services.runtime()),
        }
    }
}

impl VideoRecorderService for AndroidVideoRecorderService {
    fn has_audio_permission(&self) -> bool {
        let outcome = call_platform(&self.runtime, |env, platform| {
            let recorder = video_recorder_object(env, platform)?;
            env.call_method(&recorder, jni_str!("hasAudioPermission"), jni_sig!("()Z"), &[])?
                .z()
        });
        outcome.unwrap_or(false)
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        if self.runtime.attached_platform().is_none() {
            return CommandOutcome::NotAttached;
        }
        self.runtime.calls().enqueue(PlatformCall::RequestAudioPermission)
    }

    fn available_space_bytes(&self, target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        let (target_mode, file_path, saf_tree_uri, saf_removable_usb) = match target {
            VideoOutputTarget::MediaStore { .. } => (TARGET_MODE_MEDIA_STORE, String::new(), String::new(), false),
            VideoOutputTarget::FilePath { path } => (TARGET_MODE_FILE_PATH, path.clone(), String::new(), false),
            VideoOutputTarget::SafTree {
                tree_uri,
                is_removable_usb,
                ..
            } => (TARGET_MODE_SAF_TREE, String::new(), tree_uri.clone(), *is_removable_usb),
        };
        let bytes = call_platform(&self.runtime, |env, platform| {
            let recorder = video_recorder_object(env, platform)?;
            let jpath = env.new_string(&file_path)?;
            let jsaf = env.new_string(&saf_tree_uri)?;
            env.call_method(
                &recorder,
                jni_str!("availableSpaceBytes"),
                jni_sig!("(ILjava/lang/String;Ljava/lang/String;Z)J"),
                &[
                    JValue::Int(target_mode),
                    JValue::Object(&jpath),
                    JValue::Object(&jsaf),
                    JValue::Bool(saf_removable_usb),
                ],
            )?
            .j()
        })
        .map_err(|error| map_platform_call_error(error, true))?;
        Ok(u64::try_from(bytes).unwrap_or(0))
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        let encoder_operating_rate = self.runtime.config().encoder_operating_rate;
        let encoder_experiment = self.runtime.config().encoder_experiment;
        let req =
            prepare_video_recorder_request(spec, encoder_operating_rate)?.with_encoder_experiment(encoder_experiment);
        // Журнал подключения кодера: какие две частоты ему назначены (по ним владелец сверяет прогон A/B на телефоне).
        tracing::info!(
            target: "fasticamera::video_recorder",
            fps = req.fps,
            operating_rate_fps = req.operating_rate_fps,
            operating_rate = %encoder_operating_rate,
            max_b_frames = ?encoder_experiment.max_b_frames.requested_limit(),
            muxer_write = encoder_experiment.muxer_write.label(),
            "кодер видео: открытие сессии"
        );
        if matches!(
            req.audio_mode,
            AUDIO_MODE_EXTERNAL_MOV_LPCM | AUDIO_MODE_EXTERNAL_RUST_MP4_AAC
        ) {
            return AndroidMovRecorderSession::open(&self.runtime, &req, spec.target.clone());
        }
        let accounting = Arc::clone(self.runtime.accounting());
        let (session, window) = call_platform(&self.runtime, |env, platform| {
            let recorder = video_recorder_object(env, platform)?;
            let display_name = env.new_string(&req.display_name)?;
            let relative_path = env.new_string(&req.relative_path)?;
            let file_path = env.new_string(&req.file_path)?;
            let saf_tree = env.new_string(&req.saf_tree_uri)?;
            let container_mime = env.new_string(&req.container_mime_type)?;
            let codec_name = env.new_string(&req.codec_name)?;
            let session = env
                .call_method(
                    &recorder,
                    jni_str!("open"),
                    jni_sig!("(ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZIIIIIILjava/lang/String;ZIIIIIIIIIII)Ldev/fasticamera/ProductVideoSession;"),
                    &[
                        JValue::Int(req.target_mode),
                        JValue::Object(&display_name),
                        JValue::Object(&relative_path),
                        JValue::Object(&file_path),
                        JValue::Object(&saf_tree),
                        JValue::Object(&container_mime),
                        JValue::Bool(req.saf_is_removable_usb),
                        JValue::Int(req.width),
                        JValue::Int(req.height),
                        JValue::Int(req.fps),
                        JValue::Int(req.bitrate_bps),
                        JValue::Int(req.i_frame_interval_s),
                        JValue::Int(req.orientation_hint_degrees),
                        JValue::Object(&codec_name),
                        JValue::Bool(req.use_hevc),
                        JValue::Int(req.color_mode_code),
                        JValue::Int(req.hdr_peak_nits),
                        JValue::Int(req.audio_mode),
                        JValue::Int(req.audio_sample_rate),
                        JValue::Int(req.audio_channels),
                        JValue::Int(req.audio_bitrate_bps),
                        JValue::Int(req.initial_mute_ms),
                        // `packetJournalCode`: уровень журнала пакетов (0 выкл., 1 пакеты, 2 пакеты и времена). Стоит
                        // ПЕРЕД хвостом из трёх `Int` переключателей кодера: дескриптор JNI не отличает один `Int` от
                        // другого, и порядок хвоста (`maxBFrames`, `muxerWriteCode`, `operatingRateFps` последним)
                        // сторожит `scripts/tests/test_jni_signatures.py`.
                        JValue::Int(req.packet_journal_code),
                        JValue::Int(req.max_b_frames),
                        JValue::Int(req.muxer_write_code),
                        // Последний параметр `operatingRateFps`: рабочая частота кодера, уже посчитанная в Rust.
                        JValue::Int(req.operating_rate_fps),
                    ],
                )?
                .l()?;
            let prepared = (|| -> jni::errors::Result<_> {
                let global = CountedGlobal::new(env.new_global_ref(&session)?, Arc::clone(&accounting));
                let surface = env
                    .call_method(
                        &session,
                        jni_str!("inputSurface"),
                        jni_sig!("()Landroid/view/Surface;"),
                        &[],
                    )?
                    .l()?;
                Ok((global, NativeWindowRef::from_surface(env, &surface)))
            })();
            match prepared {
                Ok(ok) => Ok(ok),
                Err(error) => {
                    let original = match env.exception_catch() {
                        Err(caught) => caught,
                        Ok(()) => error,
                    };
                    if let Err(abort_err) = env.call_method(&session, jni_str!("abort"), jni_sig!("()V"), &[]) {
                        env.exception_clear();
                        tracing::error!(target: "fasticamera::video_recorder", %abort_err, "сессия видео не закрылась после сбоя open");
                    }
                    Err(original)
                }
            }
        })
        .map_err(|error| map_platform_call_error(error, true))?;

        let Some(window) = window else {
            let _guard = AndroidVideoRecorderSession {
                session: Some(Arc::new(session)),
                input_surface: None,
                paused: false,
            };
            return Err(VideoRecorderFailure::EncoderStartFailed {
                reason: "у входной поверхности видеокодера нет окна (ANativeWindow_fromSurface = null)".to_owned(),
            });
        };

        Ok(Box::new(AndroidVideoRecorderSession {
            session: Some(Arc::new(session)),
            input_surface: Some(NativeSurface::new(VIDEO_RECORDER_SURFACE_GENERATION, Box::new(window))),
            paused: false,
        }))
    }

    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        if self.runtime.attached_platform().is_none() {
            return CommandOutcome::NotAttached;
        }
        self.runtime
            .calls()
            .enqueue(PlatformCall::StartVideoForegroundService(mic_usage))
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        if self.runtime.attached_platform().is_none() {
            return CommandOutcome::NotAttached;
        }
        self.runtime.calls().enqueue(PlatformCall::StopVideoForegroundService)
    }
}

struct AndroidVideoRecorderSession {
    session: Option<Arc<CountedGlobal>>,
    input_surface: Option<NativeSurface>,
    paused: bool,
}

struct AndroidAudioPcmQueue {
    session: Arc<CountedGlobal>,
}

impl AudioPcmQueue for AndroidAudioPcmQueue {
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        queue_pcm_on_session(&self.session, pcm_i16_le, pts_us)
    }

    fn signal_eos(&self) {
        signal_eos_on_session(&self.session);
    }
}

fn queue_pcm_on_session(session: &CountedGlobal, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
    if pcm_i16_le.is_empty() {
        return Ok(());
    }
    let len = i32::try_from(pcm_i16_le.len()).unwrap_or(i32::MAX);
    let ok = call_jvm(|env| {
        let jbytes = env.byte_array_from_slice(pcm_i16_le)?;
        env.call_method(
            session.object(),
            jni_str!("queueAudioPcm"),
            jni_sig!("([BIJ)Z"),
            &[JValue::Object(&jbytes), JValue::Int(len), JValue::Long(pts_us)],
        )?
        .z()
    })
    .map_err(|err| map_platform_call_error(err, false))?;
    if !ok {
        return Err(VideoRecorderFailure::AudioInitFailed {
            reason: "кодер AAC не принял очередной аудиочанк".to_owned(),
        });
    }
    Ok(())
}

fn signal_eos_on_session(session: &CountedGlobal) {
    let _ = call_jvm(|env| {
        env.call_method(session.object(), jni_str!("signalAudioEos"), jni_sig!("()V"), &[])?;
        Ok(())
    });
}

impl VideoRecorderSession for AndroidVideoRecorderSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.input_surface.take()
    }

    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        let Some(session) = &self.session else {
            return Err(VideoRecorderFailure::Platform {
                reason: "сессия уже закрыта".to_owned(),
            });
        };
        let (is_paused, offset_us) = match update {
            VideoPauseUpdate::Paused => (true, 0),
            VideoPauseUpdate::Resumed { total_paused_offset_us } => (false, total_paused_offset_us),
        };
        call_jvm(|env| {
            env.call_method(
                session.object(),
                jni_str!("setPaused"),
                jni_sig!("(ZJ)V"),
                &[JValue::Bool(is_paused), JValue::Long(offset_us)],
            )?;
            Ok(())
        })
        .map_err(|error| map_platform_call_error(error, false))?;
        self.paused = is_paused;
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        let Some(session) = &self.session else {
            return VideoRecorderRuntimeState::Failed(VideoRecorderFailure::Platform {
                reason: "сессия уже закрыта".to_owned(),
            });
        };
        let poll = call_jvm(|env| {
            let failure_obj = env
                .call_method(
                    session.object(),
                    jni_str!("pollFailure"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if failure_obj.is_null() {
                return Ok(None);
            }
            let jstr = env.cast_local::<jni::objects::JString>(failure_obj)?;
            Ok(Some(jstr.try_to_string(env)?))
        });
        match poll {
            Ok(None) => {
                if self.paused {
                    VideoRecorderRuntimeState::Paused
                } else {
                    VideoRecorderRuntimeState::Running
                }
            }
            Ok(Some(message)) => VideoRecorderRuntimeState::Failed(classify_recorder_failure(&message, false)),
            Err(error) => VideoRecorderRuntimeState::Failed(map_platform_call_error(error, false)),
        }
    }

    fn finish(mut self: Box<Self>, timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        let Some(session) = self.session.take() else {
            return Err(VideoRecorderFailure::Platform {
                reason: "сессия видеозаписи уже закрыта".to_owned(),
            });
        };
        let timeout_ms = finish_timeout_millis(timeout);
        let json = call_jvm(|env| {
            let result = env
                .call_method(
                    session.object(),
                    jni_str!("finish"),
                    jni_sig!("(J)Ljava/lang/String;"),
                    &[JValue::Long(timeout_ms)],
                )?
                .l()?;
            if result.is_null() {
                return Ok(String::new());
            }
            env.cast_local::<jni::objects::JString>(result)?.try_to_string(env)
        })
        .map_err(|error| map_platform_call_error(error, false))?;
        parse_recorder_stats(&json)
    }

    fn queue_audio_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        let Some(session) = &self.session else {
            return Err(VideoRecorderFailure::Platform {
                reason: "сессия видеозаписи уже закрыта".to_owned(),
            });
        };
        queue_pcm_on_session(session, pcm_i16_le, pts_us)
    }

    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        self.session.as_ref().map(|session| {
            Arc::new(AndroidAudioPcmQueue {
                session: Arc::clone(session),
            }) as Arc<dyn AudioPcmQueue>
        })
    }

    fn signal_audio_eos(&self) {
        if let Some(session) = &self.session {
            signal_eos_on_session(session);
        }
    }

    fn bytes_written(&self) -> u64 {
        let Some(session) = &self.session else {
            return 0;
        };
        call_jvm(|env| {
            env.call_method(session.object(), jni_str!("bytesWritten"), jni_sig!("()J"), &[])?
                .j()
        })
        .ok()
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0)
    }

    fn abort(mut self: Box<Self>) {
        self.abort_inner();
    }
}

impl AndroidVideoRecorderSession {
    fn abort_inner(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if let Err(error) = call_jvm(|env| {
            env.call_method(session.object(), jni_str!("abort"), jni_sig!("()V"), &[])?;
            Ok(())
        }) {
            tracing::warn!(target: "fasticamera::video_recorder", ?error, "ошибка abort видеозаписи");
        }
    }
}

impl Drop for AndroidVideoRecorderSession {
    fn drop(&mut self) {
        if self.session.is_some() {
            tracing::warn!(target: "fasticamera::video_recorder", "сессия видеозаписи выброшена без finish/abort — аварийно закрываем");
            self.abort_inner();
        }
    }
}

fn map_platform_call_error(error: PlatformCallError, during_open: bool) -> VideoRecorderFailure {
    match error {
        PlatformCallError::NotAttached => VideoRecorderFailure::Platform {
            reason: "платформа не подключена".to_owned(),
        },
        PlatformCallError::Failed(reason) => classify_recorder_failure(&reason, during_open),
    }
}
