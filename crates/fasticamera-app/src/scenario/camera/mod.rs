//! Smoke-сценарии камеры (сессия 04): каталог, подтверждение частоты через NDK, вытеснение.
//!
//! * [`CameraCatalogScenario`] — `camera-catalog`: каталог камер и снимок диагностики бэкенда;
//! * [`CameraStreamScenario`] — `camera-stream`: шаги «открыть → поток → замер частоты по меткам сенсора»;
//! * [`CameraEvictScenario`] — `camera-evict` (только `debug-scenarios`): вытеснение системной камерой;
//! * [`CameraRawStreamScenario`] — `raw-stream`, `raw-stream-endurance` и (только `debug-scenarios`)
//!   `raw-stream-cpu-probe`: поток RAW-кадров камеры до экрана без копий (сессия 05).
//! * сессия 07 (видоискатель с ISP на GPU): [`ViewfinderSmokeScenario`] — `viewfinder`,
//!   [`ViewfinderLatencyScenario`] — `viewfinder-latency`, [`ViewfinderStageBudgetScenario`] —
//!   `viewfinder-stage-budget` (таблица решения 45), [`ViewfinderEnduranceScenario`] —
//!   `viewfinder-endurance` (10 минут), [`VideoHeadroomScenario`] — `video-headroom-bench` (V4).
//!   Общий запуск — `viewfinder_session`, числа — `viewfinder_metrics`.
//! * сессия 08: [`ThreeAScenario`] — `3a` (тап, ручная экспозиция, EV, блокировка, брекетинг; шаги — `three_a_steps*`,
//!   вердикт — `three_a_verdict`).
//! * сессия 08c: [`AeTraceScenario`] — `ae-trace` (ряд нашего AE по ступенькам света; расписание — `ae_trace_plan`,
//!   запись — `ae_trace_run`, разбор — `ae_trace_analysis`/`_steps`/`_stats`, вердикт — `ae_trace_verdict`).
//! * сессия 11: [`GlassScenario`] — `glass` (стекло поверх видоискателя; отчёт и вердикт — `glass_report`).
//! * сессия 12: [`ScreenScenario`] — `screen` (экран камеры iOS, на котором скрипт делает касания; шаги — `screen_steps`,
//!   исполнитель — `screen_runner`, вердикт — `screen_report`). С `KeepRunning`.
//! * сессия 13b: [`StandbyScenario`] — `standby` (тёплая вторая камера: повышение обменом ролей без переоткрытия, частота обеих
//!   камер, одна открытая камера после отпуска; намерения кладёт сам сценарий; шаги — `standby_runner`, вердикт — `standby_verdict`).
//! * сессия 13: [`ZoomScenario`] — `zoom` (переключение объективов и зум на настоящем экране, без чёрных кадров; план —
//!   `zoom_plan`, исполнитель — `zoom_runner`, разборы — `zoom_record`, вердикт — `zoom_verdict`). Тоже `KeepRunning`.
//!
//! * сессия 14: [`CaptureScenario`] — `capture` (снимок на настоящем экране: один HEIF, HEIF + DNG, серия из 10 быстрых нажатий; файлы
//!   проверяет и удаляет скрипт ПК по адресам из строки результата; план — `capture_plan`, исполнитель — `capture_runner`/`capture_burst`,
//!   отчёт — `capture_report`, вердикт — `capture_verdict`). Тоже `KeepRunning`.
//!
//! Устройство каждого сценария одинаково: логика движется по тикам маршрутизатора (ничего не
//! блокируется), отчёт — отдельные `Serialize`-структуры (`*_report.rs`), вердикт — чистая функция
//! `evaluate_*` с тестами на каждое правило. Общее — `progress` (дедлайны, журнал событий) и
//! `engine_watch` (что считать отказом движка).

mod ae_trace;
mod ae_trace_analysis;
mod ae_trace_observation;
mod ae_trace_plan;
mod ae_trace_prompts;
mod ae_trace_report;
mod ae_trace_run;
mod ae_trace_series;
mod ae_trace_stats;
mod ae_trace_steps;
#[cfg(test)]
mod ae_trace_test_support;
mod ae_trace_verdict;
mod backend_summary;
mod capture;
mod capture_burst;
mod capture_flash_record;
mod capture_frame_timing;
mod capture_observation;
mod capture_plan;
mod capture_render_still;
mod capture_report;
mod capture_runner;
#[cfg(test)]
mod capture_test_support;
mod capture_verdict;
mod catalog;
mod catalog_report;
pub(in crate::scenario) mod detail;
mod engine_watch;
#[cfg(feature = "debug-scenarios")]
mod evict;
#[cfg(any(test, feature = "debug-scenarios"))]
mod evict_report;
// Демо-сцена стекла (сессия 11) и сценарий `glass` на ней. `pub(crate)`: её конфиг — часть
// `camera.scenarios.glass` (`glass_scenario_config`).
mod frame_statistics_report;
mod glass;
mod glass_report;
pub(crate) mod glass_showcase;
mod look_report;
mod operator_prompt_log;
mod pipeline_variants_report;
mod progress;
mod raw_stream;
mod raw_stream_deltas;
mod raw_stream_report;
mod raw_stream_samples;
pub(in crate::scenario) mod result_budget;
mod screen;
mod screen_expect;
mod screen_gesture;
mod screen_probe;
mod screen_report;
mod screen_runner;
mod screen_sensor_point;
mod screen_steps;
mod screen_white_check;
mod stage_budget_apply;
mod stage_budget_look;
mod stage_budget_scope_page;
mod stage_budget_states;
mod stage_budget_surface;
mod stage_budget_surface_report;
mod stage_budget_window;
mod standby;
mod standby_config;
mod standby_plan;
mod standby_report;
mod standby_runner;
#[cfg(test)]
mod standby_test_support;
mod standby_verdict;
mod standby_views;
mod stream;
mod stream_report;
mod three_a;
mod three_a_lock_prompts;
mod three_a_own_ae;
mod three_a_report;
mod three_a_results;
mod three_a_steps;
mod three_a_steps_bracket;
mod three_a_steps_exposure;
mod three_a_steps_focus;
mod three_a_verdict;
mod video_audio_profiles;
mod video_budget;
mod video_budget_actions;
mod video_budget_control;
mod video_budget_denoiser;
mod video_budget_hint_report;
mod video_budget_measurement;
mod video_budget_obs;
mod video_budget_record;
mod video_budget_report;
mod video_budget_sensor_rate;
mod video_budget_stabilizer;
mod video_budget_steps;
#[cfg(test)]
mod video_budget_test_support;
mod video_budget_three_a;
mod video_budget_timing_report;
mod video_budget_verdict;
mod video_color_profiles;
mod video_dual_cam;
mod video_dual_cam_plan;
mod video_headroom;
mod video_headroom_report;
mod video_lens_flip;
mod video_lens_flip_plan;
mod video_pool_reserve;
mod video_probe;
mod video_probe_ab;
mod video_probe_report;
mod video_probe_telemetry;
mod video_probe_verdict;
mod video_record_core;
mod video_render_integrity;
mod video_stab;
mod video_storage_otg;
mod video_storage_otg_report;
mod video_ui_smoke;
mod video_ui_smoke_clips;
mod video_ui_smoke_obs;
mod video_ui_smoke_report;
mod video_ui_smoke_runner;
mod video_ui_smoke_stage_text;
mod video_ui_smoke_steps;
mod video_ui_smoke_steps_record;
mod video_ui_smoke_steps_settings;
#[cfg(test)]
mod video_ui_smoke_test_support;
pub(crate) mod video_ui_smoke_view;
mod viewfinder_endurance;
mod viewfinder_endurance_report;
mod viewfinder_latency;
mod viewfinder_latency_report;
mod viewfinder_latency_verdict;
mod viewfinder_metrics;
mod viewfinder_minutes;
mod viewfinder_pacing_report;
pub(crate) mod viewfinder_session;
mod viewfinder_smoke;
mod viewfinder_smoke_report;
mod viewfinder_stage_budget;
mod viewfinder_stage_budget_report;
mod viewfinder_tuning_report;
mod white_balance_report;
mod zoom;
mod zoom_home;
mod zoom_plan;
mod zoom_presented;
mod zoom_record;
mod zoom_report;
mod zoom_reveal;
mod zoom_runner;
mod zoom_seamless;
mod zoom_seamless_fingers;
mod zoom_seamless_record;
mod zoom_seamless_verdict;
#[cfg(test)]
mod zoom_test_support;
mod zoom_tick;
mod zoom_verdict;
mod zoom_views;

use super::observing::ObservingScenario;
use crate::raw_stream_scenario_config::RawStreamRunKind;

pub use ae_trace::AeTraceScenario;
pub use capture::CaptureScenario;
pub use catalog::CameraCatalogScenario;
#[cfg(feature = "debug-scenarios")]
pub use evict::CameraEvictScenario;
pub use glass::GlassScenario;
pub use raw_stream::CameraRawStreamScenario;
pub use screen::ScreenScenario;
pub use standby::StandbyScenario;
pub use standby_config::{StandbyScenarioConfig, StandbyScenarioConfigError};
pub use stream::CameraStreamScenario;
pub use three_a::ThreeAScenario;
pub use video_audio_profiles::{VideoAudioProfilesScenario, VideoAudioRunKind};
pub use video_budget::VideoBudgetScenario;
pub use video_color_profiles::VideoColorProfilesScenario;
pub use video_dual_cam::VideoDualCamScenario;
pub use video_headroom::VideoHeadroomScenario;
pub use video_lens_flip::VideoLensFlipScenario;
pub use video_probe::VideoProbeScenario;
pub use video_record_core::{VideoRecordCoreKind, VideoRecordCoreScenario};
pub use video_stab::{VideoStabRunKind, VideoStabScenario};
pub use video_storage_otg::VideoStorageOtgScenario;
pub use video_ui_smoke::VideoUiSmokeScenario;
pub use viewfinder_endurance::ViewfinderEnduranceScenario;
pub use viewfinder_latency::ViewfinderLatencyScenario;
pub use viewfinder_smoke::ViewfinderSmokeScenario;
pub use viewfinder_stage_budget::ViewfinderStageBudgetScenario;
pub use zoom::ZoomScenario;

/// Какой из сценариев камеры. Реестр сценариев (`Scenario`) знает только этот тип, а не каждый
/// сценарий камеры по отдельности: `scenario/mod.rs` не раздувается с каждым новым сценарием.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraScenario {
    Catalog,
    Stream,
    /// `raw-stream`: минутный замер цепочки «камера -> лизинг -> рендер -> экран».
    RawStream,
    /// `raw-stream-endurance`: то же на пять минут (критерий выхода сессии 05).
    RawStreamEndurance,
    /// Только отладочная сборка: доказывает, что счётчик CPU-копий живой (копирует кадры нарочно).
    #[cfg(feature = "debug-scenarios")]
    RawStreamCpuProbe,
    /// `viewfinder`: минута продуктового видоискателя с ISP (сессия 07).
    Viewfinder,
    /// `viewfinder-latency`: задержка при политиках линии кадра `Preferred` / `NearestFeasible`.
    ViewfinderLatency,
    /// `viewfinder-stage-budget`: таблица «стадия → мс GPU → мА» (решение 45).
    ViewfinderStageBudget,
    /// `viewfinder-endurance`: 10 минут продуктового видоискателя, поиск троттлинга.
    ViewfinderEndurance,
    /// `video-headroom-bench`: стенд запаса под видео (V4), 16:9@60 и экран 120 Гц.
    VideoHeadroomBench,
    /// `video-probe`: измерительная проба записи видео 4K60 HLG10/SDR8 + звук (сессия 06a).
    VideoProbe,
    /// `video-record-matrix`: матрица разрешений/FPS/кодеков + HLG10 на OnePlus 11 (сессия 02).
    VideoRecordMatrix,
    /// `video-record-pause-still`: Pause/Resume + фото во время записи (HEIF/JPEG, сессия 02).
    VideoRecordPauseStill,
    /// `video-record-interrupt`: принудительное прерывание с сохранением `moov` (сессия 02).
    VideoRecordInterrupt,
    /// `video-record-sound-check`: проверка звука старта/стопа и тихой хаптики (сессия 02).
    VideoRecordSoundCheck,
    /// `video-color-profiles`: 4K60 HLG10, PQ10 и ACEScct10 (FlatLog + Rec709Preview View Assist, сессия 03).
    VideoColorProfiles,
    /// `video-audio-profiles`: `Vendor AAC (.mp4)`, `OwnDsp AAC (.mp4)`, `OwnDsp WAV 24/16 (.mov)`, `A1`/`VD13`/`VA5` (сессия 04).
    VideoAudioProfiles,
    /// `video-audio-clap`: запись 2 клипов с хлопком для замера синхрона `|audio − video| <= 15 мс` (сессия 04).
    VideoAudioClap,
    /// `video-storage-otg`: `DCIM/Camera` MediaStore, переключатель `.mp4` муксеров (`VD22`), префлайт/прямая запись USB OTG (сессия 05).
    VideoStorageOtg,
    /// `video-stab-probe`: живая GPU-стабилизация, `4:3@60`, `look-ahead = 5` + `flush()`, `OIS=ON/OFF`, `Horizon` (сессия 07).
    VideoStabProbe,
    /// `video-stab-handheld`: удлинённая живая съёмка с рук с подсказками оператору (сессия 07).
    VideoStabHandheld,
    /// `video-lens-flip`: переключение линз `0.6x ↔ 1x`, плавный zoom, `Lock Camera` и `back ↔ front` flip в одном файле (сессия 08).
    VideoLensFlip,
    /// `video-dual-cam`: одновременный поток задней + фронтальной `2304×1728@30`, живой PiP (перемещение/масштаб/свап/форма/зеркало) и холодный `0.6× ↔ 1×` в 1 файл (сессия 09).
    VideoDualCam,
    /// `video`: сквозной дымовой сценарий живого видео-интерфейса (`11-video-settings-ui.md`): поповер, пауза/фото, `Settings → Video ›`, `LOG+WAV`, фронталка, `Dual-Cam PiP`.
    Video,
    /// `video-budget`: одна запись заданной длины через настоящий экран `VIDEO` с отчётом по стадиям и потерям кадров (сессия 11a).
    VideoBudget,
    /// `glass`: стекло поверх живого видоискателя, GPU-время UI и пропуски кадров (сессия 11).
    Glass,
    /// `screen`: экран камеры iOS, касания по плану скрипта, доказательство «тап дошёл до HAL» (сессия 12).
    Screen,
    /// `zoom`: переключение объективов и зум на настоящем экране камеры, без чёрных кадров (сессия 13).
    Zoom,
    /// `capture`: снимок на настоящем экране камеры, HEIF/DNG и серия быстрых нажатий до файла в галерее (сессия 14).
    Capture,
    /// `standby`: тёплая вторая камера, обмен ролей без переоткрытия, частота обеих камер (сессия 13b).
    Standby,
    /// `3a`: автоматика 3A и ручные параметры на живом видоискателе (сессия 08).
    ThreeA,
    /// `ae-trace`: ряд нашего AE по ступенькам света, подтяжка ISP и мерцание (сессия 08c).
    AeTrace,
    /// Только отладочная сборка: запускает системную камеру и отнимает у нас камеру.
    #[cfg(feature = "debug-scenarios")]
    Evict,
    /// `raw-series` (только фича `raw-series`): серия RAW по плану из экстры `raw_series_plan` (denoise 01).
    #[cfg(feature = "raw-series")]
    RawSeries,
}

impl CameraScenario {
    /// Все сценарии камеры этой сборки.
    pub fn available() -> &'static [CameraScenario] {
        &[
            CameraScenario::Catalog,
            CameraScenario::Stream,
            CameraScenario::RawStream,
            CameraScenario::RawStreamEndurance,
            #[cfg(feature = "debug-scenarios")]
            CameraScenario::RawStreamCpuProbe,
            #[cfg(feature = "debug-scenarios")]
            CameraScenario::Evict,
            CameraScenario::Viewfinder,
            CameraScenario::ViewfinderLatency,
            CameraScenario::ViewfinderStageBudget,
            CameraScenario::ViewfinderEndurance,
            CameraScenario::VideoHeadroomBench,
            CameraScenario::VideoProbe,
            CameraScenario::VideoRecordMatrix,
            CameraScenario::VideoRecordPauseStill,
            CameraScenario::VideoRecordInterrupt,
            CameraScenario::VideoRecordSoundCheck,
            CameraScenario::VideoColorProfiles,
            CameraScenario::VideoAudioProfiles,
            CameraScenario::VideoAudioClap,
            CameraScenario::VideoStorageOtg,
            CameraScenario::VideoStabProbe,
            CameraScenario::VideoStabHandheld,
            CameraScenario::VideoLensFlip,
            CameraScenario::VideoDualCam,
            CameraScenario::Video,
            CameraScenario::VideoBudget,
            CameraScenario::ThreeA,
            CameraScenario::AeTrace,
            CameraScenario::Glass,
            CameraScenario::Screen,
            CameraScenario::Zoom,
            CameraScenario::Capture,
            CameraScenario::Standby,
            #[cfg(feature = "raw-series")]
            CameraScenario::RawSeries,
        ]
    }

    /// Те же сценарии в виде записей общего реестра `Scenario`.
    pub fn scenarios() -> impl Iterator<Item = super::Scenario> {
        Self::available().iter().copied().map(super::Scenario::Camera)
    }

    /// Имя для intent-параметра `scenario` и строки результата.
    pub fn name(self) -> &'static str {
        match self {
            CameraScenario::Catalog => "camera-catalog",
            CameraScenario::Stream => "camera-stream",
            CameraScenario::RawStream => "raw-stream",
            CameraScenario::RawStreamEndurance => "raw-stream-endurance",
            #[cfg(feature = "debug-scenarios")]
            CameraScenario::RawStreamCpuProbe => "raw-stream-cpu-probe",
            #[cfg(feature = "debug-scenarios")]
            CameraScenario::Evict => "camera-evict",
            CameraScenario::Viewfinder => "viewfinder",
            CameraScenario::ViewfinderLatency => "viewfinder-latency",
            CameraScenario::ViewfinderStageBudget => "viewfinder-stage-budget",
            CameraScenario::ViewfinderEndurance => "viewfinder-endurance",
            CameraScenario::VideoHeadroomBench => "video-headroom-bench",
            CameraScenario::VideoProbe => "video-probe",
            CameraScenario::VideoRecordMatrix => "video-record-matrix",
            CameraScenario::VideoRecordPauseStill => "video-record-pause-still",
            CameraScenario::VideoRecordInterrupt => "video-record-interrupt",
            CameraScenario::VideoRecordSoundCheck => "video-record-sound-check",
            CameraScenario::VideoColorProfiles => "video-color-profiles",
            CameraScenario::VideoAudioProfiles => "video-audio-profiles",
            CameraScenario::VideoAudioClap => "video-audio-clap",
            CameraScenario::VideoStorageOtg => "video-storage-otg",
            CameraScenario::VideoStabProbe => "video-stab-probe",
            CameraScenario::VideoStabHandheld => "video-stab-handheld",
            CameraScenario::VideoLensFlip => "video-lens-flip",
            CameraScenario::VideoDualCam => "video-dual-cam",
            CameraScenario::Video => "video",
            CameraScenario::VideoBudget => "video-budget",
            CameraScenario::ThreeA => "3a",
            CameraScenario::AeTrace => "ae-trace",
            CameraScenario::Glass => "glass",
            CameraScenario::Screen => "screen",
            CameraScenario::Zoom => "zoom",
            CameraScenario::Capture => "capture",
            CameraScenario::Standby => "standby",
            #[cfg(feature = "raw-series")]
            CameraScenario::RawSeries => "raw-series",
        }
    }

    /// Новый экземпляр наблюдающего сценария для маршрутизатора.
    pub fn observing(self) -> Box<dyn ObservingScenario> {
        match self {
            CameraScenario::Catalog => Box::new(CameraCatalogScenario::new()),
            CameraScenario::Stream => Box::new(CameraStreamScenario::new()),
            CameraScenario::RawStream => Box::new(CameraRawStreamScenario::new(RawStreamRunKind::Standard)),
            CameraScenario::RawStreamEndurance => Box::new(CameraRawStreamScenario::new(RawStreamRunKind::Endurance)),
            #[cfg(feature = "debug-scenarios")]
            CameraScenario::RawStreamCpuProbe => Box::new(CameraRawStreamScenario::new(RawStreamRunKind::CpuProbe)),
            #[cfg(feature = "debug-scenarios")]
            CameraScenario::Evict => Box::new(CameraEvictScenario::new()),
            CameraScenario::Viewfinder => Box::new(ViewfinderSmokeScenario::new()),
            CameraScenario::ViewfinderLatency => Box::new(ViewfinderLatencyScenario::new()),
            CameraScenario::ViewfinderStageBudget => Box::new(ViewfinderStageBudgetScenario::new()),
            CameraScenario::ViewfinderEndurance => Box::new(ViewfinderEnduranceScenario::new()),
            CameraScenario::VideoHeadroomBench => Box::new(VideoHeadroomScenario::new()),
            CameraScenario::VideoProbe => Box::new(VideoProbeScenario::new()),
            CameraScenario::VideoRecordMatrix => Box::new(VideoRecordCoreScenario::new(VideoRecordCoreKind::Matrix)),
            CameraScenario::VideoRecordPauseStill => {
                Box::new(VideoRecordCoreScenario::new(VideoRecordCoreKind::PauseStill))
            }
            CameraScenario::VideoRecordInterrupt => {
                Box::new(VideoRecordCoreScenario::new(VideoRecordCoreKind::Interrupt))
            }
            CameraScenario::VideoRecordSoundCheck => {
                Box::new(VideoRecordCoreScenario::new(VideoRecordCoreKind::SoundCheck))
            }
            CameraScenario::VideoColorProfiles => Box::new(VideoColorProfilesScenario::new()),
            CameraScenario::VideoAudioProfiles => {
                Box::new(VideoAudioProfilesScenario::new(VideoAudioRunKind::Profiles))
            }
            CameraScenario::VideoAudioClap => Box::new(VideoAudioProfilesScenario::new(VideoAudioRunKind::Clap)),
            CameraScenario::VideoStorageOtg => Box::new(VideoStorageOtgScenario::new()),
            CameraScenario::VideoStabProbe => Box::new(VideoStabScenario::new(VideoStabRunKind::Probe)),
            CameraScenario::VideoStabHandheld => Box::new(VideoStabScenario::new(VideoStabRunKind::Handheld)),
            CameraScenario::VideoLensFlip => Box::new(VideoLensFlipScenario::new()),
            CameraScenario::VideoDualCam => Box::new(VideoDualCamScenario::new()),
            CameraScenario::Video => Box::new(VideoUiSmokeScenario::new()),
            CameraScenario::VideoBudget => Box::new(VideoBudgetScenario::new()),
            CameraScenario::ThreeA => Box::new(ThreeAScenario::new()),
            CameraScenario::AeTrace => Box::new(AeTraceScenario::new()),
            CameraScenario::Glass => Box::new(GlassScenario::new()),
            CameraScenario::Screen => Box::new(ScreenScenario::new()),
            CameraScenario::Zoom => Box::new(ZoomScenario::new()),
            CameraScenario::Capture => Box::new(CaptureScenario::new()),
            CameraScenario::Standby => Box::new(StandbyScenario::new()),
            #[cfg(feature = "raw-series")]
            CameraScenario::RawSeries => Box::new(crate::series_recording::scenario::RawSeriesScenario::new()),
        }
    }
}
