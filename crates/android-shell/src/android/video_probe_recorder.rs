//! Платформенный рекордер видеопробы 06a: JNI-обёртка над Kotlin `VideoProbeRecorder`.

use std::sync::Arc;
use std::time::Duration;

use jni::objects::JValue;
use jni::{jni_sig, jni_str};
use shell_contract::commands::CommandOutcome;
use shell_contract::surface::{NativeSurface, SurfaceGeneration};
use shell_contract::video_probe::{
    VideoProbeFailure, VideoProbeRecorderService, VideoProbeRuntimeState, VideoProbeSession, VideoProbeSpec,
    VideoProbeTrackStats,
};

use super::native_window::NativeWindowRef;
use super::platform_calls::PlatformCall;
use super::runtime::{CountedGlobal, ShellRuntime};
use super::services::AndroidShellServices;
use super::still_jni::{call_jvm, call_platform, video_probe_recorder_object};
use crate::platform_call_error::PlatformCallError;
use crate::video_probe_wire::{
    classify_probe_failure, finish_timeout_millis, parse_track_stats, prepare_video_probe_request,
};

/// Поколение входной поверхности видеокодера (как у кодера снимка — отдельно от экрана).
const VIDEO_PROBE_SURFACE_GENERATION: SurfaceGeneration = SurfaceGeneration::new(0);

/// Фабрика сессий видеопробы на телефоне.
pub struct AndroidVideoProbeRecorderService {
    runtime: Arc<ShellRuntime>,
}

impl AndroidVideoProbeRecorderService {
    pub fn new(services: &AndroidShellServices) -> Self {
        Self {
            runtime: Arc::clone(services.runtime()),
        }
    }
}

impl VideoProbeRecorderService for AndroidVideoProbeRecorderService {
    fn has_audio_permission(&self) -> bool {
        let outcome = call_platform(&self.runtime, |env, platform| {
            let recorder = video_probe_recorder_object(env, platform)?;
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

    fn open(&self, spec: &VideoProbeSpec) -> Result<Box<dyn VideoProbeSession>, VideoProbeFailure> {
        let encoder_operating_rate = self.runtime.config().encoder_operating_rate;
        let req = prepare_video_probe_request(spec, encoder_operating_rate)?;
        // Журнал подключения кодера пробы: две назначенные ему частоты (для сверки прогона A/B на телефоне).
        tracing::info!(
            target: "fasticamera::video_probe",
            fps = req.fps,
            operating_rate_fps = req.operating_rate_fps,
            operating_rate = %encoder_operating_rate,
            "кодер пробы: открытие сессии"
        );
        let accounting = Arc::clone(self.runtime.accounting());
        let (session, window) = call_platform(&self.runtime, |env, platform| {
            let recorder = video_probe_recorder_object(env, platform)?;
            let output_path = env.new_string(&req.output_path)?;
            let codec_name = env.new_string(&req.codec_name)?;
            let session = env
                .call_method(
                    &recorder,
                    jni_str!("open"),
                    jni_sig!("(Ljava/lang/String;IIIIIILjava/lang/String;ZZIIII)Ldev/fasticamera/VideoProbeSession;"),
                    &[
                        JValue::Object(&output_path),
                        JValue::Int(req.width),
                        JValue::Int(req.height),
                        JValue::Int(req.fps),
                        JValue::Int(req.bitrate_bps),
                        JValue::Int(req.i_frame_interval_s),
                        JValue::Int(req.orientation_hint_degrees),
                        JValue::Object(&codec_name),
                        JValue::Bool(req.ten_bit_hlg),
                        JValue::Bool(req.audio_enabled),
                        JValue::Int(req.audio_sample_rate),
                        JValue::Int(req.audio_channels),
                        JValue::Int(req.audio_bitrate_bps),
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
                        tracing::error!(target: "fasticamera::video_probe", %abort_err, "сессия видеопробы не закрылась после сбоя open");
                    }
                    Err(original)
                }
            }
        })
        .map_err(|error| map_platform_call_error(error, true))?;

        let Some(window) = window else {
            // Сессия будет закрыта через Drop.
            let _guard = AndroidVideoProbeSession {
                session: Some(session),
                input_surface: None,
            };
            return Err(VideoProbeFailure::EncoderStartFailed {
                reason: "у входной поверхности видеокодера нет окна (ANativeWindow_fromSurface = null)".to_owned(),
            });
        };

        Ok(Box::new(AndroidVideoProbeSession {
            session: Some(session),
            input_surface: Some(NativeSurface::new(VIDEO_PROBE_SURFACE_GENERATION, Box::new(window))),
        }))
    }
}

/// Открытая сессия видеопробы.
struct AndroidVideoProbeSession {
    session: Option<CountedGlobal>,
    input_surface: Option<NativeSurface>,
}

impl VideoProbeSession for AndroidVideoProbeSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.input_surface.take()
    }

    fn poll_state(&self) -> VideoProbeRuntimeState {
        let Some(session) = &self.session else {
            return VideoProbeRuntimeState::Failed(VideoProbeFailure::Platform {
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
            Ok(None) => VideoProbeRuntimeState::Running,
            Ok(Some(message)) => VideoProbeRuntimeState::Failed(classify_probe_failure(&message, false)),
            Err(error) => VideoProbeRuntimeState::Failed(map_platform_call_error(error, false)),
        }
    }

    fn finish(mut self: Box<Self>, timeout: Duration) -> Result<VideoProbeTrackStats, VideoProbeFailure> {
        let Some(session) = self.session.take() else {
            return Err(VideoProbeFailure::Platform {
                reason: "сессия видеопробы уже закрыта".to_owned(),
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
        parse_track_stats(&json)
    }

    fn abort(mut self: Box<Self>) {
        self.abort_inner();
    }
}

impl AndroidVideoProbeSession {
    fn abort_inner(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if let Err(error) = call_jvm(|env| {
            env.call_method(session.object(), jni_str!("abort"), jni_sig!("()V"), &[])?;
            Ok(())
        }) {
            tracing::warn!(target: "fasticamera::video_probe", ?error, "ошибка abort видеопробы");
        }
    }
}

impl Drop for AndroidVideoProbeSession {
    fn drop(&mut self) {
        if self.session.is_some() {
            tracing::warn!(target: "fasticamera::video_probe", "сессия видеопробы выброшена без finish/abort — аварийно закрываем");
            self.abort_inner();
        }
    }
}

fn map_platform_call_error(error: PlatformCallError, during_open: bool) -> VideoProbeFailure {
    match error {
        PlatformCallError::NotAttached => VideoProbeFailure::Platform {
            reason: "платформа не подключена".to_owned(),
        },
        PlatformCallError::Failed(reason) => classify_probe_failure(&reason, during_open),
    }
}
