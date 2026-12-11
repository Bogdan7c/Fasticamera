//! Два плана видеоцепочки по зуму на настоящем `VulkanDisplayBackend` (RADV), сессия `11a`, пакет `P1b`:
//! зум меняется — широкий план, зум устоялся `300 мс` — чёткий; смена плана не пересоздаёт буферы GPU, не пропускает
//! шаги и не теряет кадры в записи; история шумодава при смене переносится, а не сбрасывается (пакет `P1c`).
//!
//! План читается из ДИАГНОСТИКИ (`video_zoom_plan`): это то, с чем цепочка реально обработала последний кадр.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::CropAspect;
use camera_contract::zoom::{ZoomFraming, ZoomRatio};
use lens_flip_rig::lens_catalog;
use live_orientation_rig::{Bench, FRAME_STEP_NS};
use render_loop::backend::DisplayBackend;
use render_loop::video_zoom_plan::PlanKind;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, VideoProbeChainMode, VideoProbeColorMode, VideoProbeSinkDiagnostics,
    VideoProbeTargetExtent, ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderFraming,
};
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec};

/// Файл `320×180` на сенсоре `512×384`: окно `1.0×` (512 px) в 1.6 раза крупнее файла — широкий план читает
/// `AreaBox` с шагом 1.6, а на зуме `2×` окно (256 px) уже файла — чёткий план читает 1:1 (`Native1x1`).
const FILE: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: 320,
    height: 180,
};

/// Кадров покоя зума, после которых включается чёткий план: `300 мс` при 60 к/с — 18 кадров; с запасом.
const REST_FRAMES: usize = 24;

fn set_zoom(bench: &mut Bench, ratio: f32) {
    let command = ViewfinderCommand::SetFraming(ViewfinderFraming {
        crop: FramingCrop::Zoom(ZoomFraming {
            aspect: CropAspect::LongToShort { long: 16, short: 9 },
            facing: LensFacing::Back,
            ratio: ZoomRatio::new(ratio).expect("зум"),
            catalog: Arc::clone(&lens_catalog()),
        }),
        destination: FramingDestination::Configured,
    });
    assert_eq!(
        bench.backend.apply_viewfinder_command(command),
        ViewfinderCommandOutcome::Applied
    );
}

fn plan_of(bench: &mut Bench) -> (PlanKind, f64, u64) {
    let probe: VideoProbeSinkDiagnostics = bench.probe();
    let plan = probe
        .video_zoom_plan
        .expect("после кадров цепочка сообщает план по зуму");
    (plan.kind, plan.downscale_step, plan.switches)
}

/// Кадр за кадром (с записью меток для сверки с кодером).
fn drive_recorded(bench: &mut Bench, count: usize, expected_pts: &mut Vec<i64>) {
    for _ in 0..count {
        expected_pts.push(bench.now_ns + FRAME_STEP_NS);
        bench.drive(1);
    }
}

/// Зум `1.0×` → `2.0×` → покой → `1.0×` во время записи: в движении и на `1.0×` — широкий план, после покоя —
/// чёткий (меньше шаг чтения), возврат к `1.0×` — широкий в тот же кадр. Каждый кадр камеры дошёл до кодера в порядке
/// прихода, метки идут ровно с шагом кадра (смена плана не пропустила шаг), объекты GPU после прогрева не растут.
#[test]
fn zoom_rest_switches_to_the_sharp_plan_during_recording_without_losing_a_frame() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = arm_spec(
        FILE,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), FILE, Vec::new());
    arm_and_attach_sink(&mut bench.backend, spec, Box::new(sink), START_AT_ANY_FRAME);

    let mut expected_pts = Vec::new();
    drive_recorded(&mut bench, 6, &mut expected_pts);
    let (kind, wide_step, switches) = plan_of(&mut bench);
    assert_eq!(
        (kind, switches),
        (PlanKind::Wide, 0),
        "на 1.0× — широкий план, переключений нет"
    );
    assert!(
        wide_step > 1.5,
        "широкий план читает с шагом окна/файла ≈ 1.6, получено {wide_step}"
    );
    let wide_area = bench.probe().video_processed_extent.expect("область");

    for cycle in 0..3 {
        // Зум тронулся: в движении — широкий план.
        set_zoom(&mut bench, 2.0);
        drive_recorded(&mut bench, 4, &mut expected_pts);
        let (kind, _, _) = plan_of(&mut bench);
        assert_eq!(
            kind,
            PlanKind::Wide,
            "цикл {cycle}: сразу после движения зума — широкий план"
        );
        // Покой: к концу включается чёткий план.
        drive_recorded(&mut bench, REST_FRAMES, &mut expected_pts);
        let (kind, sharp_step, switches) = plan_of(&mut bench);
        assert_eq!(kind, PlanKind::Sharp, "цикл {cycle}: после покоя зума — чёткий план");
        assert_eq!(
            switches,
            1 + 2 * cycle as u64,
            "цикл {cycle}: переключений ровно по одному на смену плана"
        );
        assert!(
            sharp_step < wide_step - 0.3,
            "чёткий шаг {sharp_step} мельче широкого {wide_step}"
        );
        let sharp_area = bench.probe().video_processed_extent.expect("область");
        assert!(
            sharp_area.width <= wide_area.width + 2 && sharp_area.height <= wide_area.height + 2,
            "чёткая область {sharp_area:?} не больше широкой {wide_area:?} по обработанным пикселям"
        );
        // Зум обратно к 1.0×: широкий в тот же кадр.
        set_zoom(&mut bench, 1.0);
        drive_recorded(&mut bench, 1, &mut expected_pts);
        let (kind, _, switches) = plan_of(&mut bench);
        assert_eq!(
            kind,
            PlanKind::Wide,
            "цикл {cycle}: возврат к 1.0× — широкий план сразу"
        );
        assert_eq!(switches, 2 + 2 * cycle as u64);
        drive_recorded(&mut bench, 16, &mut expected_pts);
    }
    // Штатный стоп стенда: граница на последнем снятом кадре, хвост дописывают следующие кадры камеры.
    bench.stop_normally();
    let presented: Vec<i64> = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    assert_eq!(
        presented, expected_pts,
        "каждый кадр камеры дошёл до кодера в порядке прихода"
    );
    assert!(
        presented.windows(2).all(|pair| pair[1] - pair[0] == FRAME_STEP_NS),
        "метки идут ровно с шагом кадра: смена плана не пропустила шаг и не сдвинула время"
    );
    bench.finish();
}

/// Смена плана не сбрасывает историю шумодава, а переносит её в новую сетку: ни одного перезапуска, ровно один перенос
/// на смену; зум внутри одного плана не переносит ничего (сетка та же). Как это выглядит в файле — в
/// `vulkan_video_zoom_switch.rs`.
#[test]
fn each_plan_switch_carries_the_denoiser_history_once_and_zoom_inside_a_plan_does_not() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = arm_spec(
        FILE,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    video_path_rig::arm(&mut bench.backend, spec);
    let counters = |bench: &mut Bench| {
        let denoise = bench.backend.diagnostics().viewfinder.expect("vf").denoise;
        (denoise.frames_restarted, denoise.frames_grid_carried)
    };
    bench.drive(8);
    let (restarts_at_start, carries_at_start) = counters(&mut bench);

    // Движение зума в широком плане: поле одно и то же — ни перезапусков, ни переносов.
    for ratio in [1.2, 1.4, 1.6, 1.8, 2.0] {
        set_zoom(&mut bench, ratio);
        bench.drive(1);
    }
    assert_eq!(
        counters(&mut bench),
        (restarts_at_start, carries_at_start),
        "зум в движении (широкий план) не трогает историю шумодава"
    );
    // Покой: чёткий план — ровно один перенос, перезапусков нет.
    bench.drive(REST_FRAMES);
    assert_eq!(plan_of(&mut bench).0, PlanKind::Sharp);
    assert_eq!(
        counters(&mut bench),
        (restarts_at_start, carries_at_start + 1),
        "смена на чёткий план — один перенос истории без перезапуска"
    );
    // Ещё покой: больше ничего не происходит.
    bench.drive(30);
    assert_eq!(
        counters(&mut bench),
        (restarts_at_start, carries_at_start + 1),
        "в покое история не переносится повторно"
    );
    // Зум тронулся: назад на широкий — ещё один перенос.
    set_zoom(&mut bench, 1.0);
    bench.drive(2);
    assert_eq!(plan_of(&mut bench).0, PlanKind::Wide);
    assert_eq!(
        counters(&mut bench),
        (restarts_at_start, carries_at_start + 2),
        "смена на широкий план — ещё один перенос"
    );
    bench.finish();
}

/// Смена плана не пересоздаёт и не копит память GPU: ёмкость картинок шумодава общая у обоих планов (память истории
/// того же размера), а после прогрева число живых объектов не растёт. Допуск `+1` на вид — отложенное уничтожение
/// объектов предыдущего кадра (то же допущение, что в тесте режима стабилизации). Контроль: зум без покоя (чёткий
/// план не включается) на стенде копит по одному буферу за два круга — это прежнее поведение зума, не смены планов.
#[test]
fn plan_switches_keep_the_denoiser_memory_size_and_do_not_accumulate_gpu_objects() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = arm_spec(
        FILE,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    video_path_rig::arm(&mut bench.backend, spec);
    bench.drive(8);
    let denoise_bytes = |bench: &mut Bench| {
        bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("vf")
            .denoise
            .denoise_gpu_bytes
    };
    let bytes_on_wide = denoise_bytes(&mut bench);
    assert!(bytes_on_wide > 0, "шумодав держит память истории");

    let mut baseline = None;
    for cycle in 0..8 {
        set_zoom(&mut bench, 2.0);
        bench.drive(REST_FRAMES);
        assert_eq!(
            plan_of(&mut bench).0,
            PlanKind::Sharp,
            "цикл {cycle}: чёткий план включился"
        );
        assert_eq!(
            denoise_bytes(&mut bench),
            bytes_on_wide,
            "цикл {cycle}: память шумодава на чётком плане той же ёмкости"
        );
        set_zoom(&mut bench, 1.0);
        bench.drive(16);
        assert_eq!(plan_of(&mut bench).0, PlanKind::Wide);
        assert_eq!(
            denoise_bytes(&mut bench),
            bytes_on_wide,
            "цикл {cycle}: и на широком — тот же размер"
        );
        if cycle == 3 {
            baseline = Some(bench.backend.context().live_objects());
        }
    }
    let baseline = baseline.expect("прогрев прошёл");
    let grown: Vec<_> = bench
        .backend
        .context()
        .live_objects()
        .differences_from(&baseline)
        .into_iter()
        .filter(|(_, before, after)| *after > before + 1)
        .collect();
    assert!(grown.is_empty(), "объекты GPU копятся при смене планов: {grown:?}");
    assert_eq!(plan_of(&mut bench).2, 16, "8 кругов × 2 переключения");
    bench.finish();
}
