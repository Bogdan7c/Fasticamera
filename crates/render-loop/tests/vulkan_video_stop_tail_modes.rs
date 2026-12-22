//! Хвост стопа в режимах с долгой задержкой пути (сессия video 11a, пакет P9; перенесён в sim-04d, пункт 12б) на настоящем `VulkanDisplayBackend`
//! (RADV, headless).
//!
//! Дефект телефона: `Horizon` на `30 к/с` держит кадры в запасе стабилизации `133 мс` и ещё очередь и шаг GPU — кадр
//! границы стопа выходит позже прежних 200 мс, нормальный стоп считался сбоем (`stop_tail_timeouts: 1`), и последние
//! кадры из запаса в файл не попадали. Срок хвоста теперь базовые 200 мс плюс задержка «взгляда вперёд» взведённого пути.
//!
//! # Как тесты не зависят от скорости машины
//! Срок хвоста меряют часы рендера ТИКА (`render_with_video_steps_at_presentation_time`), а не стенная секунда: тест
//! сам двигает их на период кадра за каждый поданный кадр камеры, поэтому «сколько прошло от стопа» — это число кадров,
//! а не скорость GPU. Момент приёма стопа — реальные часы (так команда читает «сейчас»), и тики начинаются с них же:
//! расхождение — микросекунды, а запас срока — десятки миллисекунд.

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

use shell_contract::time_source::{SystemTimeSource, TimeSource};
use std::time::Duration;

use camera_contract::geometry::PixelSize;
use lens_flip_rig::{offer_with_noise, timing_at};
use live_orientation_rig::{Bench, BenchSetup, stabilized_spec};
use render_loop::viewfinder::{
    RecordBoundary, StabilizationRequest, VideoArmSpec, VideoPathPhase, VideoProbeCommand, VideoProbeCommandOutcome,
    VideoProbeSinkDiagnostics, VideoStabilizationAttachConfig, look_ahead_delay_of_armed_path,
    stop_tail_limit_of_armed_path,
};
use shell_contract::clock::MonotonicNanos;
use video_contract::{HorizonBehavior, StabilizationMode, VideoFps};
use video_path_rig::{RenderWithVideoSteps as _, arm};
use video_stabilization::{HorizonLevelingCropPolicy, StabilizationLatencyBudgets, VideoOrientationHint};
use vulkan_support::assert_presented_or_skipped;

/// Сенсор стенда: достаточно большой, чтобы поле Horizon не упиралось в границы кадра.
const SENSOR: PixelSize = PixelSize::new(2048, 1536);
/// Период кадра `30 к/с`, нс.
const FRAME_STEP_NS: i64 = 33_333_333;
/// Прежний постоянный срок хвоста, который на телефоне резал нормальный стоп `Horizon` на `30 к/с`.
const OLD_CONSTANT_STOP_TAIL: Duration = Duration::from_millis(200);
/// Кадров до стопа: запас стабилизации успевает заполниться.
const FRAMES_BEFORE_STOP: usize = 14;
/// На сколько кадров камеры граница стопа впереди последнего кадра, уже принятого потоком: кадр границы ещё снимается
/// и доставляется (приложение берёт границу «сейчас»).
const BOUNDARY_AHEAD_FRAMES: i64 = 3;
/// Предел кадров ожидания закрытия кодера (с большим запасом): зависший тест падает, а не висит.
const WAKE_LIMIT: usize = 200;

/// Взвод `Horizon` на `30 к/с` с глубиной look-ahead по бюджетам по умолчанию (133 мс, 4 кадра).
fn horizon_30_spec() -> VideoArmSpec {
    let budgets = StabilizationLatencyBudgets::DEFAULT;
    let base = stabilized_spec(VideoOrientationHint::Landscape0);
    let StabilizationRequest::Active(config) = base.stabilization else {
        panic!("стенд стабилизации должен быть активным");
    };
    VideoArmSpec {
        fps: VideoFps::Fps30,
        stab_margin_cells: render_loop::viewfinder::StabilizationMarginCells::NONE,
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: StabilizationMode::Horizon,
            look_ahead_frames: budgets.look_ahead_frames(StabilizationMode::Horizon, VideoFps::Fps30),
            latency_budgets: budgets,
            horizon_behavior: HorizonBehavior::Leveling,
            horizon_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            ..config
        }),
        ..base
    }
}

/// Стенд на `30 к/с`, взведённый и записывающий `FRAMES_BEFORE_STOP` кадров. Возвращает стенд и спецификацию.
fn recording_bench() -> Option<(Bench, VideoArmSpec)> {
    let spec = horizon_30_spec();
    let look_ahead = u32::try_from(spec.stabilization.look_ahead_frames()).expect("кадры");
    let mut bench = Bench::start_with(BenchSetup {
        look_ahead_frames: look_ahead as usize,
        ..BenchSetup::with_sensor(SENSOR)
    })?;
    arm(&mut bench.backend, spec);
    drive_on_real_clock(&mut bench, 2);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Landscape0),
        VideoProbeCommandOutcome::Applied
    );
    drive_on_real_clock(&mut bench, FRAMES_BEFORE_STOP);
    Some((bench, spec))
}

/// Подаёт кадр камеры (метка сенсора идёт на период вперёд) и гироскоп до него.
fn offer_frame(bench: &mut Bench) {
    bench.now_ns += FRAME_STEP_NS;
    bench.motion.push_zero_gyro_up_to(bench.now_ns);
    offer_with_noise(
        &bench.stream,
        bench.epoch,
        bench.now_ns,
        bench.sequence,
        &bench.returned,
    );
    bench.sequence += 1;
}

/// Кадры до стопа: по реальным часам, как обычное видео.
fn drive_on_real_clock(bench: &mut Bench, frames: usize) {
    for _ in 0..frames {
        offer_frame(bench);
        assert_presented_or_skipped(
            bench
                .backend
                .render_with_video_steps(timing_at(bench.frame_index, bench.now_ns)),
        );
        bench.frame_index += 1;
    }
}

/// Один такт после стопа: опционально приходит кадр камеры, часы рендера идут на период кадра.
fn tick_after_stop(bench: &mut Bench, render_clock_ns: i64, camera_delivers_frame: bool) {
    if camera_delivers_frame {
        offer_frame(bench);
    }
    assert_presented_or_skipped(
        bench
            .backend
            .render_with_video_steps_at_presentation_time(timing_at(bench.frame_index, render_clock_ns)),
    );
    bench.frame_index += 1;
}

/// Реальные монотонные часы (те же, по которым команда стопа читает «сейчас»).
fn real_now_ns() -> i64 {
    SystemTimeSource
        .monotonic()
        .map(MonotonicNanos::as_nanos)
        .expect("монотонные часы читаются")
}

/// Принимает стоп с границей через `BOUNDARY_AHEAD_FRAMES` кадров. Возвращает границу и часы рендера в момент стопа.
fn request_stop_ahead(bench: &mut Bench) -> (i64, i64) {
    let ends_at = bench.now_ns + BOUNDARY_AHEAD_FRAMES * FRAME_STEP_NS;
    assert_eq!(
        bench.command(VideoProbeCommand::DetachEncoder {
            ends_at: RecordBoundary::from_nanos(ends_at)
        }),
        VideoProbeCommandOutcome::Applied
    );
    (ends_at, real_now_ns())
}

fn file_stamps(probe: &VideoProbeSinkDiagnostics) -> Vec<i64> {
    probe
        .submitted_stamps
        .iter()
        .map(|stamp| stamp.sensor_timestamp_ns)
        .collect()
}

/// Horizon на 30 к/с: кадр границы выходит из запаса стабилизации позже 200 мс — хвост всё равно дописан до границы,
/// таймаута нет. Тест падает на прежней постоянной в 200 мс (кадр границы приходит позже неё).
#[test]
fn horizon_at_30_fps_writes_the_whole_tail_up_to_the_boundary_without_a_timeout() {
    let Some((mut bench, spec)) = recording_bench() else {
        return;
    };
    let composed_before_stop = bench.probe().frames_composed;
    let (ends_at, mut render_clock_ns) = request_stop_ahead(&mut bench);
    let stop_requested_at = render_clock_ns;
    let mut closed_after_ticks = None;
    for tick in 1..=WAKE_LIMIT {
        render_clock_ns += FRAME_STEP_NS;
        tick_after_stop(&mut bench, render_clock_ns, true);
        if bench.probe().phase == VideoPathPhase::Armed {
            closed_after_ticks = Some(tick);
            break;
        }
    }
    let closed_after_ticks = closed_after_ticks.expect("кодер закрылся после дописанного хвоста");
    let elapsed = Duration::from_nanos(u64::try_from(render_clock_ns - stop_requested_at).expect("время идёт вперёд"));
    let probe = bench.probe();

    // Наблюдаемый итог: срок не сработал, кадр границы в файле, кадры идут подряд без дыр до границы.
    assert_eq!(probe.stop_tail_timeouts, 0, "нормальный стоп не сбой: {probe:?}");
    let stamps = file_stamps(&probe);
    let last = *stamps.last().expect("в файле есть кадры");
    assert_eq!(
        last, ends_at,
        "последний кадр файла — ровно кадр границы стопа (не раньше и не за ней): {stamps:?}"
    );
    assert!(
        probe.frames_composed > composed_before_stop,
        "хвост из запаса стабилизации записан"
    );
    for pair in stamps.windows(2) {
        assert_eq!(
            pair[1] - pair[0],
            FRAME_STEP_NS,
            "дыра в файле между кадрами: {stamps:?}"
        );
    }

    // Сценарий честен: хвост длиннее прежнего срока, но укладывается в срок взведённого пути.
    let limit = stop_tail_limit_of_armed_path(&spec);
    assert!(
        elapsed > OLD_CONSTANT_STOP_TAIL,
        "хвост ({closed_after_ticks} кадров, {elapsed:?}) должен быть длиннее прежних 200 мс, иначе тест ничего не доказывает"
    );
    assert!(elapsed < limit, "хвост {elapsed:?} вне срока пути {limit:?}");
    assert_eq!(probe.encoders_lost, 0);
    bench.finish();
}

/// Настоящее зависание: кадры границы не приходят вовсе (камера встала) — кодер отключается по сроку взведённого пути
/// ровно один раз, а не раньше него.
#[test]
fn when_the_camera_delivers_nothing_after_the_stop_the_encoder_is_closed_by_the_limit_exactly_once() {
    let Some((mut bench, spec)) = recording_bench() else {
        return;
    };
    let limit = stop_tail_limit_of_armed_path(&spec);
    let (_ends_at, stop_clock_ns) = request_stop_ahead(&mut bench);
    let mut render_clock_ns = stop_clock_ns;
    let mut timed_out_at = None;
    for _ in 1..=WAKE_LIMIT {
        render_clock_ns += FRAME_STEP_NS;
        tick_after_stop(&mut bench, render_clock_ns, false);
        if bench.probe().stop_tail_timeouts > 0 {
            timed_out_at = Some(Duration::from_nanos(
                u64::try_from(render_clock_ns - stop_clock_ns).expect("время идёт вперёд"),
            ));
            break;
        }
        // До срока кодер подключён и ждёт хвост.
        assert_ne!(bench.probe().phase, VideoPathPhase::Armed, "кодер закрыт раньше срока");
    }
    let timed_out_at = timed_out_at.expect("срок хвоста сработал");
    assert!(
        timed_out_at >= limit.saturating_sub(Duration::from_nanos(FRAME_STEP_NS as u64)),
        "срок сработал на {timed_out_at:?}, раньше срока пути {limit:?}"
    );
    assert!(
        timed_out_at <= limit + Duration::from_nanos(2 * FRAME_STEP_NS as u64),
        "срок сработал на {timed_out_at:?}, позже срока пути {limit:?}"
    );
    // Закрытие доводят дальнейшие такты; счётчик остаётся равным единице.
    for _ in 0..WAKE_LIMIT {
        if bench.probe().phase == VideoPathPhase::Armed {
            break;
        }
        render_clock_ns += FRAME_STEP_NS;
        tick_after_stop(&mut bench, render_clock_ns, false);
    }
    let probe = bench.probe();
    assert_eq!(probe.phase, VideoPathPhase::Armed, "кодер закрыт по сроку");
    assert_eq!(probe.stop_tail_timeouts, 1, "{probe:?}");
    bench.finish();
}

/// Тот же сценарий с прежним сроком в 200 мс дал бы таймаут: проверка на выбранных входах, что граница теста лежит
/// за прежним сроком (если бюджеты изменятся и сценарий станет короче, тест не должен молча перестать что-то доказывать).
#[test]
fn the_scenario_path_delay_is_longer_than_the_old_constant_limit() {
    let spec = horizon_30_spec();
    let delay = look_ahead_delay_of_armed_path(&spec);
    // Кадр границы выходит из окна не раньше этой задержки, плюс съёмка и доставка: вместе длиннее прежних 200 мс.
    assert!(
        delay + Duration::from_nanos(2 * FRAME_STEP_NS as u64) > OLD_CONSTANT_STOP_TAIL,
        "{delay:?}"
    );
    assert!(delay >= Duration::from_nanos(133_000_000), "{delay:?}");
    assert_eq!(stop_tail_limit_of_armed_path(&spec), OLD_CONSTANT_STOP_TAIL + delay);
}
