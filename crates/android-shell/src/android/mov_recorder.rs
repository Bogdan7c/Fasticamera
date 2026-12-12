//! JNI-обёртка над [`MovVideoEncoderSession`] для записи видеопотока в `.mov`-муксер Rust.

use std::fs::File;
use std::os::fd::FromRawFd;
use std::sync::Arc;
use std::time::Duration;

use jni::objects::JValue;
use jni::{jni_sig, jni_str};
use shell_contract::surface::{NativeSurface, SurfaceGeneration};
use shell_contract::video_recorder::{
    AudioEncodedPacket, AudioPacketPoll, AudioPcmQueue, VideoEncodedPacket, VideoOutputTarget, VideoPacketPoll,
    VideoPauseUpdate, VideoRecorderFailure, VideoRecorderRuntimeState, VideoRecorderSession, VideoRecorderStats,
};

use super::native_window::NativeWindowRef;
use super::runtime::{CountedGlobal, ShellRuntime};
use super::still_jni::{call_jvm, call_platform, video_recorder_object};
use crate::platform_call_error::PlatformCallError;
use crate::video_recorder_wire::{VideoRecorderJniRequest, classify_recorder_failure};

const MOV_SURFACE_GENERATION: SurfaceGeneration = SurfaceGeneration::new(0);

pub(super) struct AndroidMovRecorderSession {
    session: Option<Arc<CountedGlobal>>,
    input_surface: Option<NativeSurface>,
    output_file: Option<File>,
    paused: bool,
    target: VideoOutputTarget,
}

struct MovAudioPcmQueue {
    session: Arc<CountedGlobal>,
}

impl AudioPcmQueue for MovAudioPcmQueue {
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        queue_mov_pcm(&self.session, pcm_i16_le, pts_us)
    }

    fn signal_eos(&self) {
        signal_mov_audio_eos(&self.session);
    }
}

fn queue_mov_pcm(session: &CountedGlobal, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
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
    .map_err(|err| map_mov_error(err, false))?;
    if !ok {
        return Err(VideoRecorderFailure::AudioInitFailed {
            reason: "кодер AAC для Rust-муксера не принял аудиочанк".to_owned(),
        });
    }
    Ok(())
}

fn signal_mov_audio_eos(session: &CountedGlobal) {
    let _ = call_jvm(|env| {
        env.call_method(session.object(), jni_str!("signalAudioEos"), jni_sig!("()V"), &[])?;
        Ok(())
    });
}

impl AndroidMovRecorderSession {
    pub fn open(
        runtime: &Arc<ShellRuntime>,
        req: &VideoRecorderJniRequest,
        target: VideoOutputTarget,
    ) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        let accounting = Arc::clone(runtime.accounting());
        let (session, window, raw_fd) = call_platform(runtime, |env, platform| {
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
                    jni_str!("openMov"),
                    jni_sig!("(ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZIIIIILjava/lang/String;ZIIZIIIIIII)Ldev/fasticamera/MovVideoEncoderSession;"),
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
                        JValue::Object(&codec_name),
                        JValue::Bool(req.use_hevc),
                        JValue::Int(req.color_mode_code),
                        JValue::Int(req.hdr_peak_nits),
                        JValue::Bool(req.enable_rust_aac),
                        JValue::Int(req.audio_sample_rate),
                        JValue::Int(req.audio_channels),
                        JValue::Int(req.audio_bitrate_bps),
                        // Журнал пакетов: уровень (0/1/2) и чьи это пакеты (`rust_mov`/`rust_mp4`). Оба — ПЕРЕД хвостом
                        // `maxBFrames`, `operatingRateFps` (порядок сторожит `scripts/tests/test_jni_signatures.py`).
                        JValue::Int(req.packet_journal_code),
                        JValue::Int(req.journal_backend_code),
                        // Путь `.mov` уже развязан очередью и потоком Rust: из переключателей кодера ему нужны B-кадры.
                        JValue::Int(req.max_b_frames),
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
                let raw_fd = env
                    .call_method(&session, jni_str!("takeOutputFd"), jni_sig!("()I"), &[])?
                    .i()?;
                Ok((global, NativeWindowRef::from_surface(env, &surface), raw_fd))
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
                        tracing::error!(target: "fasticamera::video_recorder", %abort_err, "сессия .mov не закрылась после сбоя");
                    }
                    Err(original)
                }
            }
        })
        .map_err(|err| map_mov_error(err, true))?;

        let output_file = if raw_fd >= 0 {
            // SAFETY: raw_fd получен через ParcelFileDescriptor.detachFd(), владение полностью у Rust.
            Some(unsafe { File::from_raw_fd(raw_fd) })
        } else {
            None
        };
        let session = Arc::new(session);
        let Some(window) = window else {
            let _guard = Self {
                session: Some(session),
                input_surface: None,
                output_file,
                paused: false,
                target,
            };
            return Err(VideoRecorderFailure::EncoderStartFailed {
                reason: "у входной поверхности .mov-кодера нет ANativeWindow".to_owned(),
            });
        };

        Ok(Box::new(Self {
            session: Some(session),
            input_surface: Some(NativeSurface::new(MOV_SURFACE_GENERATION, Box::new(window))),
            output_file,
            paused: false,
            target,
        }))
    }

    fn abort_inner(&mut self) {
        self.output_file.take();
        let Some(session) = self.session.take() else {
            return;
        };
        if let Err(error) = call_jvm(|env| {
            env.call_method(session.object(), jni_str!("abort"), jni_sig!("()V"), &[])?;
            Ok(())
        }) {
            tracing::warn!(target: "fasticamera::video_recorder", ?error, "ошибка abort .mov-сессии");
        }
    }
}

impl VideoRecorderSession for AndroidMovRecorderSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.input_surface.take()
    }

    fn take_mov_output_file(&mut self) -> Option<File> {
        self.output_file.take()
    }

    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        self.paused = matches!(update, VideoPauseUpdate::Paused);
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        let Some(session) = &self.session else {
            return VideoRecorderRuntimeState::Failed(VideoRecorderFailure::Platform {
                reason: ".mov-сессия уже закрыта".to_owned(),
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
            Ok(Some(msg)) => VideoRecorderRuntimeState::Failed(classify_recorder_failure(&msg, false)),
            Err(err) => VideoRecorderRuntimeState::Failed(map_mov_error(err, false)),
        }
    }

    fn poll_video_packet(&self, timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        let Some(session) = &self.session else {
            return Err(VideoRecorderFailure::Platform {
                reason: ".mov-сессия уже закрыта".to_owned(),
            });
        };
        let timeout_ms = i64::try_from(timeout.as_millis()).unwrap_or(100);
        call_jvm(|env| {
            let pkt = env
                .call_method(
                    session.object(),
                    jni_str!("pollPacket"),
                    jni_sig!("(J)Ldev/fasticamera/MovVideoPacket;"),
                    &[JValue::Long(timeout_ms)],
                )?
                .l()?;
            if pkt.is_null() {
                return Ok(VideoPacketPoll::Empty);
            }
            let is_eos = env
                .call_method(&pkt, jni_str!("isEosPacket"), jni_sig!("()Z"), &[])?
                .z()?;
            if is_eos {
                return Ok(VideoPacketPoll::EndOfStream);
            }
            let is_config = env
                .call_method(&pkt, jni_str!("isConfigPacket"), jni_sig!("()Z"), &[])?
                .z()?;
            let is_keyframe = env
                .call_method(&pkt, jni_str!("isKeyframePacket"), jni_sig!("()Z"), &[])?
                .z()?;
            let pts_us = env.call_method(&pkt, jni_str!("ptsUs"), jni_sig!("()J"), &[])?.j()?;
            let payload_obj = env
                .call_method(&pkt, jni_str!("payloadBytes"), jni_sig!("()[B"), &[])?
                .l()?;
            let jarr = env.cast_local::<jni::objects::JByteArray>(payload_obj)?;
            let len = jarr.len(env)?;
            let mut payload = vec![0_u8; len];
            if len > 0 {
                // SAFETY: i8 и u8 идентичны по размеру и выравниванию.
                let signed: &mut [i8] = unsafe { std::slice::from_raw_parts_mut(payload.as_mut_ptr().cast(), len) };
                jarr.get_region(env, 0, signed)?;
            }
            Ok(VideoPacketPoll::Packet(VideoEncodedPacket {
                is_config,
                is_keyframe,
                pts_us,
                payload,
            }))
        })
        .map_err(|err| map_mov_error(err, false))
    }

    fn poll_audio_packet(&self, timeout: Duration) -> Result<AudioPacketPoll, VideoRecorderFailure> {
        let Some(session) = &self.session else {
            return Err(VideoRecorderFailure::Platform {
                reason: "сессия Rust-муксера уже закрыта".to_owned(),
            });
        };
        let timeout_ms = i64::try_from(timeout.as_millis()).unwrap_or(100);
        call_jvm(|env| {
            let pkt = env
                .call_method(
                    session.object(),
                    jni_str!("pollAudioPacket"),
                    jni_sig!("(J)Ldev/fasticamera/MovAudioPacket;"),
                    &[JValue::Long(timeout_ms)],
                )?
                .l()?;
            if pkt.is_null() {
                return Ok(AudioPacketPoll::Empty);
            }
            let is_eos = env
                .call_method(&pkt, jni_str!("isEosPacket"), jni_sig!("()Z"), &[])?
                .z()?;
            if is_eos {
                return Ok(AudioPacketPoll::EndOfStream);
            }
            let is_config = env
                .call_method(&pkt, jni_str!("isConfigPacket"), jni_sig!("()Z"), &[])?
                .z()?;
            let pts_us = env.call_method(&pkt, jni_str!("ptsUs"), jni_sig!("()J"), &[])?.j()?;
            let sample_count = env
                .call_method(&pkt, jni_str!("sampleCount"), jni_sig!("()I"), &[])?
                .i()?;
            let payload_obj = env
                .call_method(&pkt, jni_str!("payloadBytes"), jni_sig!("()[B"), &[])?
                .l()?;
            let jarr = env.cast_local::<jni::objects::JByteArray>(payload_obj)?;
            let len = jarr.len(env)?;
            let mut payload = vec![0_u8; len];
            if len > 0 {
                // SAFETY: i8 и u8 идентичны по размеру и выравниванию.
                let signed: &mut [i8] = unsafe { std::slice::from_raw_parts_mut(payload.as_mut_ptr().cast(), len) };
                jarr.get_region(env, 0, signed)?;
            }
            Ok(AudioPacketPoll::Packet(AudioEncodedPacket {
                is_config,
                pts_us,
                sample_count: u32::try_from(sample_count).unwrap_or(1024),
                payload,
            }))
        })
        .map_err(|err| map_mov_error(err, false))
    }

    fn queue_audio_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure> {
        let Some(session) = &self.session else {
            return Err(VideoRecorderFailure::Platform {
                reason: "сессия Rust-муксера уже закрыта".to_owned(),
            });
        };
        queue_mov_pcm(session, pcm_i16_le, pts_us)
    }

    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        self.session.as_ref().map(|session| {
            Arc::new(MovAudioPcmQueue {
                session: Arc::clone(session),
            }) as Arc<dyn AudioPcmQueue>
        })
    }

    fn signal_audio_eos(&self) {
        if let Some(session) = &self.session {
            signal_mov_audio_eos(session);
        }
    }

    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        let Some(session) = &self.session else {
            return Ok(());
        };
        call_jvm(|env| {
            env.call_method(
                session.object(),
                jni_str!("signalEndOfInputStream"),
                jni_sig!("()V"),
                &[],
            )?;
            Ok(())
        })
        .map_err(|err| map_mov_error(err, false))
    }

    fn publish_mov_draft(&mut self, final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        let Some(session) = self.session.take() else {
            return Ok(None);
        };
        let size_i64 = i64::try_from(final_size_bytes).unwrap_or(i64::MAX);
        call_jvm(|env| {
            let res = env
                .call_method(
                    session.object(),
                    jni_str!("finishDraft"),
                    jni_sig!("(J)Ljava/lang/String;"),
                    &[JValue::Long(size_i64)],
                )?
                .l()?;
            if res.is_null() {
                return Ok(None);
            }
            let uri = env.cast_local::<jni::objects::JString>(res)?.try_to_string(env)?;
            Ok(Some(uri))
        })
        .map_err(|err| map_mov_error(err, false))
    }

    fn finish(mut self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        let uri = self.publish_mov_draft(0)?;
        Ok(VideoRecorderStats {
            media_uri: uri,
            file_path: match &self.target {
                VideoOutputTarget::FilePath { path } => Some(path.clone()),
                VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => None,
            },
            ..VideoRecorderStats::default()
        })
    }

    fn abort(mut self: Box<Self>) {
        self.abort_inner();
    }
}

impl Drop for AndroidMovRecorderSession {
    fn drop(&mut self) {
        if self.session.is_some() {
            self.abort_inner();
        }
    }
}

fn map_mov_error(error: PlatformCallError, during_open: bool) -> VideoRecorderFailure {
    match error {
        PlatformCallError::NotAttached => VideoRecorderFailure::Platform {
            reason: "платформа не подключена".to_owned(),
        },
        PlatformCallError::Failed(reason) => classify_recorder_failure(&reason, during_open),
    }
}
