//! Тесты живого контроллера стабилизации (очередь look-ahead, лизинги, общее кольцо гироскопа).

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]
use std::sync::atomic::{AtomicU64, Ordering};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::SensorOrientation;
use shell_contract::motion::{AngularVelocity, GyroSample};
use video_contract::{PanResponseCurve, StabilizationSensitivity};
use video_stabilization::{FramingPolicy, HorizonLevelingCropPolicy, StabilizerConfig};

use super::super::pipelines::video_chain::VideoChainWarpMode;
use super::*;

pub(super) struct TrackedLease {
    pub(super) frame_seq: u64,
    pub(super) rendered: Arc<AtomicU64>,
    pub(super) released_unused: Arc<AtomicU64>,
    pub(super) finished: bool,
}

impl TrackedLease {
    pub(super) fn finish_render(mut self) {
        self.finished = true;
        self.rendered.fetch_add(1, Ordering::Relaxed);
    }
}

impl ReleasableLease for TrackedLease {
    fn release_unused(mut self) {
        self.finished = true;
        self.released_unused.fetch_add(1, Ordering::Relaxed);
    }

    fn frame_key(&self) -> QueuedFrameKey {
        QueuedFrameKey {
            seq: self.frame_seq,
            sensor_ns: i64::try_from(self.frame_seq).unwrap_or(i64::MAX),
        }
    }
}

impl Drop for TrackedLease {
    fn drop(&mut self) {
        if !self.finished {
            self.released_unused.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Паспорт потока камеры «2», общий для всех кадров `meta_at`: стабилизатор опознаёт поток по `Arc`, и кадры одной
/// камеры обязаны нести один и тот же. Другой поток (`new_test_stream`) — другой `Arc`.
pub(super) fn shared_test_stream() -> Arc<StreamPassport> {
    static STREAM: std::sync::OnceLock<Arc<StreamPassport>> = std::sync::OnceLock::new();
    Arc::clone(STREAM.get_or_init(new_test_stream))
}

/// Новый паспорт потока камеры «2» (новый `Arc`: для стабилизатора это другой поток).
pub(super) fn new_test_stream() -> Arc<StreamPassport> {
    use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
    use camera_contract::fixtures::camera_id;
    use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
    use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
    let size = PixelSize::new(4096, 3072);
    Arc::new(StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(size),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Rggb,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64, 64, 64, 64],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    })
}

pub(super) fn meta_at(ts_ns: i64) -> StabilizerFrameMeta {
    StabilizerFrameMeta {
        camera: CameraId::new("2").expect("cam2"),
        stream: shared_test_stream(),
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        },
        sensor_area: ValidAreaOnSensor {
            active_array: PixelSize::new(4096, 3072),
            rect: PixelRect {
                left: 0,
                top: 0,
                size: PixelSize::new(4096, 3072),
            },
        },
        sensor_orientation: SensorOrientation::Degrees90,
        lens_facing: LensFacing::Back,
        sensor_timestamp: SensorTimestamp::from_nanos(ts_ns),
        sequence: FrameSequence(0),
        lens_echo: LensResultEcho::UNREPORTED,
        exposure: Some(Duration::from_millis(8)),
        readout_skew: Some(Duration::from_millis(12)),
        nominal_readout: None,
        screen_crop_rect: PixelRect {
            left: 0,
            top: 384,
            size: PixelSize::new(4096, 2304),
        },
        target_extent: vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        plan_source_crop: None,
    }
}

/// Спецификация цепочки 4K60 под конфигурацию стабилизатора: ровно то, что собрал бы взвод.
pub(super) fn chain_spec_for(config: &VideoStabilizationAttachConfig) -> VideoChainSpec {
    VideoChainSpec {
        target_extent: vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        fps: 60,
        stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
        field_request: field_request_for(config, FramingPolicy::FullFieldOfView),
        warp_mode: VideoChainWarpMode::Enabled,
        zoom_planning: crate::video_zoom_plan::ZoomPlanning::WideOnly,
    }
}

#[test]
fn buffers_five_frames_emits_in_fifo_and_releases_window_without_leaks() {
    let rendered = Arc::new(AtomicU64::new(0));
    let unused = Arc::new(AtomicU64::new(0));
    let warp_slot = ActiveWarpGridSlot::default();
    let cfg = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 5,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
        ..Default::default()
    };
    let mut runtime =
        StabilizerCore::<TrackedLease>::new(cfg, chain_spec_for(&cfg), None, None, None, warp_slot.clone()).unwrap();

    // Питаем гироскоп на 20 кадров вперёд (60 Гц = 16.667 мс).
    let gyro: Vec<GyroSample> = (0..120)
        .map(|i| GyroSample {
            time: BoottimeNanos::from_nanos(i * 2_500_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.05,
                y_rad_per_s: -0.02,
                z_rad_per_s: 0.01,
            },
        })
        .collect();
    runtime.ingest_gyro_samples_for_test(&gyro);

    // Подаём 8 кадров: первые 5 накапливаются, кадры 6..8 выдают лизинги 0..2.
    let mut emitted_seqs = Vec::new();
    for seq in 0..8_u64 {
        let lease = TrackedLease {
            frame_seq: seq,
            rendered: Arc::clone(&rendered),
            released_unused: Arc::clone(&unused),
            finished: false,
        };
        let ts_ns = ((seq as i64) + 1) * 16_666_667;
        match runtime.ingest_frame(lease, &meta_at(ts_ns), None) {
            StabilizeIngest::Buffering => assert!(seq < 5, "ожидалась выдача после look_ahead=5"),
            StabilizeIngest::Ready { lease, warp_grid, .. } => {
                assert!(warp_grid.is_some());
                emitted_seqs.push(lease.frame_seq);
                lease.finish_render();
            }
        }
    }
    assert_eq!(emitted_seqs, vec![0, 1, 2]);
    assert!(
        warp_slot.snapshot().is_some(),
        "активный снимок варпа опубликован для тап-фокуса"
    );
    assert_eq!(runtime.diagnostics().buffered_frames, 5);

    // Снятие взвода (D1: хвост записи дописывается естественными кадрами, принудительного `flush` нет)
    // возвращает удержанные 5 кадров камере нетронутыми, без утечек.
    let released: Vec<u64> = runtime.abort_and_release().iter().map(|frame| frame.seq).collect();
    assert_eq!(
        released,
        vec![3, 4, 5, 6, 7],
        "сброс называет каждый удержанный кадр по порядку"
    );
    assert_eq!(runtime.diagnostics().buffered_frames, 0);
    assert!(
        warp_slot.snapshot().is_none(),
        "после сброса активная сетка сбрасывается"
    );
    assert_eq!(rendered.load(Ordering::Relaxed), 3);
    assert_eq!(unused.load(Ordering::Relaxed), 5);
}

#[test]
fn look_ahead_3_buffers_three_frames_and_releases_three_on_abort() {
    let rendered = Arc::new(AtomicU64::new(0));
    let unused = Arc::new(AtomicU64::new(0));
    let warp_slot = ActiveWarpGridSlot::default();
    let cfg = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 3,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        ..Default::default()
    };
    let mut runtime =
        StabilizerCore::<TrackedLease>::new(cfg, chain_spec_for(&cfg), None, None, None, warp_slot).unwrap();
    let gyro: Vec<GyroSample> = (0..60)
        .map(|i| GyroSample {
            time: BoottimeNanos::from_nanos(i * 2_500_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.03,
                y_rad_per_s: -0.02,
                z_rad_per_s: 0.01,
            },
        })
        .collect();
    runtime.ingest_gyro_samples_for_test(&gyro);

    for seq in 0..5_u64 {
        let lease = TrackedLease {
            frame_seq: seq,
            rendered: Arc::clone(&rendered),
            released_unused: Arc::clone(&unused),
            finished: false,
        };
        match runtime.ingest_frame(lease, &meta_at(((seq as i64) + 1) * 16_666_667), None) {
            StabilizeIngest::Buffering => assert!(seq < 3),
            StabilizeIngest::Ready { lease, warp_grid, .. } => {
                assert!(warp_grid.is_some());
                lease.finish_render();
            }
        }
    }
    assert_eq!(runtime.diagnostics().buffered_frames, 3);
    let released: Vec<u64> = runtime.abort_and_release().iter().map(|frame| frame.seq).collect();
    assert_eq!(released, vec![2, 3, 4]);
    assert_eq!(rendered.load(Ordering::Relaxed), 2);
    assert_eq!(unused.load(Ordering::Relaxed), 3);
}

#[test]
fn abort_releases_all_buffered_leases_without_leaks() {
    let rendered = Arc::new(AtomicU64::new(0));
    let unused = Arc::new(AtomicU64::new(0));
    let warp_slot = ActiveWarpGridSlot::default();
    let cfg = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Horizon,
        look_ahead_frames: 5,
        horizon_behavior: HorizonBehavior::Leveling,
        ois_mode: OisCompensationMode::PureGyro,
        horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
        ..Default::default()
    };
    let mut runtime =
        StabilizerCore::<TrackedLease>::new(cfg, chain_spec_for(&cfg), None, None, None, warp_slot.clone()).unwrap();
    for seq in 0..4_u64 {
        let lease = TrackedLease {
            frame_seq: seq,
            rendered: Arc::clone(&rendered),
            released_unused: Arc::clone(&unused),
            finished: false,
        };
        assert!(matches!(
            runtime.ingest_frame(lease, &meta_at(((seq as i64) + 1) * 16_666_667), None),
            StabilizeIngest::Buffering
        ));
    }
    let released_count = runtime.abort_and_release();
    assert_eq!(released_count.len(), 4);
    assert_eq!(unused.load(Ordering::Relaxed), 4);
    assert_eq!(rendered.load(Ordering::Relaxed), 0);
    assert!(warp_slot.snapshot().is_none());
}

#[test]
fn shares_existing_denoise_gyro_ring_without_starting_second_subscription() {
    let rendered = Arc::new(AtomicU64::new(0));
    let unused = Arc::new(AtomicU64::new(0));
    let warp_slot = ActiveWarpGridSlot::default();
    let shared_ring = Arc::new(MotionRing::new(std::num::NonZeroUsize::new(256).unwrap()));
    for i in 0..120 {
        shared_ring.push(GyroSample {
            time: BoottimeNanos::from_nanos(i * 2_500_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.02,
                y_rad_per_s: -0.01,
                z_rad_per_s: 0.03,
            },
        });
    }
    let cfg = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 5,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
        ..Default::default()
    };
    let mut runtime = StabilizerCore::<TrackedLease>::new(
        cfg,
        chain_spec_for(&cfg),
        None,
        Some(Arc::clone(&shared_ring)),
        None,
        warp_slot,
    )
    .unwrap();
    assert!(
        runtime.own_gyro_ring().is_none(),
        "при разделении внешнего кольца вторая подписка не создаётся"
    );

    for seq in 0..6_u64 {
        let lease = TrackedLease {
            frame_seq: seq,
            rendered: Arc::clone(&rendered),
            released_unused: Arc::clone(&unused),
            finished: false,
        };
        let ts_ns = ((seq as i64) + 1) * 16_666_667;
        if let StabilizeIngest::Ready { lease, warp_grid, .. } = runtime.ingest_frame(lease, &meta_at(ts_ns), None) {
            assert!(warp_grid.is_some());
            lease.finish_render();
        }
    }
    assert_eq!(runtime.diagnostics().degraded_frames, 0);
    assert_eq!(
        runtime.abort_and_release().len(),
        5,
        "окно look-ahead удержано до снятия взвода"
    );
    assert_eq!(rendered.load(Ordering::Relaxed), 1);
}

/// Сколько кадров контроллер `Standard` держит до первой выдачи при потолке очереди 12 и заданных бюджетах.
fn frames_buffered_before_first_output(latency_budgets: video_stabilization::StabilizationLatencyBudgets) -> u64 {
    let rendered = Arc::new(AtomicU64::new(0));
    let unused = Arc::new(AtomicU64::new(0));
    let cfg = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Standard,
        look_ahead_frames: video_stabilization::MAX_LOOK_AHEAD_FRAMES,
        latency_budgets,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::PureGyro,
        ..Default::default()
    };
    let mut runtime = StabilizerCore::<TrackedLease>::new(
        cfg,
        chain_spec_for(&cfg),
        None,
        None,
        None,
        ActiveWarpGridSlot::default(),
    )
    .unwrap();
    let gyro: Vec<GyroSample> = (0..200)
        .map(|i| GyroSample {
            time: BoottimeNanos::from_nanos(i * 2_500_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.05,
                y_rad_per_s: -0.02,
                z_rad_per_s: 0.01,
            },
        })
        .collect();
    runtime.ingest_gyro_samples_for_test(&gyro);

    let mut buffered = 0;
    for seq in 0..20_u64 {
        let lease = TrackedLease {
            frame_seq: seq,
            rendered: Arc::clone(&rendered),
            released_unused: Arc::clone(&unused),
            finished: false,
        };
        let ts_ns = ((seq as i64) + 1) * 16_666_667;
        match runtime.ingest_frame(lease, &meta_at(ts_ns), None) {
            StabilizeIngest::Buffering => buffered += 1,
            StabilizeIngest::Ready { lease, .. } => {
                lease.finish_render();
                break;
            }
        }
    }
    let _ = runtime.abort_and_release();
    buffered
}

/// Бюджеты задержки из конфигурации подключения доходят до фильтра: при одинаковом потолке очереди (12 кадров)
/// задержку выдачи определяет бюджет режима. Без передачи бюджетов в спецификацию стабилизатора параметры
/// запуска меняли бы только глубину пула, а кадр выходил бы по умолчанию через 67 мс.
#[test]
fn attach_latency_budgets_reach_the_filter_and_set_the_emit_delay() {
    use video_stabilization::{StabilizationLatencyBudgets, StabilizationLatencyBudgetsSpec};

    // Умолчание `Standard` — 67 мс: 4 кадра при 60 к/с.
    assert_eq!(
        frames_buffered_before_first_output(StabilizationLatencyBudgets::DEFAULT),
        4
    );

    // Параметр запуска `stab_budget_standard_ms 200`: 12 кадров.
    let widest = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
        standard: Duration::from_millis(200),
        ..StabilizationLatencyBudgetsSpec::default()
    })
    .expect("бюджет в пределах");
    assert_eq!(frames_buffered_before_first_output(widest), 12);
}

/// Поле обработки цепочки совпадает с тем, что считает РАБОЧИЙ конфиг стабилизатора (тот же, что собирает
/// `StabilizerCore::new`): окно не зависит от чувствительности, отклика панорамы, OIS и ориентации, а в остальном
/// запрос поля и рабочий стабилизатор дают один размер поля и одну ширину окна на трёх сенсорах и трёх файлах.
#[test]
fn processing_field_matches_the_runtime_stabilizer_crops() {
    let sensors = [
        PixelSize::new(4096, 3072),
        PixelSize::new(4000, 3000),
        PixelSize::new(2304, 1728),
    ];
    let files = [
        PixelSize::new(3840, 2160),
        PixelSize::new(1920, 1080),
        PixelSize::new(1280, 720),
    ];
    let modes = [
        (StabilizationMode::Standard, HorizonBehavior::Disabled),
        (StabilizationMode::Action, HorizonBehavior::Disabled),
        (StabilizationMode::Horizon, HorizonBehavior::Leveling),
        (StabilizationMode::Horizon, HorizonBehavior::Full360Lock),
    ];
    for (mode, horizon_behavior) in modes {
        for crop_policy in [
            HorizonLevelingCropPolicy::FixedScale,
            HorizonLevelingCropPolicy::NoUpscale,
        ] {
            // Настройки, которые окно трогать не должны: не по умолчанию, чтобы тест видел расхождение.
            let config = VideoStabilizationAttachConfig {
                mode,
                horizon_behavior,
                horizon_crop_policy: crop_policy,
                sensitivity: StabilizationSensitivity::MAX,
                pan_response: PanResponseCurve::LockedHold,
                orientation_hint: VideoOrientationHint::Portrait90,
                look_ahead_frames: 4,
                ..VideoStabilizationAttachConfig::default()
            };
            for framing in [FramingPolicy::FullFieldOfView, FramingPolicy::SensorPixelExact] {
                let runtime =
                    StabilizerConfig::new(stabilizer_config_spec_of(&config, 4, framing)).expect("рабочий конфиг");
                let request = field_request_for(&config, framing);
                for sensor in sensors {
                    for file in files {
                        let from_request = request.resolve(sensor, file).expect("запрос поля");
                        let from_runtime = runtime.processing_field(sensor, file);
                        assert_eq!(
                            from_request, from_runtime,
                            "{mode:?}/{horizon_behavior:?}/{crop_policy:?}/{framing:?} сенсор {sensor:?} файл {file:?}: \
                             поле цепочки разошлось с рабочим стабилизатором"
                        );
                    }
                }
            }
        }
    }
}
