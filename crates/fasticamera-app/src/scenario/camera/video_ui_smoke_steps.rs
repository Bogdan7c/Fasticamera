//! Каркас шагов сценария `video`: команды экрану, опрос шага и чистые вердикты над наблюдением тика.
//!
//! Правило сценария: шаг НИКОГДА не объявляет себя пройденным сам. Шаг возвращает [`Poll::Done`] только когда
//! вердикт, посчитанный по наблюдаемому состоянию (экран, движок, рендер, журнал файлов), сошёлся; иначе он ждёт,
//! а по таймауту или явному расхождению возвращает [`Poll::Fail`] с причиной. Все вердикты здесь — чистые функции
//! над [`TickObs`], каждая покрыта парой тестов «сходится / расходится».

use std::time::{Duration, Instant};

use camera_screen::ScreenAction;
use render_loop::viewfinder::{GpuWorkSuppression, VideoPathPhase, VideoProbeColorMode};
use shell_contract::touch::TouchPhase;
use video_contract::VideoColorProfile;

use super::video_ui_smoke_clips::{ClipExpectation, ClipRecord, expectation_of};
use super::video_ui_smoke_obs::{ProbeObs, TickObs, VIDEO_UI_MISSING};
use super::video_ui_smoke_view::VideoUiView;
use crate::camera_screen_source::{ShutterActivity, ZoomView};

/// Сколько шаг ждёт одну свою стадию, прежде чем провалиться (запись и перенастройка камеры — секунды).
pub const STAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// Допуск совпадения коэффициента зума с целевым, в тысячных (`2000` = 2×).
pub const ZOOM_REACHED_TOLERANCE_MILLI: u32 = 60;
/// Минимальное смещение центра PiP по любой оси после перетаскивания (доля кадра).
pub const PIP_MIN_MOVE_FRACTION: f32 = 0.05;
/// Пауза между касаниями жеста: один образец на тик не чаще этого, чтобы жест распознался как жест.
pub const TOUCH_STEP_GAP: Duration = Duration::from_millis(40);

/// Просьба шага к потоку рендера (не к экрану): сценарий замера `video-budget` ставит маску подавления работ и
/// начинает окно замера. Сценарий `video` их не выдаёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderRequest {
    /// Начать новое окно замера видеопути (сводки обнуляются, номер окна растёт на 1).
    StartTimingWindow,
    /// Подавлять ровно эти работы GPU (маска целиком, `NONE` снимает подавление).
    SuppressGpuWork(GpuWorkSuppression),
}

/// Команды, которые шаг кладёт на этом тике.
///
/// Порядок доставки: СНАЧАЛА просьбы рендеру, потом действия экрана и касания. Так «начать окно» и «нажать Record»
/// в одном тике дают окно, начатое раньше нажатия (сценарий замера всё равно ждёт подтверждения окна по статусу).
#[derive(Debug, Default)]
pub struct Cmds {
    /// Действия экрана (то, что выдают кнопки и строки).
    pub actions: Vec<ScreenAction>,
    /// Образцы касания пальца 0: фаза и точка как доли поверхности `(x, y)`.
    pub touches: Vec<(TouchPhase, (f64, f64))>,
    /// Просьбы потоку рендера.
    pub render: Vec<RenderRequest>,
}

/// Итог опроса шага на одном тике.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    /// Условие ещё не наступило.
    Wait,
    /// Шаг доказан наблюдением; текст — что именно сошлось.
    Done(String),
    /// Шаг опровергнут наблюдением.
    Fail(String),
}

/// Шаг сценария.
pub trait SmokeStep: Send {
    fn name(&self) -> &'static str;
    /// Название текущей стадии (попадает в причину таймаута).
    fn stage(&self) -> String;
    /// Сколько шаг ждёт одну свою стадию, прежде чем провалиться. Шаг, у которого стадия законно длится дольше
    /// ([`STAGE_TIMEOUT`]), — например, «держим запись 60 секунд» — переопределяет срок.
    fn stage_timeout(&self) -> Duration {
        STAGE_TIMEOUT
    }
    /// Один опрос: смотрит наблюдение, кладёт команды. Возвращает вердикт шага.
    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll;
    /// Ролики, записанные шагом (после [`Poll::Done`]).
    fn clips(&self) -> Vec<ClipRecord> {
        Vec::new()
    }
}

/// Наблюдение видео-интерфейса или причина, по которой его нет.
pub fn need_ui(obs: &TickObs) -> Result<&VideoUiView, String> {
    obs.ui.as_ref().ok_or_else(|| VIDEO_UI_MISSING.to_owned())
}

/// Видеопуть рендера или причина, по которой его нет.
pub fn need_probe(obs: &TickObs) -> Result<&ProbeObs, String> {
    obs.probe
        .as_ref()
        .ok_or_else(|| "рендер не отдал диагностику видеопути".to_owned())
}

/// Режим цвета видеопути, который обязан соответствовать цветовому профилю плана.
fn color_mode_matches(mode: Option<VideoProbeColorMode>, color: VideoColorProfile) -> bool {
    matches!(
        (mode, color),
        (Some(VideoProbeColorMode::Sdr8), VideoColorProfile::Sdr8Rec709)
            | (Some(VideoProbeColorMode::Hlg10), VideoColorProfile::Hdr10Hlg)
            | (Some(VideoProbeColorMode::Pq10 { .. }), VideoColorProfile::Hdr10Pq)
            | (Some(VideoProbeColorMode::LogAcescct10), VideoColorProfile::LogAcescct)
    )
}

/// Взведённый путь совпадает с планом: фаза `Armed`, размер и цвет кадра пути, частота потока камеры.
///
/// Это и есть «превью `VIDEO` = запись»: пока кодера нет, цепочка уже собрана под формат, который запишется.
pub fn armed_spec_verdict(probe: &ProbeObs, ui: &VideoUiView, stream_fps: Option<u32>) -> Result<(), String> {
    if probe.phase != VideoPathPhase::Armed {
        return Err(format!("видеопуть не взведён: phase={:?}", probe.phase));
    }
    let (width, height) = ui.pill.effective_resolution.dimensions();
    match probe.extent {
        Some(extent) if extent.width == width && extent.height == height => {}
        other => {
            return Err(format!(
                "размер взведённого пути {other:?}, плашка обещает {width}x{height}"
            ));
        }
    }
    if !color_mode_matches(probe.color_mode, ui.live.color) {
        return Err(format!(
            "цвет взведённого пути {:?}, в живых настройках {:?}",
            probe.color_mode, ui.live.color
        ));
    }
    let planned_fps = ui.pill.effective_fps.as_u32();
    if stream_fps != Some(planned_fps) {
        return Err(format!(
            "камера снимает {stream_fps:?} к/с, плашка обещает {planned_fps}"
        ));
    }
    Ok(())
}

/// Счётчики на момент нажатия `Record`: от них считаются приращения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartBaseline {
    pub sessions_configured: u64,
    pub path_builds: u64,
    pub commands_accepted: u64,
    pub commands_refused: u64,
    pub commands_failed: u64,
}

impl StartBaseline {
    pub fn of(obs: &TickObs, probe: &ProbeObs) -> Self {
        let video = &obs.screen.video;
        Self {
            sessions_configured: obs.sessions_configured,
            path_builds: probe.path_builds,
            commands_accepted: video.accepted,
            commands_refused: video.refused,
            commands_failed: video.failed,
        }
    }
}

/// Вердикт старта записи.
#[derive(Debug, PartialEq, Eq)]
pub enum StartVerdict {
    /// Запись ещё не пошла.
    Waiting,
    /// Запись идёт; перенастройки камеры и пересборки пути нажатие не вызывало.
    Recording,
    /// Старт опровергнут: отказ рекордера, перенастройка камеры или пересборка пути.
    Failed(String),
}

/// Запись началась так, как обещает «armed preview»: кодер только ПРИКРЕПИЛСЯ.
///
/// * рекордер принял команду (`accepted` вырос), отказов и сбоев нет;
/// * экран, рекордер и видеопуть согласны, что запись идёт;
/// * нажатие не конфигурировало камеру (`sessions_configured` не вырос) и не пересобирало путь (`path_builds`).
pub fn start_verdict(base: &StartBaseline, obs: &TickObs) -> StartVerdict {
    let probe = match need_probe(obs) {
        Ok(probe) => probe,
        Err(reason) => return StartVerdict::Failed(reason),
    };
    let video = &obs.screen.video;
    if video.refused > base.commands_refused || video.failed > base.commands_failed {
        return StartVerdict::Failed(format!(
            "рекордер не принял старт: отказов +{}, сбоев +{}",
            video.refused - base.commands_refused,
            video.failed - base.commands_failed
        ));
    }
    let running = obs.screen.state.shutter_activity == ShutterActivity::Recording
        && obs.screen.state.video_recorder_recording
        && probe.phase == VideoPathPhase::Recording
        && probe.encoder_attached;
    if !running {
        return StartVerdict::Waiting;
    }
    if video.accepted <= base.commands_accepted {
        return StartVerdict::Failed(
            "запись идёт, но рекордер не подтвердил команду старта (accepted не вырос)".into(),
        );
    }
    if obs.sessions_configured != base.sessions_configured {
        return StartVerdict::Failed(format!(
            "нажатие Record перенастроило камеру: sessions_configured {} -> {}",
            base.sessions_configured, obs.sessions_configured
        ));
    }
    if probe.path_builds != base.path_builds {
        return StartVerdict::Failed(format!(
            "нажатие Record пересобрало видеопуть: video_path_builds {} -> {}",
            base.path_builds, probe.path_builds
        ));
    }
    StartVerdict::Recording
}

/// Вердикт зума: коэффициент дошёл до цели и отличается от исходного.
pub fn zoom_reached(before_milli: u32, target_milli: u32, now: ZoomView) -> bool {
    let near_target = now.ratio_milli.abs_diff(target_milli) <= ZOOM_REACHED_TOLERANCE_MILLI;
    near_target && !now.gliding && now.ratio_milli.abs_diff(before_milli) > ZOOM_REACHED_TOLERANCE_MILLI
}

/// Стадия записи ролика, которую ведёт [`ClipRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipStage {
    Idle,
    Starting,
    Recording,
    Stopping,
}

/// Общий для шагов-записей помощник: нажать `Record`, дождаться записи, остановить, дождаться файла.
#[derive(Debug)]
pub struct ClipRun {
    step: &'static str,
    stage: ClipStage,
    baseline: Option<StartBaseline>,
    expect: Option<ClipExpectation>,
    clips_before: usize,
    started_at: Option<Instant>,
}

impl ClipRun {
    pub fn new(step: &'static str) -> Self {
        Self {
            step,
            stage: ClipStage::Idle,
            baseline: None,
            expect: None,
            clips_before: 0,
            started_at: None,
        }
    }

    /// Ожидания к файлу, зафиксированные при нажатии `Record` (нужны тестам).
    #[cfg(test)]
    pub fn expectation(&self) -> Option<&ClipExpectation> {
        self.expect.as_ref()
    }

    /// Нажимает `Record`, ЕСЛИ путь взведён под план: фиксирует счётчики, ожидания к файлу и кладёт нажатие.
    /// `Ok(true)` — нажато; `Ok(false)` — путь ещё не взведён, подождать; `Err` — план и путь расходятся
    /// окончательно (нет наблюдения).
    pub fn press_when_armed(&mut self, obs: &TickObs, cmds: &mut Cmds, max_fps: Option<u32>) -> Result<bool, String> {
        let ui = need_ui(obs)?;
        let probe = need_probe(obs)?;
        if armed_spec_verdict(probe, ui, obs.stream_fps).is_err() || !obs.shows_live {
            return Ok(false);
        }
        self.baseline = Some(StartBaseline::of(obs, probe));
        self.expect = Some(expectation_of(self.step, &ui.live, &ui.pill, max_fps));
        self.clips_before = obs.clip_uris.len();
        cmds.actions.push(ScreenAction::ShutterTapped { at: obs.ts });
        self.stage = ClipStage::Starting;
        Ok(true)
    }

    /// Ждёт старт записи. `Ok(true)` — запись идёт (и нажатие её не перенастраивало).
    pub fn recording_started(&mut self, obs: &TickObs) -> Result<bool, String> {
        let Some(baseline) = self.baseline else {
            return Err("запись не начиналась: нет базовых счётчиков".to_owned());
        };
        match start_verdict(&baseline, obs) {
            StartVerdict::Waiting => Ok(false),
            StartVerdict::Failed(reason) => Err(reason),
            StartVerdict::Recording => {
                if self.stage == ClipStage::Starting {
                    self.stage = ClipStage::Recording;
                    self.started_at = Some(obs.now);
                }
                Ok(true)
            }
        }
    }

    /// Сколько роликов было в журнале на момент нажатия `Record` (от него считается «появился новый»).
    pub fn clips_before(&self) -> usize {
        self.clips_before
    }

    /// Сколько уже идёт запись (для «подержать»).
    pub fn recorded_for(&self, now: Instant) -> Duration {
        self.started_at
            .map_or(Duration::ZERO, |started| now.saturating_duration_since(started))
    }

    /// Нажимает стоп.
    pub fn press_stop(&mut self, obs: &TickObs, cmds: &mut Cmds) {
        cmds.actions.push(ScreenAction::ShutterTapped { at: obs.ts });
        self.stage = ClipStage::Stopping;
    }

    /// Ждёт файл: затвор в покое, путь снова взведён (превью живо), в журнале появился НОВЫЙ ролик.
    pub fn saved_clip(&self, obs: &TickObs) -> Option<ClipRecord> {
        if self.stage != ClipStage::Stopping {
            return None;
        }
        let back_to_armed = obs
            .probe
            .as_ref()
            .is_some_and(|probe| probe.phase == VideoPathPhase::Armed && !probe.encoder_attached);
        let idle = obs.screen.state.shutter_activity == ShutterActivity::Idle;
        if !(idle && back_to_armed && obs.clip_uris.len() > self.clips_before) {
            return None;
        }
        Some(ClipRecord {
            uri: obs.clip_uris[self.clips_before].clone(),
            expect: self.expect.clone()?,
        })
    }
}

#[cfg(test)]
#[path = "video_ui_smoke_steps_tests.rs"]
mod tests;
