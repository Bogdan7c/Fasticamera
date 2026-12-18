//! Общий стенд RADV-тестов `Dual-Cam`: подставной кодер с журналом компоновок PiP, импортёр синтетических RAW
//! двух камер разного цвета и подача кадра с результатом съёмки в поток.

#![allow(dead_code, reason = "общий модуль тестов: каждый тест берёт своё подмножество")]

pub mod pair_stand;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
};
use raw_frame_stream::{OfferedFrame, RawFrameLease, RawFrameStream, StreamEpoch};
use render_loop::viewfinder::VideoProbeTargetExtent;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, VideoProbeSinkBackend};
use shell_contract::sync_fence::GpuWaitFence;

use super::viewfinder_rig::{BLACK_LEVEL, CellValues, FakeFrame, Returned, bggr_sample, capture_hints};

/// Сколько раз повторять ложный `NOT_READY` тестового WSI.
const WSI_SPURIOUS_RETRIES: usize = 20;

#[derive(Debug, Clone)]
pub struct RecordedEncoderPip {
    pub base_blur_px: f32,
    pub pip_blur_px: f32,
    pub pip_card: PipCardStyle,
    pub pip_window: SourceWindow,
    pub base: PipLayerSource,
    pub pip: PipLayerSource,
}

/// Карточка PiP, нарисованная поверх кадра прямой записи (основной кадр в этой картинке записал ISP, не приёмник).
#[derive(Debug, Clone)]
pub struct RecordedEncoderCard {
    pub pip_blur_px: f32,
    pub pip_card: PipCardStyle,
    pub pip: PipLayerSource,
}

#[derive(Debug, Default)]
pub struct DualCamSinkLog {
    /// Кадры с карточкой поверх прямой записи: метка кадра файла и карточка, в порядке показа.
    pub direct_cards: Vec<(i64, RecordedEncoderCard)>,
    /// Скомпонованные кадры PiP в порядке показа кодеру.
    pub frames: Vec<RecordedEncoderPip>,
    /// Последний скомпонованный кадр PiP.
    pub last_pip: Option<RecordedEncoderPip>,
    /// Метки всех показанных кодеру кадров (и PiP, и одной камеры), нс.
    pub presented_pts_ns: Vec<i64>,
}

pub struct DualCamHeadlessSink {
    real: Option<VideoEncoderSurfaceTarget>,
    extent: VideoProbeTargetExtent,
    /// Записанные, но ещё не показанные компоновки PiP (FIFO: у шага видео их может быть две).
    pending: std::collections::VecDeque<RecordedEncoderPip>,
    log: Arc<Mutex<DualCamSinkLog>>,
    /// Умеет ли приёмник отдавать картинки под прямую запись ISP (по умолчанию нет: кадры идут проходом переноса).
    direct: bool,
    /// Карточка поверх прямой записи не рисуется: приёмник отвечает ошибкой (проверка сбоя кодера).
    fail_card: bool,
    /// Карточки, записанные поверх прямой записи, но ещё не показанные: по индексу картинки swapchain.
    pending_cards: std::collections::HashMap<u32, RecordedEncoderCard>,
}

impl DualCamHeadlessSink {
    pub fn new(
        context: &GpuContext,
        frame_slots: usize,
        extent: VideoProbeTargetExtent,
        log: Arc<Mutex<DualCamSinkLog>>,
    ) -> Self {
        let real = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: extent.width,
                height: extent.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            frame_slots,
        )
        .expect("headless encoder attach");
        Self {
            real: Some(real),
            extent,
            pending: std::collections::VecDeque::new(),
            log,
            direct: false,
            fail_card: false,
            pending_cards: std::collections::HashMap::new(),
        }
    }

    /// Рисование карточки поверх прямой записи падает с ошибкой (сбой кодера должен быть замечен и учтён).
    pub fn with_failing_card(mut self) -> Self {
        self.fail_card = true;
        self
    }

    /// Приёмник отдаёт картинки под прямую запись (если поверхность позволяет): путь `Dual-Cam` без копии кадра.
    pub fn with_direct_write(mut self) -> Self {
        self.direct = true;
        self
    }
}

impl VideoProbeSinkBackend for DualCamHeadlessSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.extent
    }

    fn display_timing_supported(&self) -> bool {
        self.real.as_ref().is_some_and(|t| t.info().display_timing_supported)
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        // Headless WSI Mesa отвечает ложным `NOT_READY` на каждый 32-й acquire (см. `video_path_rig`): повторяем,
        // чтобы в тестах пар каждый кадр доходил до кодера, а `Busy` был только сценарным.
        let target = self.real.as_mut().expect("target");
        for _ in 0..WSI_SPURIOUS_RETRIES {
            match target.acquire_nonblocking(frame_slot)? {
                VideoEncoderAcquire::Busy => std::thread::sleep(std::time::Duration::from_millis(1)),
                ready => return Ok(ready),
            }
        }
        target.acquire_nonblocking(frame_slot)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.real
            .as_mut()
            .expect("target")
            .record_compose(command_buffer, acquired, source, source_window)
    }

    fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        self.pending.push_back(RecordedEncoderPip {
            base_blur_px: base.blur_radius_px,
            pip_blur_px: pip.blur_radius_px,
            pip_card,
            pip_window: pip.window,
            base,
            pip,
        });
        self.real
            .as_mut()
            .expect("target")
            .record_compose_pip(command_buffer, acquired, base, pip, pip_card)
    }

    fn supports_direct_write(&self) -> bool {
        self.direct
            && self
                .real
                .as_ref()
                .is_some_and(|target| target.info().surface.direct_write.is_available())
    }

    fn direct_write_image(
        &mut self,
        acquired: AcquiredEncoderImage,
    ) -> Result<gpu_vulkan::video_encoder_target::EncoderDirectImage, GpuError> {
        self.real.as_mut().expect("target").direct_write_image(acquired)
    }

    fn record_pip_card_over(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        if self.fail_card {
            return Err(GpuError::InvalidState {
                what: "тестовый приёмник не рисует карточку".to_owned(),
            });
        }
        self.pending_cards.insert(
            acquired.image_index,
            RecordedEncoderCard {
                pip_blur_px: pip.blur_radius_px,
                pip_card,
                pip,
            },
        );
        self.real
            .as_mut()
            .expect("target")
            .record_pip_card_over(command_buffer, acquired, pip, pip_card)
    }

    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        self.real.as_mut().expect("target").collect_slot(frame_slot)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let res = self
            .real
            .as_mut()
            .expect("target")
            .queue_present(acquired, present_id, sensor_timestamp_ns);
        if res.is_ok() {
            let mut log = self.log.lock().expect("log");
            log.presented_pts_ns.push(sensor_timestamp_ns);
            if let Some(card) = self.pending_cards.remove(&acquired.image_index) {
                log.direct_cards.push((sensor_timestamp_ns, card));
            }
            if let Some(rec) = self.pending.pop_front() {
                log.last_pip = Some(rec.clone());
                log.frames.push(rec);
            }
        }
        res
    }

    fn mark_acquire_tainted(&mut self) {
        self.pending.clear();
        self.pending_cards.clear();
        if let Some(real) = self.real.as_mut() {
            real.mark_acquire_tainted();
        }
    }

    fn detach(mut self: Box<Self>) -> Result<(), String> {
        if let Some(real) = self.real.take() {
            real.detach().map(|_| ()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Импортёр синтетических RAW с разными цветами для тыльной (`cam2`: зелёная) и
/// фронтальной (`cam1`: левая половина прямого кадра ярко-красная, правая — ярко-синяя) камер.
pub struct DualCamColorImporter {
    context: GpuContext,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl DualCamColorImporter {
    pub fn new(context: GpuContext) -> Self {
        Self {
            context,
            entries: HashMap::new(),
            counters: ImportCacheCounters::default(),
        }
    }
}

impl CameraFrameImporter for DualCamColorImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let passport = lease.passport();
        let key = passport.sensor_timestamp.as_nanos() ^ if passport.stream.camera.as_str() == "1" { 1 } else { 0 };
        if let Some((source, last_use)) = self.entries.get_mut(&key) {
            *last_use = submission.0;
            self.counters.hits += 1;
            return Ok(source.source());
        }
        self.counters.misses += 1;
        let size = passport.stream.valid_area.size;
        let is_front = passport.stream.camera.as_str() == "1";
        let front_phase = (passport.sequence.0 % 2) == 1;
        let texels: Vec<u16> = (0..size.height)
            .flat_map(|y| {
                (0..size.width).map(move |x| {
                    let cell = if !is_front {
                        // Задняя камера: насыщенный зелёный.
                        CellValues {
                            red: 120,
                            green: 740,
                            blue: 120,
                        }
                    } else {
                        // Фронтальная камера (`Degrees270`): в прямом портрете горизонталь — ось `Y` буфера!
                        // Половина `y < h/2` (в буфере) != `y >= h/2` => после 270° левая/правая стороны
                        // заметно отличаются по R и B, чтобы проверять зеркалирование по реальным пикселям.
                        let half_b = y >= size.height / 2;
                        if half_b {
                            CellValues {
                                red: if front_phase { 120 } else { 820 },
                                green: 180,
                                blue: if front_phase { 820 } else { 120 },
                            }
                        } else {
                            CellValues {
                                red: if front_phase { 820 } else { 140 },
                                green: if front_phase { 180 } else { 740 },
                                blue: if front_phase { 120 } else { 140 },
                            }
                        }
                    };
                    bggr_sample(cell, x, y).max(BLACK_LEVEL)
                })
            })
            .collect();
        let source = SyntheticRaw16::new(&self.context, size.width, size.height, &texels)?;
        let mosaic = source.source();
        self.entries.insert(key, (source, submission.0));
        Ok(mosaic)
    }

    fn retire_completed(&mut self, completed: SubmissionSerial) {
        self.entries.retain(|_, (_, last_use)| *last_use > completed.0);
    }

    fn release_all_imports_gpu_idle(&mut self) {
        self.entries.clear();
    }

    fn imports_alive(&self) -> usize {
        self.entries.len()
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

pub fn offer_dual(stream: &RawFrameStream, epoch: StreamEpoch, ts_ns: i64, seq: i64, ret: &Arc<Returned>) {
    offer_dual_with_hints(stream, epoch, ts_ns, seq, ret, capture_hints());
}

/// Как [`offer_dual`], но с заданными подсказками HAL (усиления баланса белого и т. п.) в ответе камеры.
pub fn offer_dual_with_hints(
    stream: &RawFrameStream,
    epoch: StreamEpoch,
    ts_ns: i64,
    seq: i64,
    ret: &Arc<Returned>,
    hints: camera_contract::frame_passport::CaptureColorHints,
) {
    let prod = stream.producer();
    let now = std::time::Instant::now();
    prod.offer_frame(
        epoch,
        OfferedFrame {
            sensor_timestamp: camera_contract::capture_result::SensorTimestamp::from_nanos(ts_ns),
            acquire_fence: GpuWaitFence::already_signaled(),
            frame: Box::new(FakeFrame::new(ts_ns, Arc::clone(ret))),
        },
        now,
    );
    prod.offer_capture_result(
        epoch,
        camera_contract::frame_passport::FrameCaptureDetails {
            result: camera_contract::capture_result::CaptureResultMeta {
                frame_number: camera_contract::capture_result::FrameNumber(seq),
                sensor_timestamp: Some(camera_contract::capture_result::SensorTimestamp::from_nanos(ts_ns)),
                exposure_time: Some(std::time::Duration::from_millis(10)),
                sensitivity_iso: Some(400),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(std::time::Duration::from_millis(5)),
                three_a: camera_contract::three_a::ThreeAResultState::unreported(
                    camera_contract::three_a::RequestOrigin::Repeating,
                ),
            },
            color: hints,
        },
        now,
    );
}
