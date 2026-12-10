//! RADV-тест синхронных пар `Dual-Cam` во взведённом видеопути (пакет P3, решение владельца 09.12.2026:
//! Dual-Cam только 24/30 к/с, обе камеры на одной частоте, кадры в парах без повторов).
//!
//! * Взвод со спецификацией `DualCamArm::RearPlusFront` (без команды `SetDualCam`) включает вторую камеру сам.
//! * Запись `30/30`: каждая метка файла — метка кадра задней, каждый выход задней получил свой кадр фронталки
//!   (`pairs == N`, `front_reused == 0`, ни один кадр фронталки не повторён в соседних кадрах файла).
//! * Перевзвод с `DualCamArm::Off` выключает вторую камеру: карточки нет ни на экране, ни в файле, кадры фронталки
//!   возвращаются камере, лизинги не утекают.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod dual_cam_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};

use camera_contract::geometry::SensorOrientation;
use dual_cam_rig::{DualCamColorImporter, DualCamHeadlessSink, DualCamSinkLog, offer_dual};
use lens_flip_rig::{BACK_SIZE, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, passport_for, render_config, timing_at};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, StreamEpoch, ViewfinderPacing};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    DualCamArm, DualCamRenderConfig, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoStabilizationAttachConfig, ViewfinderCommand, ViewfinderCommandOutcome,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VulkanDisplayBackend};
use support::{Journal, fake_surface};
use video_contract::{HorizonBehavior, NormalizedCoord, PipGeometry, StabilizationMode, VideoFps};
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_and_attach_sink, arm_spec, stop_and_disarm};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Период файла 30 к/с, нс.
const PERIOD_30_NS: i64 = 1_000_000_000 / 30;
/// Фронталка опережает заднюю на постоянную фазу (меньше полупериода): каждая задняя — своя пара.
const FRONT_PHASE_LEAD_NS: i64 = 7_000_000;
/// Сколько кадров пишется в файл.
const RECORDED_FRAMES: usize = 24;
/// Номера кадров фронталки отделены от задней, чтобы импортёр различал их.
const FRONT_SEQUENCE_OFFSET: i64 = 1_000;

/// Две камеры, бэкенд и подача кадров стенда.
struct DualRig {
    backend: VulkanDisplayBackend,
    primary: RawFrameStream,
    secondary: RawFrameStream,
    primary_epoch: StreamEpoch,
    secondary_epoch: StreamEpoch,
    primary_returned: Arc<Returned>,
    secondary_returned: Arc<Returned>,
    frame_index: u64,
    sequence: i64,
    now_ns: i64,
}

impl DualRig {
    fn new() -> Option<Self> {
        let stream_config = RawFrameStreamConfig {
            viewfinder_pacing: ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            ..RawFrameStreamConfig::default()
        };
        let primary = RawFrameStream::new(stream_config.clone());
        let secondary = RawFrameStream::new(stream_config);
        let backend = headless_camera_backend_with_white_or_skip(
            &render_config(),
            primary.viewfinder(),
            Box::new(|ctx| Ok(Box::new(DualCamColorImporter::new(ctx.clone())))),
            held_white(MANUAL_KELVIN),
        )?;
        let mut backend = backend.with_secondary_camera_frames(secondary.viewfinder());
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 30), DISPLAY_SIZE)
            .expect("display surface");
        let rear = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
        let front = Arc::new(passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270));
        let primary_epoch = primary.producer().begin_stream(rear).epoch;
        let secondary_epoch = secondary.producer().begin_stream(front).epoch;
        Some(Self {
            backend,
            primary,
            secondary,
            primary_epoch,
            secondary_epoch,
            primary_returned: Arc::new(Returned::default()),
            secondary_returned: Arc::new(Returned::default()),
            frame_index: 0,
            sequence: 1,
            now_ns: GRAY_TS,
        })
    }

    /// Один период 30 к/с: кадр фронталки (с опережением фазы), кадр задней, тик рендера. Метка задней — ответ.
    fn tick_both_cameras(&mut self) -> i64 {
        self.now_ns += PERIOD_30_NS;
        let rear_ts = self.now_ns - 10_000_000;
        offer_dual(
            &self.secondary,
            self.secondary_epoch,
            rear_ts - FRONT_PHASE_LEAD_NS,
            self.sequence + FRONT_SEQUENCE_OFFSET,
            &self.secondary_returned,
        );
        offer_dual(
            &self.primary,
            self.primary_epoch,
            rear_ts,
            self.sequence,
            &self.primary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        // Показ картинок шага кодеру идёт после завершения шага: тик теста ждёт его, как раньше ждал сабмит.
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        rear_ts
    }

    fn finish(mut self) {
        self.primary.producer().end_stream(self.primary_epoch);
        self.secondary.producer().end_stream(self.secondary_epoch);
        assert!(self.backend.detach().is_some());
        let primary = self.primary.counters();
        let secondary = self.secondary.counters();
        assert_eq!(primary.leaked_leases, 0, "primary={primary:?}");
        assert_eq!(secondary.leaked_leases, 0, "secondary={secondary:?}");
        assert_no_validation_errors(self.backend.context());
    }
}

/// Спецификация 30 к/с с `Dual-Cam` (или без).
fn spec_30(dual_cam: DualCamArm) -> VideoArmSpec {
    VideoArmSpec {
        dual_cam,
        ..arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps30,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

fn rear_plus_front() -> DualCamArm {
    DualCamArm::RearPlusFront(DualCamRenderConfig {
        // Спецификация включает режим сама: флаг здесь не обязан стоять (взвод выставляет его).
        enabled: false,
        pip: PipGeometry::default(),
        mirror_front_in_output: false,
    })
}

#[test]
fn dual_cam_30_30_pairs_every_rear_frame_with_its_own_front_and_pts_equal_rear_timestamps() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    // Только спецификация: команда `SetDualCam` не отправляется.
    arm_and_attach_sink(&mut rig.backend, spec_30(rear_plus_front()), sink, START_AT_ANY_FRAME);
    let rear_timestamps: Vec<i64> = (0..RECORDED_FRAMES).map(|_| rig.tick_both_cameras()).collect();

    let diagnostics = rig.backend.diagnostics().camera.expect("camera").dual_cam;
    assert!(diagnostics.enabled, "взвод с RearPlusFront включает Dual-Cam");
    let pairing = diagnostics.pairing;
    assert_eq!(pairing.pairs, RECORDED_FRAMES as u64, "{pairing:?}");
    assert_eq!(pairing.front_reused, 0, "{pairing:?}");
    assert_eq!(pairing.front_stalled_frames, 0, "{pairing:?}");
    assert_eq!(pairing.front_skipped, 0, "{pairing:?}");
    assert_eq!(pairing.rear_without_front, 0, "{pairing:?}");
    assert_eq!(pairing.front_master_frames, 0, "{pairing:?}");
    assert_eq!(diagnostics.secondary_frames_rendered, RECORDED_FRAMES as u64);
    assert_eq!(diagnostics.cpu_video_frame_copies, 0);

    {
        let log = log.lock().expect("log");
        assert_eq!(
            log.presented_pts_ns, rear_timestamps,
            "метки файла — метки кадров задней"
        );
        assert_eq!(
            log.frames.len(),
            RECORDED_FRAMES,
            "каждый кадр файла — с карточкой фронталки"
        );
        // Соседние кадры файла берут разные ячейки кольца: кадр фронталки не повторяется.
        for (index, pair) in log.frames.windows(2).enumerate() {
            assert_ne!(
                pair[0].pip.image.view,
                pair[1].pip.image.view,
                "кадры {index} и {}: повтор кадра фронталки",
                index + 1
            );
        }
    }
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn rearming_with_dual_cam_off_after_rear_plus_front_deactivates_the_second_camera() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    arm(&mut rig.backend, spec_30(rear_plus_front()));
    for _ in 0..4 {
        rig.tick_both_cameras();
    }
    let with_pairs = rig.backend.diagnostics().camera.expect("camera").dual_cam;
    assert!(with_pairs.enabled);
    assert_eq!(with_pairs.pairing.pairs, 4, "{:?}", with_pairs.pairing);
    assert!(with_pairs.pip_frames_composed_display > 0, "карточка на экране");
    assert!(
        with_pairs.front_ring_cells > 0,
        "кольцо кадров фронталки выделено: {with_pairs:?}"
    );

    // Перевзвод той же частоты без второй камеры.
    arm(&mut rig.backend, spec_30(DualCamArm::Off));
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    assert_eq!(
        rig.backend.attach_video_encoder_sink_for_test(
            sink,
            START_AT_ANY_FRAME,
            video_stabilization::VideoOrientationHint::Landscape0
        ),
        render_loop::viewfinder::VideoProbeCommandOutcome::Applied
    );
    let rendered_before = with_pairs.secondary_frames_rendered;
    let composed_display_before = rig
        .backend
        .diagnostics()
        .camera
        .expect("camera")
        .dual_cam
        .pip_frames_composed_display;
    let rear_timestamps: Vec<i64> = (0..6).map(|_| rig.tick_both_cameras()).collect();

    let without = rig.backend.diagnostics().camera.expect("camera").dual_cam;
    assert!(!without.enabled, "спецификация Off выключает Dual-Cam");
    assert_eq!(
        without.front_ring_cells, 0,
        "кольцо кадров фронталки (десятки МиБ) освобождено на простое GPU после выключения Dual-Cam: {without:?}"
    );
    assert_eq!(without.pairing.pairs, 4, "новых пар нет: {:?}", without.pairing);
    assert_eq!(
        without.secondary_frames_rendered, rendered_before,
        "фронталка не обрабатывается"
    );
    assert_eq!(
        without.pip_frames_composed_display, composed_display_before,
        "карточки на экране нет"
    );
    {
        let log = log.lock().expect("log");
        assert_eq!(
            log.presented_pts_ns, rear_timestamps,
            "файл пишется одной задней камерой"
        );
        assert!(log.frames.is_empty(), "в файле нет карточки PiP");
    }
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

impl DualRig {
    /// Период, когда поток задней ушёл (холодная смена объектива): только кадр фронталки. Ответ — его метка.
    fn tick_front_only(&mut self) -> i64 {
        self.now_ns += PERIOD_30_NS;
        let front_ts = self.now_ns - 10_000_000 - FRONT_PHASE_LEAD_NS;
        offer_dual(
            &self.secondary,
            self.secondary_epoch,
            front_ts,
            self.sequence + FRONT_SEQUENCE_OFFSET,
            &self.secondary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        // Показ картинок шага кодеру идёт после завершения шага: тик теста ждёт его, как раньше ждал сабмит.
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        front_ts
    }
}

#[test]
fn rear_stall_lets_front_lead_the_file_with_its_own_timestamps_and_blurred_held_rear() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut rig.backend, spec_30(rear_plus_front()), sink, START_AT_ANY_FRAME);
    let mut expected_pts: Vec<i64> = (0..4).map(|_| rig.tick_both_cameras()).collect();

    // Холодная смена `.6 ↔ 1`: поток задней ушёл на 8 периодов (~0,27 с), фронталка жива.
    rig.primary.producer().end_stream(rig.primary_epoch);
    const STALL_PERIODS: usize = 8;
    let front_only: Vec<i64> = (0..STALL_PERIODS).map(|_| rig.tick_front_only()).collect();

    // Задняя вернулась новой камерой: снова ведёт она.
    let ultra_wide = Arc::new(passport_for("3", BACK_SIZE, SensorOrientation::Degrees90));
    rig.primary_epoch = rig.primary.producer().begin_stream(ultra_wide).epoch;
    let rear_after: Vec<i64> = (0..4).map(|_| rig.tick_both_cameras()).collect();

    // Картинки последних шагов уходят в кодер на пробуждении после их завершения.
    viewfinder_rig::flush_encoder_presents(&mut rig.backend, rig.now_ns);
    let pairing = rig.backend.diagnostics().camera.expect("camera").dual_cam.pairing;
    let log = log.lock().expect("log");
    let led: Vec<i64> = log
        .presented_pts_ns
        .iter()
        .copied()
        .filter(|pts| front_only.contains(pts))
        .collect();
    // Простой узнаётся на первом же периоде без задней (не позже второго): фронталка ведёт почти весь простой.
    assert!(
        led.len() >= STALL_PERIODS - 1,
        "ведущих кадров {} из {STALL_PERIODS}",
        led.len()
    );
    assert_eq!(pairing.front_master_frames, led.len() as u64, "{pairing:?}");
    // Файл: задняя → фронталка (своими метками) → снова задняя, без двойных кадров на стыке.
    expected_pts.extend_from_slice(&led);
    expected_pts.extend_from_slice(&rear_after);
    assert_eq!(log.presented_pts_ns, expected_pts);
    assert_eq!(pairing.rear_superseded, 0, "{pairing:?}");
    // Каждый выход задней учтён ровно один раз (4 до простоя + 4 после).
    assert_eq!(
        pairing.pairs + pairing.front_reused + pairing.rear_without_front + pairing.rear_superseded,
        8,
        "{pairing:?}"
    );
    // Каждый кадр фронталки учтён ровно один раз (последний — в паре): в паре, ведущий или пропущенный. Пропуски —
    // кадр периода, на котором простой ещё не узнан, и кадр шва возврата задней (её первый выход повторяет
    // прошлый кадр фронталки — `front_reused`).
    // Кадр фронталки, которому метку отдали раньше первого выхода вернувшейся задней (передача ведения по метке), но
    // который в файл не лёг, считается отдельно (`lead_frames_unwritten`): файл его не содержит, потерей он не молчит.
    let fronts_offered = (4 + STALL_PERIODS + 4) as u64;
    assert_eq!(
        pairing.pairs + pairing.front_master_frames + pairing.front_skipped + pairing.lead_frames_unwritten,
        fronts_offered,
        "{pairing:?}"
    );
    assert!(pairing.lead_frames_unwritten <= 1, "{pairing:?}");
    // Шов возврата задней: её первый выход повторяет прошлый кадр фронталки, и ещё один выход повторяет его, пока кадры
    // фронталки старше первой метки задней уходят в файл ведущими (передача ведения по метке, FixB2 #1).
    assert!(pairing.front_reused <= 2, "{pairing:?}");
    assert!(
        pairing.front_skipped <= (STALL_PERIODS - led.len()) as u64 + 1,
        "{pairing:?}"
    );
    // Кадры, которые вела фронталка, — поверх размытой удержанной задней; карточка чёткая.
    let led_frames = &log.frames[4..4 + led.len()];
    assert!(led_frames.iter().all(|frame| frame.pip_blur_px == 0.0));
    assert!(led_frames.last().is_some_and(|frame| frame.base_blur_px > 0.0));
    assert_eq!(log.frames.last().expect("после возврата").base_blur_px, 0.0);
    drop(log);
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

impl DualRig {
    /// Период, в котором фронталка снимает на `FRONT_PHASE_LEAD_NS` ПОЗЖЕ задней: её кадр приходит после кадра
    /// задней этого периода (обрабатывается на следующем пробуждении). Ответ — метка задней.
    fn tick_front_lagging(&mut self, previous_front_ts: Option<i64>) -> (i64, i64) {
        self.now_ns += PERIOD_30_NS;
        let rear_ts = self.now_ns - 10_000_000;
        if let Some(front_ts) = previous_front_ts {
            offer_dual(
                &self.secondary,
                self.secondary_epoch,
                front_ts,
                self.sequence + FRONT_SEQUENCE_OFFSET,
                &self.secondary_returned,
            );
        }
        offer_dual(
            &self.primary,
            self.primary_epoch,
            rear_ts,
            self.sequence,
            &self.primary_returned,
        );
        self.sequence += 1;
        assert_presented_or_skipped(
            self.backend
                .render_with_video_steps(timing_at(self.frame_index, self.now_ns)),
        );
        // Показ картинок шага кодеру идёт после завершения шага: тик теста ждёт его, как раньше ждал сабмит.
        viewfinder_rig::flush_encoder_presents(&mut self.backend, self.now_ns);
        self.frame_index += 1;
        (rear_ts, rear_ts + FRONT_PHASE_LEAD_NS)
    }
}

#[test]
fn front_lagging_in_phase_pairs_late_without_freezing_card_or_losing_front_frames() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut rig.backend, spec_30(rear_plus_front()), sink, START_AT_ANY_FRAME);
    let mut previous_front = None;
    let mut rear_timestamps = Vec::new();
    for _ in 0..RECORDED_FRAMES {
        let (rear_ts, front_ts) = rig.tick_front_lagging(previous_front);
        rear_timestamps.push(rear_ts);
        previous_front = Some(front_ts);
    }
    viewfinder_rig::flush_encoder_presents(&mut rig.backend, rig.now_ns);
    let pairing = rig.backend.diagnostics().camera.expect("camera").dual_cam.pairing;
    // Первый выход задней — до первого кадра фронталки; дальше каждый — поздняя пара с прошлым кадром фронталки.
    assert_eq!(pairing.rear_without_front, 1, "{pairing:?}");
    assert_eq!(pairing.pairs, RECORDED_FRAMES as u64 - 1, "{pairing:?}");
    assert_eq!(pairing.late_pairs, RECORDED_FRAMES as u64 - 1, "{pairing:?}");
    assert_eq!(pairing.front_reused, 0, "карточка не замирает: {pairing:?}");
    assert_eq!(pairing.front_skipped, 0, "кадры фронталки не теряются: {pairing:?}");
    {
        let log = log.lock().expect("log");
        assert_eq!(log.presented_pts_ns, rear_timestamps);
        for (index, pair) in log.frames.windows(2).enumerate() {
            assert_ne!(
                pair[0].pip.image.view,
                pair[1].pip.image.view,
                "кадры {index}/{}: повтор",
                index + 1
            );
        }
    }
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn rearming_with_deeper_look_ahead_regrows_front_ring_and_keeps_pairing_without_failures() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    // Взвод без стабилизации: кольцо на 3 ячейки.
    arm(&mut rig.backend, spec_30(rear_plus_front()));
    for _ in 0..4 {
        rig.tick_both_cameras();
    }
    let before = rig.backend.diagnostics().camera.expect("camera").dual_cam;
    assert_eq!(before.pairing.pairs, 4, "{:?}", before.pairing);
    // Перевзвод со стабилизацией и look-ahead 3: выходы задней отстают на 3 кадра, кольцу нужно 6 ячеек.
    let look_ahead = 3;
    let stabilized = VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: StabilizationMode::Standard,
            look_ahead_frames: look_ahead,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            ..Default::default()
        }),
        ..spec_30(rear_plus_front())
    };
    arm(&mut rig.backend, stabilized);
    let ticks = 12;
    for _ in 0..ticks {
        rig.tick_both_cameras();
    }
    let after = rig.backend.diagnostics().camera.expect("camera").dual_cam;
    assert_eq!(
        after.secondary_frame_failures, before.secondary_frame_failures,
        "кольцо выросло под новую глубину — шаги фронталки не отказывают"
    );
    assert_eq!(
        after.secondary_frames_rendered - before.secondary_frames_rendered,
        ticks as u64
    );
    let pairs_after_rearm = after.pairing.pairs - before.pairing.pairs;
    // Выходы задней появляются после набора look-ahead (не позже `look_ahead` кадров); каждый — со своим кадром
    // фронталки, которая всё это время ждала в кольце.
    assert!(pairs_after_rearm >= (ticks - look_ahead) as u64, "{:?}", after.pairing);
    assert_eq!(after.pairing.front_reused, 0, "{:?}", after.pairing);
    assert_eq!(after.pairing.front_skipped, 0, "{:?}", after.pairing);
    video_path_rig::disarm_and_settle(&mut rig.backend);
    rig.finish();
}

#[test]
fn pip_geometry_moves_live_while_recording_with_rear_plus_front_spec() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut rig.backend, spec_30(rear_plus_front()), sink, START_AT_ANY_FRAME);
    for _ in 0..3 {
        rig.tick_both_cameras();
    }
    let card_before = log
        .lock()
        .expect("log")
        .last_pip
        .clone()
        .expect("карточка")
        .pip_card
        .rect;
    // Перетаскивание во время записи: геометрия идёт живым каналом, перевзвод не нужен (он в записи запрещён).
    let moved = DualCamRenderConfig {
        enabled: true,
        pip: PipGeometry {
            center_x: NormalizedCoord::try_new(0.25).expect("координата"),
            center_y: NormalizedCoord::try_new(0.75).expect("координата"),
            ..PipGeometry::default()
        },
        mirror_front_in_output: false,
    };
    assert_eq!(
        rig.backend
            .apply_viewfinder_command(ViewfinderCommand::SetDualCam(moved)),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..3 {
        rig.tick_both_cameras();
    }
    let card_after = log
        .lock()
        .expect("log")
        .last_pip
        .clone()
        .expect("карточка")
        .pip_card
        .rect;
    // Буфер кодера повёрнут относительно экрана (сенсор 90°): проверяем, что карточка в файле переехала в другой
    // угол, а размер остался прежним.
    assert_ne!(
        (card_after.x, card_after.y),
        (card_before.x, card_before.y),
        "карточка не сдвинулась"
    );
    assert_eq!(
        (card_after.width, card_after.height),
        (card_before.width, card_before.height)
    );
    let pairing = rig.backend.diagnostics().camera.expect("camera").dual_cam.pairing;
    assert_eq!(pairing.pairs, 6, "запись продолжается в парах: {pairing:?}");
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

/// Спецификация `Dual-Cam` с карточкой по центру `(center_x, center_y)`.
fn rear_plus_front_at(center_x: f32, center_y: f32) -> DualCamArm {
    DualCamArm::RearPlusFront(DualCamRenderConfig {
        enabled: false,
        pip: PipGeometry {
            center_x: NormalizedCoord::try_new(center_x).expect("координата"),
            center_y: NormalizedCoord::try_new(center_y).expect("координата"),
            ..PipGeometry::default()
        },
        mirror_front_in_output: false,
    })
}

/// Прямоугольник карточки PiP в последнем кадре файла.
fn last_card_rect(log: &Mutex<DualCamSinkLog>) -> gpu_vulkan::compositor::LogicalRect {
    log.lock()
        .expect("log")
        .last_pip
        .clone()
        .expect("карточка в кадре файла")
        .pip_card
        .rect
}

/// Пишет несколько кадров нового файла с `spec` и возвращает положение карточки в нём; затем останавливает запись.
fn record_short_clip_card(rig: &mut DualRig, spec: VideoArmSpec) -> gpu_vulkan::compositor::LogicalRect {
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut rig.backend, spec, sink, START_AT_ANY_FRAME);
    for _ in 0..3 {
        rig.tick_both_cameras();
    }
    last_card_rect(&log)
}

#[test]
fn live_geometry_of_one_file_does_not_leak_into_the_next_armed_file() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    // Файл A: карточка у левого верхнего угла, затем живой перенос в правый нижний (живой канал).
    let card_a = record_short_clip_card(&mut rig, spec_30(rear_plus_front_at(0.25, 0.25)));
    let moved = DualCamRenderConfig {
        enabled: true,
        pip: PipGeometry {
            center_x: NormalizedCoord::try_new(0.75).expect("координата"),
            center_y: NormalizedCoord::try_new(0.75).expect("координата"),
            ..PipGeometry::default()
        },
        mirror_front_in_output: false,
    };
    assert_eq!(
        rig.backend
            .apply_viewfinder_command(ViewfinderCommand::SetDualCam(moved)),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..3 {
        rig.tick_both_cameras();
    }
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);

    // Файл C с той же спецификацией, что и A: карточка обязана начаться там же, где A, а не где её оставил перенос.
    let card_c = record_short_clip_card(&mut rig, spec_30(rear_plus_front_at(0.25, 0.25)));
    assert_eq!(
        (card_c.x, card_c.y, card_c.width, card_c.height),
        (card_a.x, card_a.y, card_a.width, card_a.height),
        "живая геометрия прошлого файла не должна переживать снятие взвода"
    );
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}

#[test]
fn spec_off_ignores_a_live_enable_and_never_composes_the_second_camera() {
    let Some(mut rig) = DualRig::new() else {
        return;
    };
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut rig.backend, spec_30(DualCamArm::Off), sink, START_AT_ANY_FRAME);
    // Живой канал присылает `enabled: true`, но включает режим только спецификация взвода.
    let live = DualCamRenderConfig {
        enabled: true,
        ..DualCamRenderConfig::default()
    };
    assert_eq!(
        rig.backend
            .apply_viewfinder_command(ViewfinderCommand::SetDualCam(live)),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..4 {
        rig.tick_both_cameras();
    }
    let diagnostics = rig.backend.diagnostics().camera.expect("camera").dual_cam;
    assert!(!diagnostics.enabled, "спецификация Off — единственный источник «выкл»");
    assert_eq!(diagnostics.pairing.pairs, 0, "{:?}", diagnostics.pairing);
    assert_eq!(diagnostics.pip_frames_composed_encoder, 0);
    assert!(log.lock().expect("log").frames.is_empty(), "в файле нет карточки PiP");
    stop_and_disarm(&mut rig.backend, START_AT_ANY_FRAME);
    rig.finish();
}
