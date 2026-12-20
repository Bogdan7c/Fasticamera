//! Сроки снятия видеопути: единственный источник чисел для рендера и для тех, кто ждёт завершения снятия.
//!
//! Снятие взвода идёт двумя этапами подряд (`vulkan_backend::camera::video_path::teardown::TeardownStage`):
//! (1) кодер дописывает хвост стопа — не дольше срока хвоста взведённого пути ([`stop_tail_limit_of_armed_path`]:
//! базовые [`VIDEO_STOP_TAIL_STALL`] плюс задержка «взгляда вперёд» стабилизатора); (2) кольцо шагов видео простаивает
//! на GPU — не дольше [`VIDEO_STEP_DRAIN_TIMEOUT`]. Приложение после принятого `Disarm` ждёт фазы `Disarmed` и обязано ждать
//! не меньше худшего случая ([`VIDEO_TEARDOWN_WORST_CASE`]), иначе оно сочтёт нормальное, но долгое снятие сбоем.
//! Раньше эту сумму приложение хранило числом `2500 мс`, переписанным руками: поменяли срок в рендере — и приложение
//! молча отставало. Теперь оба берут числа отсюда (тот же приём, что у [`super::VIDEO_STEP_SLOTS`]).

use std::time::Duration;

use video_contract::VideoFps;
use video_stabilization::{MAX_LOOK_AHEAD_BUDGET, MAX_LOOK_AHEAD_FRAMES};

use super::video_path::{StabilizationRequest, VideoArmSpec};

/// Базовый срок ожидания кадра границы стопа: дольше — хвост завис, кодер отключается по сроку (счётчик). Это срок БЕЗ
/// стабилизации; со стабилизацией к нему добавляется задержка «взгляда вперёд» (кадр границы выходит из окна
/// стабилизатора не раньше, чем через неё), см. [`stop_tail_limit_of_armed_path`].
pub const VIDEO_STOP_TAIL_STALL: Duration = Duration::from_millis(200);

/// Сколько ждать завершения шагов видео на GPU при снятии взвода и отключении кодера. По истечении — учтённая утечка
/// объектов кольца, но поток рендера не стоит.
pub const VIDEO_STEP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Самая медленная камера, которую умеет путь: `24 к/с` (самая низкая частота файла). Её период — наибольший, на нём
/// окно «взгляда вперёд» в кадрах растягивается во времени дальше всего.
const SLOWEST_CAMERA_PERIOD: Duration = frame_period(VideoFps::Fps24);

/// Камера не быстрее `30 к/с`: фронтальная камера отдаёт кадры вдвое реже файла `60 к/с`, и окно в кадрах стоит на
/// ЕЁ периоде, а не на периоде файла. Нижняя граница периода камеры.
const FASTEST_ASSUMED_CAMERA_PERIOD: Duration = frame_period(VideoFps::Fps30);

/// Худшая задержка «взгляда вперёд» среди всех допустимых путей: потолок бюджета ([`MAX_LOOK_AHEAD_BUDGET`]) либо
/// потолок глубины ([`MAX_LOOK_AHEAD_FRAMES`]) кадров на самой медленной камере — что дольше.
pub const VIDEO_LOOK_AHEAD_WORST_DELAY: Duration = longer_of(
    MAX_LOOK_AHEAD_BUDGET,
    SLOWEST_CAMERA_PERIOD.saturating_mul(MAX_LOOK_AHEAD_FRAMES as u32),
);

/// Самый долгий срок хвоста стопа среди всех режимов: базовый срок и худшая задержка «взгляда вперёд».
pub const VIDEO_STOP_TAIL_WORST_CASE: Duration = VIDEO_STOP_TAIL_STALL.saturating_add(VIDEO_LOOK_AHEAD_WORST_DELAY);

/// Самое долгое нормальное снятие видеопути: худший хвост стопа и затем простой шагов (этапы идут один за другим).
/// Приложение ждёт `Disarmed` не меньше этого срока.
pub const VIDEO_TEARDOWN_WORST_CASE: Duration = VIDEO_STOP_TAIL_WORST_CASE.saturating_add(VIDEO_STEP_DRAIN_TIMEOUT);

/// Срок ожидания кадра границы стопа для пути, взведённого по `spec`: базовые [`VIDEO_STOP_TAIL_STALL`] плюс
/// задержка «взгляда вперёд» ([`look_ahead_delay_of_armed_path`]). Всегда в пределах [`VIDEO_STOP_TAIL_WORST_CASE`].
pub fn stop_tail_limit_of_armed_path(spec: &VideoArmSpec) -> Duration {
    VIDEO_STOP_TAIL_STALL.saturating_add(look_ahead_delay_of_armed_path(spec))
}

/// На сколько стабилизатор придерживает кадр взведённого пути: большее из бюджета режима и глубины окна в периодах
/// камеры (глубина — целое число кадров, и она может чуть превышать бюджет). Без стабилизации — нуль.
pub fn look_ahead_delay_of_armed_path(spec: &VideoArmSpec) -> Duration {
    match spec.stabilization {
        StabilizationRequest::Off => Duration::ZERO,
        StabilizationRequest::Active(config) => {
            let camera_period = longer_of(frame_period(spec.fps), FASTEST_ASSUMED_CAMERA_PERIOD);
            let frames = u32::try_from(config.look_ahead_frames).unwrap_or(u32::MAX);
            let by_budget = config.latency_budgets.for_mode(config.mode);
            let delay = longer_of(by_budget, camera_period.saturating_mul(frames));
            // Верхняя граница: спецификацию проверяет приложение, но худший случай рассчитан лишь до потолков.
            shorter_of(delay, VIDEO_LOOK_AHEAD_WORST_DELAY)
        }
    }
}

/// Период кадра при частоте `fps`, округлённый ВВЕРХ до наносекунды: срок лучше на наносекунду длиннее, чем короче.
const fn frame_period(fps: VideoFps) -> Duration {
    let fps = fps.as_u32() as u64;
    Duration::from_nanos(1_000_000_000_u64.div_ceil(fps))
}

/// Большая из двух длительностей (`Ord::max` не `const`).
const fn longer_of(first: Duration, second: Duration) -> Duration {
    if first.as_nanos() >= second.as_nanos() {
        first
    } else {
        second
    }
}

/// Меньшая из двух длительностей.
const fn shorter_of(first: Duration, second: Duration) -> Duration {
    if first.as_nanos() <= second.as_nanos() {
        first
    } else {
        second
    }
}

#[cfg(test)]
mod tests {
    use video_contract::{StabilizationMode, VideoSourceFrame};
    use video_stabilization::StabilizationLatencyBudgets;

    use super::*;
    use crate::viewfinder::{
        DualCamArm, StabilizationMarginCells, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent,
        VideoStabilizationAttachConfig,
    };

    fn spec_with(fps: VideoFps, stabilization: StabilizationRequest) -> VideoArmSpec {
        VideoArmSpec {
            target_extent: VideoProbeTargetExtent {
                width: 1920,
                height: 1080,
            },
            source_frame: VideoSourceFrame::MatchesFile,
            fps,
            color_mode: VideoProbeColorMode::Sdr8,
            chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
            stab_margin_cells: StabilizationMarginCells::NONE,
            stabilization,
            dual_cam: DualCamArm::Off,
            framing: video_stabilization::FramingPolicy::FullFieldOfView,
        }
    }

    fn active(mode: StabilizationMode, look_ahead_frames: usize) -> StabilizationRequest {
        StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode,
            look_ahead_frames,
            latency_budgets: StabilizationLatencyBudgets::DEFAULT,
            ..VideoStabilizationAttachConfig::default()
        })
    }

    #[test]
    fn the_worst_case_is_the_worst_tail_followed_by_the_step_drain() {
        // Худшая задержка окна: 12 кадров на 24 к/с (500 мс) дольше потолка бюджета (200 мс). Период округлён вверх, поэтому
        // числа лежат в пределах микросекунд над круглыми.
        let within_a_microsecond_above =
            |actual: Duration, round: Duration| actual >= round && actual < round + Duration::from_micros(1);
        assert!(within_a_microsecond_above(
            VIDEO_LOOK_AHEAD_WORST_DELAY,
            Duration::from_millis(500)
        ));
        assert!(within_a_microsecond_above(
            VIDEO_STOP_TAIL_WORST_CASE,
            Duration::from_millis(700)
        ));
        assert!(within_a_microsecond_above(
            VIDEO_TEARDOWN_WORST_CASE,
            Duration::from_millis(2_700)
        ));
        assert!(VIDEO_TEARDOWN_WORST_CASE > VIDEO_STEP_DRAIN_TIMEOUT);
        assert!(VIDEO_TEARDOWN_WORST_CASE > VIDEO_STOP_TAIL_STALL);
    }

    #[test]
    fn a_path_without_stabilization_keeps_the_base_tail_deadline() {
        let spec = spec_with(VideoFps::Fps60, StabilizationRequest::Off);
        assert_eq!(stop_tail_limit_of_armed_path(&spec), VIDEO_STOP_TAIL_STALL);
    }

    #[test]
    fn the_deadline_is_the_base_plus_the_look_ahead_delay_of_the_mode_and_the_camera_rate() {
        // Horizon на 30 к/с: окно 4 кадра по 33,3 мс = 133 мс против бюджета режима; срок длиннее базовых 200 мс.
        let spec = spec_with(VideoFps::Fps30, active(StabilizationMode::Horizon, 4));
        let delay = look_ahead_delay_of_armed_path(&spec);
        assert!(delay >= Duration::from_millis(133), "{delay:?}");
        assert_eq!(stop_tail_limit_of_armed_path(&spec), VIDEO_STOP_TAIL_STALL + delay);
        // Файл 60 к/с, но камера не быстрее 30: глубина окна считается периодом камеры, а не файла.
        let fast_file = spec_with(VideoFps::Fps60, active(StabilizationMode::Horizon, 8));
        let delay = look_ahead_delay_of_armed_path(&fast_file);
        assert!(
            delay >= Duration::from_nanos(266_666_666) && delay < Duration::from_millis(267),
            "8 кадров по 33,3 мс: {delay:?}"
        );
    }

    #[test]
    fn no_armed_path_exceeds_the_published_worst_case() {
        let deepest = spec_with(VideoFps::Fps24, active(StabilizationMode::Action, usize::MAX));
        assert_eq!(stop_tail_limit_of_armed_path(&deepest), VIDEO_STOP_TAIL_WORST_CASE);
    }
}
