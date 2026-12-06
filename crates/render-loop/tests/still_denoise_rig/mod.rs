//! Общий стенд сквозных GPU-тестов шумодава снимков (`vulkan_still_denoise.rs`, сессия 10 `denoise`):
//! настоящий `VulkanDisplayBackend` на RADV с полной validation, кольцом снимков (`snapshot_ring`),
//! гироскопом 400 Гц, таблицей шума, профилем движения и генератором зашумлённых кадров RAW16.

#![allow(
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "вспомогательный модуль GPU-тестов: падение == провал теста"
)]

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camera_contract::auto_exposure::{ExposureDirective, ExposureProposalChannel};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::fixtures::camera_id;
use camera_contract::flash::{FlashModeEcho, FlashResult, FlashShotId, FlashState};
use camera_contract::frame_passport::{FrameCaptureDetails, StreamPassport};
use camera_contract::geometry::PixelSize;
use camera_contract::ids::{LensFacing, LensRole};
use camera_contract::lens_calibration::{OpticalAxis, UncalibratedReason};
use camera_contract::three_a::{DirectiveSlot, RequestOrigin, ThreeAResultState};
use camera_contract::viewfinder_crop::{CropAspect, ZoomFactor};
use camera_contract::zoom::{
    LensGroup, LensZoomPoint, PreviewMirror, ZoomCatalog, ZoomFraming, ZoomRange, ZoomRatio, ZoomStop, ZoomStopKind,
};
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::sync::GpuWaitFence;
use isp_vulkan::photo::{PhotoConfig, RawCapturer};
use raw_frame_stream::{OfferedFrame, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::{DisplayBackend, PastPresentation};
use render_loop::config::{
    DisplayColorConfig, RenderLoopConfig, StillDevelopConfig, ViewfinderConfig, ViewfinderDenoiseAlignment,
    ViewfinderDenoiseConfig, ViewfinderDenoiseMode,
};
use render_loop::still::{StillBegin, StillCommand, StillCommandOutcome, StillEventSink};
use render_loop::viewfinder::AutoExposureLinks;
use render_loop::vulkan_backend::VulkanDisplayBackend;
use shell_contract::clock::MonotonicNanos;
use shell_contract::motion::MotionSource;
use shell_contract::orientation::DeviceOrientation;
use still_contract::denoise::{
    DngOutputMode, StillDenoiseAlignment, StillDenoiseMode, StillDenoisePlan, StillDenoisePolicy,
};
use still_contract::develop::{DevelopEvent, PrimaryTarget, PrimaryTargetOffer};
use still_contract::plan::{FrameSelection, PrimaryFormat, RawOutput, ShutterPress, StillId, StillOutputs, StillPlan};
use still_contract::shot::{StillFrameFacts, StillRotation};

use super::denoise_rig::scene::PatchStats;
use super::denoise_rig::{
    BASE_TS_NANOS, FRAME_SIZE, FRAME_STEP_NANOS, FakeMotionSource, FrameSpec, OfferOptions, PatternedImporter,
    SURFACE_SIZE, passport_for_camera, test_denoise_runtime,
};
use super::still_rig::{Sink, shown_at};
use super::support::{Journal, fake_surface};
use super::viewfinder_rig::{FakeFrame, Returned, capture_hints, timing};
use super::vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

pub const MAIN_CAMERA: &str = "2";
pub const KELVIN_WHITE: f64 = 4000.0;

pub fn zoom_catalog_main() -> Arc<ZoomCatalog> {
    let lens = LensZoomPoint {
        role: LensRole::Wide,
        camera: camera_id(MAIN_CAMERA),
        native_ratio: ZoomRatio::new(1.0).expect("коэффициент"),
        equivalent_focal_mm: 24.0,
        optical_axis: OpticalAxis::Uncalibrated {
            reason: UncalibratedReason::NotReported,
        },
        active_array: FRAME_SIZE,
        preview_mirror: PreviewMirror::None,
        max_digital_zoom: ZoomFactor::new(10.0).expect("зум"),
    };
    Arc::new(ZoomCatalog {
        back: Some(LensGroup {
            facing: LensFacing::Back,
            stops: vec![ZoomStop {
                ratio: lens.native_ratio,
                kind: ZoomStopKind::Lens(LensRole::Wide),
            }],
            lenses: vec![lens],
            range: ZoomRange {
                min: ZoomRatio::new(1.0).expect("коэффициент"),
                max: ZoomRatio::new(10.0).expect("коэффициент"),
            },
        }),
        front: None,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn still_plan(
    id: u64,
    press: MonotonicNanos,
    selection: FrameSelection,
    denoise_mode: StillDenoiseMode,
    alignment: StillDenoiseAlignment,
    runup_frames: Option<u8>,
    dng_mode: DngOutputMode,
    include_raw: bool,
) -> StillPlan {
    StillPlan {
        id: StillId(id),
        press: ShutterPress { at: press },
        selection,
        framing: ZoomFraming {
            aspect: CropAspect::SensorNative,
            facing: LensFacing::Back,
            ratio: ZoomRatio::new(1.0).expect("коэффициент"),
            catalog: zoom_catalog_main(),
        },
        orientation: DeviceOrientation::Portrait,
        outputs: StillOutputs {
            primary: PrimaryFormat::Jpeg,
            raw: if include_raw { RawOutput::Dng } else { RawOutput::Skip },
            dng_mode,
            ..StillOutputs::DEFAULT
        },
        look: look_contract::LookSettings::NEUTRAL,
        tone_base: look_contract::ToneBaseModel::Agx,
        media_folder: Default::default(),
        lens_shading: Default::default(),
        denoise: StillDenoisePlan {
            mode: denoise_mode,
            alignment,
            policy: StillDenoisePolicy::Manual,
            runup_frames,
            ..Default::default()
        },
    }
}

/// Стенд RADV для сквозных тестов шумодава снимков (видоискатель + снимки + кольцо + гироскоп).
pub struct StillDenoiseRig {
    pub backend: VulkanDisplayBackend,
    pub stream: RawFrameStream,
    pub passport: Arc<StreamPassport>,
    pub epoch: StreamEpoch,
    pub returned: Arc<Returned>,
    pub motion: Arc<FakeMotionSource>,
    pub specs: Arc<Mutex<HashMap<i64, FrameSpec>>>,
    pub exposure_directives: DirectiveSlot<ExposureDirective>,
    pub frame_index: u64,
    pub offered_count: u64,
    last_injected_present_id: Option<u32>,
    _journal: Arc<Journal>,
}

impl StillDenoiseRig {
    pub fn start(
        still_config: StillDevelopConfig,
        vf_mode: ViewfinderDenoiseMode,
        ring_frames: u32,
        with_noise_table: bool,
    ) -> Option<Self> {
        let render_config = RenderLoopConfig {
            display_color: DisplayColorConfig::SrgbOnly,
            viewfinder: ViewfinderConfig {
                denoise: ViewfinderDenoiseConfig {
                    mode: vf_mode,
                    alignment: ViewfinderDenoiseAlignment::GyroAndImage,
                    ..ViewfinderDenoiseConfig::default()
                },
                ..ViewfinderConfig::default()
            },
            still: still_config,
            ..RenderLoopConfig::default()
        };
        render_config.validate().expect("конфиг валиден");
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: ring_frames,
            ..RawFrameStreamConfig::default()
        });
        let motion = FakeMotionSource::new(true);
        let specs: Arc<Mutex<HashMap<i64, FrameSpec>>> = Arc::new(Mutex::new(HashMap::new()));
        let importer_specs = Arc::clone(&specs);
        let white = held_white(KELVIN_WHITE);
        let backend = headless_camera_backend_with_white_or_skip(
            &render_config,
            stream.viewfinder(),
            Box::new(move |context| {
                Ok(Box::new(PatternedImporter {
                    context: context.clone(),
                    specs: Arc::clone(&importer_specs),
                    entries: HashMap::new(),
                    counters: ImportCacheCounters::default(),
                }))
            }),
            white,
        )?;
        let exposure_directives = DirectiveSlot::new();
        let mut runtime = test_denoise_runtime(Some(Arc::clone(&motion) as Arc<dyn MotionSource>));
        if !with_noise_table {
            runtime.noise_table = None;
        }
        let mut backend = backend
            .with_still_capture(stream.snapshot_ring())
            .with_denoise_runtime(runtime)
            .with_auto_exposure(AutoExposureLinks {
                directives: exposure_directives.clone(),
                proposals: ExposureProposalChannel::new(),
            });

        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 1), SURFACE_SIZE)
            .expect("surface присоединяется");
        let passport = Arc::new(passport_for_camera(MAIN_CAMERA));
        let epoch = stream.producer().begin_stream(Arc::clone(&passport)).epoch;
        Some(Self {
            backend,
            stream,
            passport,
            epoch,
            returned: Arc::new(Returned::default()),
            motion,
            specs,
            exposure_directives,
            frame_index: 0,
            offered_count: 0,
            last_injected_present_id: None,
            _journal: journal,
        })
    }

    pub fn push_frame(&mut self, opts: OfferOptions) -> i64 {
        let idx = self.offered_count;
        let sensor_ts = BASE_TS_NANOS + FRAME_STEP_NANOS * i64::try_from(idx).expect("ts");
        self.motion.push_zero_gyro_up_to(sensor_ts);
        self.specs.lock().expect("замок").insert(sensor_ts, opts.spec);

        let producer = self.stream.producer();
        let now = Instant::now();
        producer.offer_frame(
            self.epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(sensor_ts),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(FakeFrame::new(sensor_ts, Arc::clone(&self.returned))),
            },
            now,
        );
        if opts.with_paired_meta {
            producer.offer_capture_result(
                self.epoch,
                FrameCaptureDetails {
                    result: CaptureResultMeta {
                        frame_number: FrameNumber(i64::try_from(idx + 1).expect("seq")),
                        sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
                        exposure_time: Some(Duration::from_millis(opts.exposure_ms)),
                        sensitivity_iso: opts.sensitivity_iso,
                        reported_frame_duration: None,
                        rolling_shutter_skew: Some(Duration::from_millis(5)),
                        three_a: ThreeAResultState::unreported(RequestOrigin::Repeating).with_exposure_stamp(
                            ExposureStamp::FromTarget {
                                compensation: ExposureBias::NONE,
                            },
                        ),
                    },
                    color: capture_hints(),
                },
                now,
            );
        }
        self.offered_count += 1;
        for _ in 0..40 {
            assert_presented_or_skipped(self.backend.render_and_present(timing(self.frame_index)));
            self.frame_index += 1;
            self.backend.advance_stills();
            self.inject_timings();
            let shown_latest = self
                .backend
                .diagnostics()
                .camera
                .expect("камера")
                .present_history
                .last()
                .is_some_and(|sample| sample.sensor_timestamp_nanos == sensor_ts);
            if shown_latest {
                return sensor_ts;
            }
        }
        panic!("кадр {sensor_ts} не появился в present_history");
    }

    pub fn offer_flash_frame(&mut self, shot: u64, opts: OfferOptions) -> i64 {
        let idx = self.offered_count;
        let sensor_ts = BASE_TS_NANOS + FRAME_STEP_NANOS * i64::try_from(idx).expect("ts");
        self.motion.push_zero_gyro_up_to(sensor_ts);
        self.specs.lock().expect("замок").insert(sensor_ts, opts.spec);
        let producer = self.stream.producer();
        let now = Instant::now();
        producer.offer_frame(
            self.epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(sensor_ts),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(FakeFrame::new(sensor_ts, Arc::clone(&self.returned))),
            },
            now,
        );
        producer.offer_capture_result(
            self.epoch,
            FrameCaptureDetails {
                result: CaptureResultMeta {
                    frame_number: FrameNumber(i64::try_from(idx + 1).expect("seq")),
                    sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
                    exposure_time: Some(Duration::from_millis(opts.exposure_ms)),
                    sensitivity_iso: opts.sensitivity_iso,
                    reported_frame_duration: None,
                    rolling_shutter_skew: Some(Duration::from_millis(5)),
                    three_a: ThreeAResultState {
                        flash: FlashResult {
                            mode: Some(FlashModeEcho::Single),
                            state: Some(FlashState::Fired),
                        },
                        ..ThreeAResultState::unreported(RequestOrigin::FlashStill {
                            shot: FlashShotId(shot),
                        })
                    },
                },
                color: capture_hints(),
            },
            now,
        );
        self.offered_count += 1;
        sensor_ts
    }

    pub fn inject_timings(&mut self) -> usize {
        let camera = self.backend.diagnostics().camera.expect("камера");
        let new: Vec<PastPresentation> = camera
            .present_history
            .iter()
            .filter(|sample| {
                self.last_injected_present_id
                    .is_none_or(|last| sample.present_id > last)
            })
            .map(|sample| PastPresentation {
                present_id: sample.present_id,
                frame_index: u64::from(sample.present_id),
                actual_present: shown_at(sample.present_id as usize),
            })
            .collect();
        if let Some(last) = new.last() {
            self.last_injected_present_id = Some(last.present_id);
        }
        if !new.is_empty() {
            self.backend.inject_past_presentations(&new);
        }
        camera.present_history.len()
    }

    pub fn shown_len(&mut self) -> usize {
        self.backend.diagnostics().camera.expect("камера").present_history.len()
    }

    /// Метка сенсора и момент нажатия (+3 мс) для показа на `offset_from_end` назад от последнего в истории.
    /// Требуется `offset_from_end >= 1`, чтобы следующий показ уже закрывал интервал доказательства `ShownAtPress`.
    pub fn shown_target_from_end(&mut self, offset_from_end: usize) -> (i64, MonotonicNanos) {
        let camera = self.backend.diagnostics().camera.expect("камера");
        let idx = camera
            .present_history
            .len()
            .checked_sub(1 + offset_from_end)
            .expect("недостаточно показов в истории");
        let sample = camera.present_history[idx];
        (
            sample.sensor_timestamp_nanos,
            MonotonicNanos::from_nanos(shown_at(sample.present_id as usize).as_nanos() + 3_000_000),
        )
    }

    pub fn tick_stills_without_new_frames(&mut self) {
        assert_presented_or_skipped(self.backend.render_and_present(timing(self.frame_index)));
        self.frame_index += 1;
        self.backend.advance_stills();
        self.inject_timings();
    }

    pub fn begin(&mut self, plan: StillPlan) -> Arc<Sink> {
        let sink = Arc::new(Sink::default());
        let events: Arc<dyn StillEventSink> = Arc::clone(&sink) as Arc<dyn StillEventSink>;
        let outcome = self
            .backend
            .apply_still_command(StillCommand::Begin(StillBegin { plan, events }));
        assert!(matches!(outcome, StillCommandOutcome::Accepted), "{outcome:?}");
        sink
    }

    pub fn offer_readback(&mut self, id: u64) {
        let outcome = self
            .backend
            .apply_still_command(StillCommand::Target(PrimaryTargetOffer::Ready {
                id: StillId(id),
                target: PrimaryTarget::Readback,
            }));
        assert!(matches!(outcome, StillCommandOutcome::Accepted), "{outcome:?}");
    }

    /// Выполняет снимок БЕЗ подачи новых кадров камеры — доказывает, что разбег идёт только по уже
    /// лежащим в кольце предшественникам и короткое/пустое кольцо не ждёт будущих кадров.
    pub fn run_shot_idle(
        &mut self,
        plan: StillPlan,
    ) -> (StillFrameFacts, Option<RawCapturerResult>, PixelSize, Vec<u8>) {
        let id = plan.id.0;
        let sink = self.begin(plan);
        for _ in 0..80 {
            if sink.has_secured() {
                break;
            }
            self.tick_stills_without_new_frames();
        }
        assert!(sink.has_secured(), "Secured не пришёл: {:?}", sink.events());
        let (facts, raw) = match sink.events().first() {
            Some(DevelopEvent::Secured { facts, raw }) => (
                (**facts).clone(),
                raw.as_ref().map(|r| RawCapturerResult {
                    bytes: r.le_bytes().to_vec(),
                    width: r.size().width,
                    height: r.size().height,
                }),
            ),
            other => panic!("первым событием должен быть Secured: {other:?}"),
        };
        self.offer_readback(id);
        for _ in 0..80 {
            if sink.finals() == 1 {
                break;
            }
            self.tick_stills_without_new_frames();
        }
        assert_eq!(sink.finals(), 1, "снимок не завершился: {:?}", sink.events());
        let (size, bytes) = match sink.events().last() {
            Some(DevelopEvent::PrimaryReadback { image, .. }) => (image.size(), image.rgba_bytes().to_vec()),
            other => panic!("итог должен быть PrimaryReadback: {other:?}"),
        };
        sink.events().clear();
        (facts, raw, size, bytes)
    }

    pub fn shutdown(mut self) {
        self.stream.producer().end_stream(self.epoch);
        for _ in 0..4 {
            let _ = self.backend.render_and_present(timing(self.frame_index));
            self.frame_index += 1;
            self.backend.advance_stills();
        }
        self.backend.detach();
        assert_no_validation_errors(self.backend.context());
    }
}

/// Скопированные из `RawCapture` отсчёты 16-bit LE, чтобы не держать GPU-ресурсы внутри теста дольше нужного.
pub struct RawCapturerResult {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl RawCapturerResult {
    pub fn sample_at(&self, x: u32, y: u32) -> u16 {
        let idx = ((y * self.width + x) as usize) * 2;
        u16::from_le_bytes([self.bytes[idx], self.bytes[idx + 1]])
    }
}

/// Замеряет статистику по RGBA8 снимка в пиксельных координатах уже повёрнутой картинки.
pub fn measure_rgba_patch(bytes: &[u8], size: PixelSize, x_range: Range<u32>, y_range: Range<u32>) -> PatchStats {
    let mut lumas = Vec::new();
    let mut rg = Vec::new();
    let mut bg = Vec::new();
    for y in y_range {
        for x in x_range.clone() {
            let i = ((y * size.width + x) as usize) * 4;
            let r = f32::from(bytes[i]) / 255.0;
            let g = f32::from(bytes[i + 1]) / 255.0;
            let b = f32::from(bytes[i + 2]) / 255.0;
            lumas.push((r + g + b) / 3.0);
            rg.push(r - g);
            bg.push(b - g);
        }
    }
    let stats = |vals: &[f32]| -> (f32, f32) {
        let n = vals.len() as f32;
        let mean = vals.iter().sum::<f32>() / n;
        let var = vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n;
        (mean, var.sqrt())
    };
    let (mean_luma, std_luma) = stats(&lumas);
    let (_, std_rg) = stats(&rg);
    let (_, std_bg) = stats(&bg);
    PatchStats {
        mean_luma,
        std_luma,
        std_chroma: 0.5 * (std_rg + std_bg),
    }
}

/// Загружает RGBA8 (учитывая возможный пустой кадр) и проверяет, что на участке белого нет пурпурного отлива (`r,b >> g`).
pub fn measure_rgba_channels(bytes: &[u8], size: PixelSize, x_range: Range<u32>, y_range: Range<u32>) -> [f32; 3] {
    let mut sum = [0.0_f64; 3];
    let mut count = 0_u64;
    for y in y_range {
        for x in x_range.clone() {
            let i = ((y * size.width + x) as usize) * 4;
            sum[0] += f64::from(bytes[i]) / 255.0;
            sum[1] += f64::from(bytes[i + 1]) / 255.0;
            sum[2] += f64::from(bytes[i + 2]) / 255.0;
            count += 1;
        }
    }
    let denom = count.max(1) as f64;
    [
        (sum[0] / denom) as f32,
        (sum[1] / denom) as f32,
        (sum[2] / denom) as f32,
    ]
}

/// Прямой захват и проявление `HamiltonAdams5x5` через `isp_vulkan::photo` без рендера — для проверки бит-в-бит `Off`
/// и проявления очищенной 16-битной мозаики `Cleaned`.
pub fn direct_photo_from_raw_bytes(
    context: &gpu_vulkan::context::GpuContext,
    passport: &StreamPassport,
    raw_bytes: &[u8],
    config: &PhotoConfig,
) -> Vec<u8> {
    use isp_model::color::dng::CameraNeutral;
    use isp_model::demosaic::DemosaicMethod;
    use isp_model::exposure::ExposureGain;
    use isp_model::image::DisplayGamut;
    use isp_model::params::{FrameInputs, IspParams, ProcessingControls};
    use isp_model::sensor::SensorDescription;
    use isp_vulkan::photo::{DevelopRequest, PhotoDeveloper, RgbaReadback as PhotoReadback, SliceOutcome};

    let samples: Vec<u16> = raw_bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    let source = gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16::new(
        context,
        FRAME_SIZE.width,
        FRAME_SIZE.height,
        &samples,
    )
    .expect("источник");
    let mosaic = source.source();
    let mut capturer = RawCapturer::new(context, config).expect("захватчик");
    let mut pending = None;
    let area = gpu_vulkan::raw_mosaic_preview::ValidArea {
        left: 0,
        top: 0,
        width: FRAME_SIZE.width,
        height: FRAME_SIZE.height,
    };
    let run = gpu_vulkan::kit_test_support::run_one_shot_blocking_traced(context, |cb| {
        pending = Some(
            capturer
                .record_capture(cb, &mosaic, area)
                .map_err(|err| gpu_vulkan::error::GpuError::InvalidState { what: err.to_string() })?,
        );
        Ok(())
    })
    .expect("копия");
    let mut pending = pending.expect("pending");
    pending.note_submitted(&run.work);
    let raw = capturer.complete_after_fence(pending, &run.proof).expect("raw");

    let sensor = SensorDescription::from_stream_passport(passport, &passport.color_calibration).expect("сенсор");
    let hints = capture_hints();
    let frame = FrameInputs::from_capture_hints(&sensor, &hints).expect("уровни");
    let white = isp_model::color::white_point::chromaticity_from_cct_duv(isp_model::color::white_point::CctDuv {
        temperature: isp_model::color::temperature::Kelvin(KELVIN_WHITE),
        duv: isp_model::color::white_point::Duv(0.0),
    })
    .expect("белая");
    let neutral = CameraNeutral::new(
        sensor
            .color_profile()
            .neutral_for_white(white)
            .expect("нейтраль")
            .values(),
    )
    .expect("camera neutral");
    let controls = ProcessingControls {
        tone: ViewfinderConfig::default().tone.curve_settings(),
        tone_base: ViewfinderConfig::default().tone.tone_base(),
        exposure_gain: ExposureGain::UNITY,
        ..ProcessingControls::with_defaults(neutral, DemosaicMethod::Quality, DisplayGamut::Srgb)
    };
    let params = IspParams::resolve(&sensor, &frame, &controls).expect("параметры");
    let mut developer = PhotoDeveloper::new(context, config, FRAME_SIZE.width).expect("проявитель");
    developer
        .begin(&DevelopRequest {
            raw: &raw,
            params: &params,
            crop: camera_contract::geometry::PixelRect {
                left: 0,
                top: 0,
                size: FRAME_SIZE,
            },
            readback: PhotoReadback::NotNeeded,
            rotation: StillRotation::Clockwise90,
            flip: Default::default(),
        })
        .expect("начало");
    loop {
        let mut outcome = None;
        let run = gpu_vulkan::kit_test_support::run_one_shot_blocking_traced(context, |cb| {
            outcome = Some(
                developer
                    .record_next_slice(cb)
                    .map_err(|err| gpu_vulkan::error::GpuError::InvalidState { what: err.to_string() })?,
            );
            Ok(())
        })
        .expect("полоса");
        match outcome.expect("итог полосы") {
            SliceOutcome::Finished => break,
            SliceOutcome::Recorded { .. } => {
                developer.note_slice_submitted(&run.work).expect("work");
                developer.slice_completed(&run.proof).expect("proof");
            }
        }
    }
    let photo = developer.finish().expect("снимок");
    photo.gpu_image().read_back_blocking().expect("readback")
}
