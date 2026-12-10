//! Видоискатель после снятия видеопути, у которого GPU «не освободился» (сессия video 11a, пакет P4b).
//!
//! Корень чёрного экрана на телефоне 10.12: если ожидание простоя при снятии не удалось, цепочка уничтожалась НЕ
//! ВСЯ (занятый GPU нельзя трогать), но она оставалась «активной» у конвейеров показа. Кадры видоискателя после
//! этого шли через видеоцепочку, чей взвод уже снят: проход записи не удавался на КАЖДОМ кадре, экран был чёрным, а
//! журнал получал по строке «ISP видоискателя не записан» 60 раз в секунду. Здесь закреплено: после такого снятия
//! видоискатель снова получает кадры, а отказ (если он остаётся) не заливает журнал.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent};
use video_contract::VideoFps;
use video_path_rig::{arm, arm_spec, disarm_and_settle};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, step_then_present, timing};
use vulkan_support::assert_presented_or_skipped;

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Кадров сюжета в стенде: с запасом на кадры до снятия и после него.
const BENCH_FRAMES: usize = 80;
/// Сколько кадров камеры подаём после снятия: заведомо больше, чем нужно, чтобы видоискатель ожил.
const FRAMES_AFTER_TAKE_DOWN: usize = 12;
/// Закодированное значение канала, выше которого пиксель уже не чёрный (чёрный кадр даёт ровно ноль).
const BLACK_ENCODED_LEVEL: f32 = 0.02;

fn bench_config() -> RenderLoopConfig {
    let white = WhiteBalanceConfig {
        max_hidden_frames: 0,
        ..WhiteBalanceConfig::default()
    };
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: white,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

/// Сколько кадров видоискателя ISP обработал и сколько раз не смог записать (накопительные счётчики).
struct IspTally {
    processed: u64,
    failures: u64,
    last_failure: Option<String>,
}

fn isp_tally(bench: &mut ViewfinderBench) -> IspTally {
    let counters = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("диагностика видоискателя")
        .counters;
    IspTally {
        processed: counters.frames_processed,
        failures: counters.isp_record_failures,
        last_failure: counters.last_isp_failure,
    }
}

/// Подаёт `count` кадров камеры, каждый с тиком показа; без ожидания обработки (отказ не должен ронять стенд).
fn feed_viewfinder_frames(bench: &mut ViewfinderBench, count: usize, first_index: usize) {
    for offset in 0..count {
        let index = first_index + offset;
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("номер кадра") + 1,
            &bench.returned,
        );
        assert_presented_or_skipped(step_then_present(&mut bench.backend, timing(index as u64)));
    }
}

fn phase(bench: &mut ViewfinderBench) -> VideoPathPhase {
    bench.backend.diagnostics().viewfinder.expect("vf").video_probe.phase
}

#[test]
fn the_viewfinder_shows_frames_again_after_a_teardown_that_could_not_free_the_gpu() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), BENCH_FRAMES) else {
        return;
    };
    // Единая видеоцепочка `16b` взведена, кадры идут шагами видео.
    arm(
        &mut bench.backend,
        arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps30,
            VideoProbeChainMode::UnifiedVideoIsp,
        ),
    );
    bench.show_next_frame();
    bench.show_next_frame();

    // Снятие, при котором GPU «не освободился»: цепочку нельзя уничтожить.
    bench
        .backend
        .inject_gpu_busy_at_next_video_take_down()
        .expect("шов отказа взведён");
    disarm_and_settle(&mut bench.backend);
    assert_eq!(phase(&mut bench), VideoPathPhase::Disarmed);

    let before = isp_tally(&mut bench);
    feed_viewfinder_frames(&mut bench, FRAMES_AFTER_TAKE_DOWN, 2);
    let after = isp_tally(&mut bench);

    // Главное: видоискатель снова получает кадры (на экране не чёрное), а не отказывает на каждом кадре.
    assert_eq!(
        after.failures, before.failures,
        "после снятия ISP видоискателя не должен отказывать: последний отказ {:?}",
        after.last_failure
    );
    assert!(
        after.processed >= before.processed + (FRAMES_AFTER_TAKE_DOWN as u64) / 2,
        "видоискатель не получил кадры: обработано было {}, стало {}",
        before.processed,
        after.processed
    );
    let image = bench
        .backend
        .read_viewfinder_image()
        .expect("чтение видоискателя")
        .expect("изображение видоискателя есть");
    assert!(
        image
            .pixels
            .iter()
            .any(|pixel| pixel[..3].iter().any(|channel| *channel > BLACK_ENCODED_LEVEL)),
        "изображение видоискателя чёрное"
    );
    // Утечка учтена, а не молчаливая: цепочка одна, кольцо шагов уничтожено штатно (простой шагов подтверждён).
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.video_chains_leaked, 1, "{probe:?}");
    assert_eq!(probe.step_rings_leaked, 0, "{probe:?}");
    bench.finish();
}

#[test]
fn a_new_arm_after_a_teardown_that_could_not_free_the_gpu_builds_a_fresh_chain_and_records_frames() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), BENCH_FRAMES) else {
        return;
    };
    let spec = arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps30,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    arm(&mut bench.backend, spec);
    bench.show_next_frame();
    bench
        .backend
        .inject_gpu_busy_at_next_video_take_down()
        .expect("шов отказа взведён");
    disarm_and_settle(&mut bench.backend);

    // Повторный взвод после утечки: цепочка собирается заново и кадры снова идут шагами видео (а не ждут утёкшую).
    arm(&mut bench.backend, spec);
    let before = isp_tally(&mut bench);
    bench.show_next_frame();
    bench.show_next_frame();
    let after = isp_tally(&mut bench);
    assert_eq!(
        after.failures, before.failures,
        "последний отказ {:?}",
        after.last_failure
    );
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.video_path_builds, 2, "цепочка собрана заново: {probe:?}");
    assert!(
        probe.unified_frames_rendered >= 2,
        "новая цепочка рендерит кадры: {probe:?}"
    );
    bench.finish();
}
