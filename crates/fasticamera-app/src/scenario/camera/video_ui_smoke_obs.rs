//! Наблюдение одного тика сценария `video`: экран, движок камеры, видеопуть рендера, журнал файлов.
//!
//! Шаги (`video_ui_smoke_steps*.rs`) не ходят за состоянием сами: они получают готовый [`TickObs`] и чистые
//! функции вердиктов над ним. Поэтому каждый вердикт проверяется юнит-тестом на искусственном наблюдении —
//! телефон для этого не нужен.

use std::time::Instant;

use camera_contract::ids::LensFacing;
use camera_screen::CameraPresence;
use render_loop::viewfinder::{
    VideoPathPhase, VideoProbeColorMode, VideoProbeCommandOutcome, VideoProbeSinkDiagnostics, VideoProbeTargetExtent,
    VideoViewAssistMode,
};
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::SurfaceSize;

use super::video_budget_obs::MeasureObs;
use super::video_ui_smoke_view::VideoUiView;
use super::zoom_views::EngineView;
use crate::camera_screen_effects::EffectCounters;
use crate::camera_screen_source::{ScreenReport, ScreenStateSnapshot};
use crate::camera_screen_video::VideoIntentCounters;
use crate::gpu_services::RenderObservation;

/// Срез отчёта экрана: снимок состояния и счётчики исходов видеокоманд рекордера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSlice {
    pub state: ScreenStateSnapshot,
    /// Камера глазами экрана (`Live` — картинка идёт).
    pub presence: CameraPresence,
    /// Исходы команд рекордера: `accepted` / `refused` / `failed` растут по настоящим ответам службы записи.
    pub video: VideoIntentCounters,
}

impl ScreenSlice {
    pub fn of(report: &ScreenReport) -> Self {
        Self::from_parts(report.state, report.presence, &report.effects)
    }

    fn from_parts(state: ScreenStateSnapshot, presence: CameraPresence, effects: &EffectCounters) -> Self {
        Self {
            state,
            presence,
            video: effects.video,
        }
    }
}

/// Видеопуть рендера глазами сценария (срез [`VideoProbeSinkDiagnostics`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeObs {
    /// Фаза пути: `Disarmed / Armed / Recording / StoppingAtBoundary`.
    pub phase: VideoPathPhase,
    /// Сколько раз путь пересобирался (взвод с новой спецификацией). Рост при нажатии `Record` — ошибка.
    pub path_builds: u64,
    /// Кадры фронталки, записанные вторично (50/60 → 30 с удвоением).
    pub front_doubled_frames: u64,
    /// Цветовой режим взведённого пути.
    pub color_mode: Option<VideoProbeColorMode>,
    /// Размер кадра взведённого пути — выход единой видеоцепочки (`video_output_extent`).
    ///
    /// Берётся именно выход цепочки, а не `target_extent` кодера: рендер сообщает размер кодера только после
    /// подключения кодера (`Record`), а во взведённом превью без кодера известен лишь выход цепочки. В записи
    /// это тот же размер — кодер получает ровно выход цепочки.
    pub extent: Option<VideoProbeTargetExtent>,
    /// Режим экранного `View Assist`, который сейчас рисует рендер.
    pub view_assist: VideoViewAssistMode,
    /// Кодер подключён и получает кадры.
    pub encoder_attached: bool,
    /// Запись на паузе (кадры идут, кодеру не отдаются).
    pub paused: bool,
    /// Кадры, скомпонованные в кодер (растёт, пока запись идёт).
    pub frames_composed: u64,
    /// Исход последней команды видеофото в рендере (`None` — команда рендеру не доходила). Заполняет
    /// [`Self::from_render`]: журнал команд лежит в статусе потока, а не в диагностике пробы.
    pub capture_still: Option<VideoProbeCommandOutcome>,
}

impl ProbeObs {
    /// Срез диагностики пробы рендера.
    pub fn of(probe: &VideoProbeSinkDiagnostics) -> Self {
        Self {
            phase: probe.phase,
            path_builds: probe.video_path_builds,
            front_doubled_frames: probe.front_doubled_frames,
            color_mode: probe.color_mode,
            extent: probe.video_output_extent,
            view_assist: probe.view_assist,
            encoder_attached: probe.active,
            paused: probe.paused,
            frames_composed: probe.frames_composed,
            capture_still: None,
        }
    }

    /// Срез из наблюдения рендера; `None` — рендер недоступен или видоискателя нет.
    pub fn from_render(observation: &RenderObservation) -> Option<Self> {
        match observation {
            RenderObservation::Live { status, .. } => status.backend.viewfinder.as_ref().map(|viewfinder| Self {
                capture_still: status.video_probe_commands.last_capture_still.clone(),
                ..Self::of(&viewfinder.video_probe)
            }),
            RenderObservation::Unavailable { .. } => None,
        }
    }
}

/// Всё, что сценарий знает о мире на этом тике.
#[derive(Debug, Clone)]
pub struct TickObs {
    pub screen: ScreenSlice,
    /// Наблюдение видео-интерфейса (`None` — отчёт экрана его не публикует, см. [`video_ui_of`]).
    pub ui: Option<VideoUiView>,
    pub engine: EngineView,
    /// Сколько раз движок конфигурировал сессию камеры за жизнь процесса.
    pub sessions_configured: u64,
    /// Частота потока текущей сессии камеры, к/с.
    pub stream_fps: Option<u32>,
    /// Какой стороной смотрит активная камера движка.
    pub engine_facing: Option<LensFacing>,
    pub probe: Option<ProbeObs>,
    /// Срез рендера для замера бюджета (`video-budget`); сценарий `video` его не снимает (`None`).
    pub measure: Option<MeasureObs>,
    /// URI записанных роликов ЭТОГО прогона (по порядку записи).
    pub clip_uris: Vec<String>,
    /// URI видео-фото ЭТОГО прогона.
    pub still_uris: Vec<String>,
    /// Экран показывает живую картинку активной камеры.
    pub shows_live: bool,
    pub surface: Option<SurfaceSize>,
    pub now: Instant,
    pub ts: MonotonicNanos,
    /// Момент тика на шкале меток сенсора и журнала (`CLOCK_BOOTTIME` часов приложения); `None` — часы не
    /// прочитались.
    pub boottime_ns: Option<i64>,
}

/// Наблюдение видео-интерфейса из отчёта экрана (`ScreenReport::video_ui`, снимается при каждой публикации
/// отчёта). `None` не бывает: тип оставлен `Option`, чтобы шаги честно падали с [`VIDEO_UI_MISSING`], если
/// когда-нибудь наблюдение уберут из отчёта.
pub fn video_ui_of(report: &ScreenReport) -> Option<VideoUiView> {
    Some(report.video_ui.clone())
}

/// Текст отказа шага, которому нужно наблюдение, а его нет.
pub const VIDEO_UI_MISSING: &str =
    "отчёт экрана не публикует video_ui (хук ScreenReport::video_ui не подключён): шаг не может ничего доказать";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_slice_copies_the_counters_the_steps_judge_by() {
        let diagnostics = VideoProbeSinkDiagnostics {
            phase: VideoPathPhase::Armed,
            video_path_builds: 4,
            front_doubled_frames: 7,
            active: true,
            paused: true,
            frames_composed: 99,
            ..VideoProbeSinkDiagnostics::default()
        };
        let probe = ProbeObs::of(&diagnostics);
        assert_eq!(probe.phase, VideoPathPhase::Armed);
        assert_eq!(probe.path_builds, 4);
        assert_eq!(probe.front_doubled_frames, 7);
        assert!(probe.encoder_attached && probe.paused);
        assert_eq!(probe.frames_composed, 99);
    }

    /// Ровно то, что рендер телефона отдаёт во взведённом превью без кодера: выход цепочки известен,
    /// размер кодера — ещё нет. Сверка «превью = запись» обязана видеть размер пути уже здесь
    /// (на телефоне 09.12 smoke `video` ждал 20 с и падал «размер взведённого пути None»).
    #[test]
    fn an_armed_preview_without_an_encoder_reports_the_chain_output_as_the_path_size() {
        let chain_output = VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        };
        let diagnostics = VideoProbeSinkDiagnostics {
            phase: VideoPathPhase::Armed,
            video_output_extent: Some(chain_output),
            target_extent: None,
            ..VideoProbeSinkDiagnostics::default()
        };
        let probe = ProbeObs::of(&diagnostics);
        assert_eq!(probe.extent, Some(chain_output));
    }
}
