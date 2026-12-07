//! Фоновая обработка фото во время записи видео (`VD19` / A1).
//!
//! Читает кадр строго из живого `VideoFastIsp` на GPU (через [`VideoProbeCommand::CaptureVideoStill`]):
//! для `HEIF` без CPU-копирования через `EncoderInputTarget` в [`HeifSurfaceEncoder`],
//! для `JPEG` через неблокирующий `HostReadbackBuffer` + [`JpegCompressor`].
//! Завершает кодер и публикует файл в `MediaStore` на коротком рабочем потоке, не блокируя
//! поток рендера и поток маршрутизатора.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use render_loop::viewfinder::{VideoProbeCommand, VideoStillFormat, VideoStillKind, VideoStillRequest};
use shell_contract::still_media::{
    HeifEncodeSettings, HeifEncoderService, JpegCompressor, MediaStoreService, PendingMediaRequest,
};

use crate::viewfinder_control::{ControlDelivery, RenderControl};

const GPU_STILL_TIMEOUT: Duration = Duration::from_secs(5);
const HEIF_ENCODE_TIMEOUT: Duration = Duration::from_secs(5);
const VIDEO_STILL_JPEG_QUALITY: u8 = 92;

/// Набор платформенных сервисов сохранения фото во время записи видео.
#[derive(Clone)]
pub struct VideoStillPlatformServices {
    pub media_store: Arc<dyn MediaStoreService>,
    pub heif: Arc<dyn HeifEncoderService>,
    pub jpeg: Arc<dyn JpegCompressor>,
}

/// Выбор контейнера/кодека для фото во время видеозаписи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoStillFormatChoice {
    Heif,
    Jpeg,
}

/// Успешный итог фото во время видеозаписи, опубликованного в `MediaStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStillCaptureOutcome {
    pub kind: VideoStillKind,
    pub width: u32,
    pub height: u32,
    pub uri: String,
}

/// Ставит в поток рендера снятие фото из живого `VideoFastIsp` и на рабочем потоке публикует его в `MediaStore`.
pub fn start_video_still(
    services: &VideoStillPlatformServices,
    render: &Arc<dyn RenderControl>,
    choice: VideoStillFormatChoice,
    video_width: u32,
    video_height: u32,
    rotation_degrees: u32,
) -> Result<mpsc::Receiver<Result<VideoStillCaptureOutcome, String>>, String> {
    if video_width == 0 || video_height == 0 {
        return Err("нельзя снять видеофото с нулевым размером".to_owned());
    }
    let timestamp_ms = current_unix_millis();
    let (gpu_tx, gpu_rx) = mpsc::sync_channel(1);
    let (done_tx, done_rx) = mpsc::sync_channel(1);

    match choice {
        VideoStillFormatChoice::Heif => {
            let pending = services
                .media_store
                .create_pending(&PendingMediaRequest {
                    display_name: format!("IMG_{timestamp_ms}_VID.HEIC"),
                    mime_type: "image/heic".to_owned(),
                    relative_path: "DCIM/Camera".to_owned(),
                    date_taken_millis: timestamp_ms,
                })
                .map_err(|err| format!("черновик MediaStore для HEIF видеофото: {err}"))?;
            let mut encoder = match services.heif.open(
                pending.as_ref(),
                &HeifEncodeSettings {
                    width: video_width,
                    height: video_height,
                    rotation_degrees,
                    quality: VIDEO_STILL_JPEG_QUALITY,
                    exif_tiff: None,
                },
            ) {
                Ok(enc) => enc,
                Err(err) => {
                    pending.discard();
                    return Err(format!("открытие HEIF-кодера видеофото: {err}"));
                }
            };
            let Some(surface) = encoder.take_input_surface() else {
                encoder.abort();
                pending.discard();
                return Err("HEIF-кодер видеофото не выдал входную Surface".to_owned());
            };
            let delivery = render.video_probe(VideoProbeCommand::CaptureVideoStill(VideoStillRequest {
                format: VideoStillFormat::Heif { surface },
                responder: gpu_tx,
            }));
            if !matches!(delivery, ControlDelivery::Delivered) {
                encoder.abort();
                pending.discard();
                return Err(format!("команда HEIF видеофото не доставлена рендеру: {delivery:?}"));
            }
            thread::Builder::new()
                .name("fasticamera-vidstill-heif".to_owned())
                .spawn(move || {
                    let result = match gpu_rx.recv_timeout(GPU_STILL_TIMEOUT) {
                        Ok(Ok(captured)) => match encoder.finish(HEIF_ENCODE_TIMEOUT) {
                            Ok(()) => pending
                                .publish()
                                .map(|published| VideoStillCaptureOutcome {
                                    kind: captured.kind,
                                    width: captured.width,
                                    height: captured.height,
                                    uri: published.uri,
                                })
                                .map_err(|err| format!("публикация HEIF видеофото в MediaStore: {err}")),
                            Err(err) => {
                                pending.discard();
                                Err(format!("завершение HEIF-кодера видеофото: {err}"))
                            }
                        },
                        Ok(Err(err)) => {
                            encoder.abort();
                            pending.discard();
                            Err(err)
                        }
                        Err(err) => {
                            encoder.abort();
                            pending.discard();
                            Err(format!("таймаут GPU HEIF видеофото: {err}"))
                        }
                    };
                    let _ = done_tx.send(result);
                })
                .map_err(|err| format!("поток публикации HEIF видеофото: {err}"))?;
        }
        VideoStillFormatChoice::Jpeg => {
            let delivery = render.video_probe(VideoProbeCommand::CaptureVideoStill(VideoStillRequest {
                format: VideoStillFormat::Jpeg,
                responder: gpu_tx,
            }));
            if !matches!(delivery, ControlDelivery::Delivered) {
                return Err(format!("команда JPEG видеофото не доставлена рендеру: {delivery:?}"));
            }
            let store = Arc::clone(&services.media_store);
            let jpeg = Arc::clone(&services.jpeg);
            thread::Builder::new()
                .name("fasticamera-vidstill-jpeg".to_owned())
                .spawn(move || {
                    let result = (|| -> Result<VideoStillCaptureOutcome, String> {
                        let captured = gpu_rx
                            .recv_timeout(GPU_STILL_TIMEOUT)
                            .map_err(|err| format!("таймаут GPU JPEG видеофото: {err}"))??;
                        let bytes = jpeg
                            .compress(
                                &captured.rgba_bytes,
                                captured.width,
                                captured.height,
                                VIDEO_STILL_JPEG_QUALITY,
                            )
                            .map_err(|err| format!("сжатие JPEG видеофото: {err}"))?;
                        let mut pending = store
                            .create_pending(&PendingMediaRequest {
                                display_name: format!("IMG_{timestamp_ms}_VID.jpg"),
                                mime_type: "image/jpeg".to_owned(),
                                relative_path: "DCIM/Camera".to_owned(),
                                date_taken_millis: timestamp_ms,
                            })
                            .map_err(|err| format!("черновик MediaStore для JPEG видеофото: {err}"))?;
                        if let Err(err) = pending.write_all(&bytes) {
                            pending.discard();
                            return Err(format!("запись JPEG видеофото: {err}"));
                        }
                        let published = pending
                            .publish()
                            .map_err(|err| format!("публикация JPEG видеофото: {err}"))?;
                        Ok(VideoStillCaptureOutcome {
                            kind: captured.kind,
                            width: captured.width,
                            height: captured.height,
                            uri: published.uri,
                        })
                    })();
                    let _ = done_tx.send(result);
                })
                .map_err(|err| format!("поток сжатия JPEG видеофото: {err}"))?;
        }
    }

    Ok(done_rx)
}

fn current_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
