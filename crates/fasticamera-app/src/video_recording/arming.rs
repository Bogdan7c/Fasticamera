//! Владелец взвода видеопути на стороне приложения (D1, пакет P2): [`VideoArming`].
//!
//! Решение владельца: превью режима `VIDEO` — ровно будущий файл. Поэтому всё, что меняет картинку, делается при
//! ВЗВОДЕ (вход в `VIDEO`, смена настройки в покое, переворот, `Dual-Cam`), а не по кнопке записи:
//! * кадрирование считывания и частота сенсора (`camera.configure`);
//! * OIS объектива по стратегии стабилизации;
//! * 3A-профиль `Video`;
//! * потребность пула кадров `RawFrameStream` (look-ahead + шаги в полёте) — ДО перенастройки камеры;
//! * вторая (фронтальная) камера `Dual-Cam` на движке;
//! * взвод видеоцепочки рендера (`VideoProbeCommand::Arm`).
//!
//! Снятие взвода (выход из `VIDEO`, уход в фон, конец разовой записи) возвращает ВСЁ это к базе — состоянию,
//! снятому при первом взводе из покоя.
//!
//! # Инварианты
//! * База снимается только при переходе «не взведено → взведено» и НИКОГДА при перевзводе: перевзвод 60 → 30 → 24
//!   и затем выход из `VIDEO` возвращает камеру к состоянию до режима, а не к «предыдущему перевзводу».
//! * Перевзвод меняет только то, что разошлось: камера перенастраивается, только если изменились кадрирование или
//!   частота; рендер перевзводится, только если изменилась спецификация.
//! * OIS и потребность пула в продукте меняет только этот модуль, поэтому их база известна по владению:
//!   `VendorDefault` и база потока `PHOTO` ([`super::pool_demand::VideoPoolPlan::photo_baseline`]: шаги в полёте под
//!   QuickTake и look-ahead под режим `VIDEO` на потоке фото); прочитать их у камеры/пула нельзя — и не нужно.
//! * Потребность пула вступает в силу на НАЧАЛЕ потока камеры, поэтому ставится раньше перенастройки и сразу под самый
//!   глубокий режим стабилизации ([`super::pool_demand::armed_pool_demand`]); если поток перезапускать не будут, а
//!   текущей записи пула не хватает, это явный итог ([`PoolDemandEffect`]), а не молчание.
//! * Снятие взвода рендером асинхронно: после `Disarm` модуль ДОЖИДАЕТСЯ фазы `Disarmed` (ограниченно, с типизированным
//!   итогом) и только потом возвращает камеру: иначе камера ушла бы из-под ещё не возвращённых лизингов кадров.
//! * Ориентация телефона спецификацию не меняет: взвод, отличающийся только ею, — [`ArmOutcome::Unchanged`].
//! * Любой сбой взвода откатывает всё к базе: полувзведённого пути не бывает.
//! * Запрет перевзвода во время записи — забота вызывающего ([`super::ProductVideoRecorder`]): этот модуль не
//!   знает о кодере.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::dual_cam::DualCamCommandRequest;
use camera_contract::stream::StreamMode;
use camera_contract::three_a::ThreeAProfile;
use camera_core::{CameraHandle, CameraState, CameraStatus};
use raw_frame_stream::VideoPoolDemand;
use render_loop::viewfinder::{
    DualCamRenderConfig, EncoderFormat, VIDEO_TEARDOWN_WORST_CASE, VideoArmSpec, VideoProbeCommand,
    VideoProbeCommandKind, VideoProbeCommandOutcome, ViewfinderCommand,
};
use thiserror::Error;
use video_contract::{PipGeometry, StabilizationMode, StabilizationUnavailable};
use video_stabilization::OisCompensationMode;

use super::arming_plan::{
    ArmLifetime, ArmPlan, CameraSetup, CameraTargets, DualCamCamera, VideoArmRequest, check_stabilization_fits_format,
    plan_arm,
};
use super::arming_pool::{PoolDemandEffect, PoolDemandHold, PoolShortfallCause, StreamChange};
use super::arming_scene::SceneStreamGate;
use super::arming_support::{camera_rejected, same_chain_ignoring_orientation, same_readout_and_rate, streaming_mode};
use super::pool_demand::{VideoPoolPlan, armed_pool_demand};
use super::render_confirm::{
    RenderCommandConfirmation, RenderTeardownWait, UnattributedVerdict, await_command, await_video_path_disarmed,
    judge_unattributed, mark_command_log, observed_video_path_phase,
};
use crate::gpu_services::RenderStatusSource;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use crate::viewfinder_pacing_control::VideoPoolDemandControl;

const LOG_TARGET: &str = "fasticamera::video_arming";

/// Запас сверх худшего случая снятия у рендера: пробуждение потока рендера, публикация статуса и опрос на нашей
/// стороне. Подбирается из опыта, а не выводится: рендер его не экспортирует.
pub const RENDER_TEARDOWN_MARGIN: Duration = Duration::from_millis(300);

/// Сроки ожидания взвода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArmingTiming {
    /// Сколько ждать, пока камера выйдет на поток нужного режима (HAL `configure` ~0,3–0,5 с).
    pub camera_mode_switch: Duration,
    /// Сколько ждать итога команды рендера (взвод цепочки — доли секунды).
    pub render_confirm: Duration,
    /// Сколько ждать фазы `Disarmed` после принятого `Disarm`: худший случай снятия у рендера
    /// ([`VIDEO_TEARDOWN_WORST_CASE`] = хвост стопа + простой шагов на GPU) плюс запас [`RENDER_TEARDOWN_MARGIN`].
    /// Числа берутся из `render-loop`, а не переписываются здесь: поменяли срок в рендере — ожидание сдвинулось
    /// вместе с ним. Это НЕ `render_confirm`: тот про «рендер принял команду», этот про «рендер доделал снятие».
    pub render_teardown: Duration,
}

impl Default for ArmingTiming {
    fn default() -> Self {
        Self {
            camera_mode_switch: Duration::from_secs(3),
            render_confirm: Duration::from_secs(2),
            render_teardown: VIDEO_TEARDOWN_WORST_CASE + RENDER_TEARDOWN_MARGIN,
        }
    }
}

/// Безопасный размер и частота фронтальной камеры `Dual-Cam` на OnePlus 11 (`CPH2447`, сессия 00):
/// RAW10 `2304×1728 @ 30 fps`.
pub(crate) const DUAL_CAM_FRONT_SIZE: camera_contract::geometry::PixelSize =
    camera_contract::geometry::PixelSize::new(2304, 1728);

/// Чем закончился взвод.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmOutcome {
    /// Путь взведён из покоя (база камеры снята).
    Armed,
    /// Путь перевзведён под новую спецификацию или новое состояние камеры.
    Rearmed,
    /// Уже взведено ровно так: ни камере, ни рендеру ничего не отправлено.
    Unchanged,
}

/// Чем закончилось снятие взвода.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisarmOutcome {
    /// Взвод снят, камера возвращена к базе.
    Disarmed,
    /// Взведено не было и возвращать нечего: ничего не сделано.
    NothingArmed,
    /// Цепочка рендера снята, но камера вернулась к базе не целиком. Истинная база СОХРАНЕНА: следующий взвод
    /// возьмёт её (а не «базу» из полувозвращённого состояния), следующее снятие повторит возврат.
    RestoreIncomplete { failures: Vec<VideoArmFailure> },
    /// Камера возвращена к базе (или пробовали вернуть: см. `restore_failures`), но рендер НЕ подтвердил снятие
    /// видеопути: команда не дошла или фаза `Disarmed` не наступила за срок. Лизинги кадров могли остаться у
    /// рендера (учтённая утечка на его стороне). Громко в журнал и сюда: камеру вечно держать нельзя.
    /// Если `restore_failures` не пуст, база сохранена для повтора так же, как у [`Self::RestoreIncomplete`].
    RenderTeardownUnconfirmed {
        render: RenderTeardownWait,
        restore_failures: Vec<VideoArmFailure>,
    },
}

impl DisarmOutcome {
    /// Громко в журнал, если камера не вернулась к базе: молча терять такой итог нельзя.
    pub(super) fn log_if_incomplete(&self, context: &'static str) {
        match self {
            Self::RestoreIncomplete { failures } => log_restore_failures(context, failures),
            Self::RenderTeardownUnconfirmed {
                render,
                restore_failures,
            } => {
                tracing::error!(target: LOG_TARGET, context, ?render, "рендер не подтвердил снятие видеопути");
                log_restore_failures(context, restore_failures);
            }
            Self::Disarmed | Self::NothingArmed => {}
        }
    }
}

fn log_restore_failures(context: &'static str, failures: &[VideoArmFailure]) {
    for failure in failures {
        tracing::error!(target: LOG_TARGET, context, %failure, "камера не вернулась к базе после снятия взвода");
    }
}

/// Совпадает ли взведённый путь с форматом кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmedFormatCheck {
    /// Совпадает; взвод живёт так.
    Matches(ArmLifetime),
    /// Путь не взведён.
    NotArmed,
    /// Взведён под другой формат.
    Mismatch { armed: EncoderFormat },
}

/// Почему взвод не удался (всё уже откатено к базе).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VideoArmFailure {
    /// Режим стабилизации профиля недоступен на формате записи (`Horizon` в `4K` выше `30 к/с`, решение 10.12.2026).
    /// Отказ ДО любых изменений камеры и рендера.
    #[error("режим стабилизации {mode:?} недоступен на формате записи: {reason:?}")]
    StabilizationUnavailableForFormat {
        mode: StabilizationMode,
        reason: StabilizationUnavailable,
    },
    /// Камера не вышла на поток за срок: перенастроить её нечем.
    #[error("камера не идёт потоком: взвести видео нельзя")]
    CameraNotStreaming,
    /// Движок камеры не принял команду (очередь полна или движок остановлен).
    #[error("движок камеры не принял `{command}`: {detail}")]
    CameraCommandRejected { command: &'static str, detail: String },
    /// Камера не вышла на нужный режим потока за срок.
    #[error("камера не перешла на режим {wanted:?} за срок")]
    CameraModeTimeout { wanted: StreamMode },
    /// Движок не применил профиль 3A за срок.
    #[error("движок не применил 3A-профиль {wanted:?} за срок")]
    ThreeAProfileTimeout { wanted: ThreeAProfile },
    /// Пул кадров не принял потребность видеопути.
    #[error("пул кадров не принял потребность {demand:?}: {detail}")]
    PoolDemandRejected { demand: VideoPoolDemand, detail: String },
    /// Команда не дошла до потока рендера.
    #[error("команда рендеру не доставлена: {detail}")]
    RenderNotDelivered { detail: String },
    /// Рендер отказал во взводе.
    #[error("рендер отказал во взводе видеопути: {detail}")]
    RenderRejected { detail: String },
    /// Рендер не исполнил взвод за срок.
    #[error("рендер не исполнил взвод видеопути за срок")]
    RenderTimedOut,
}

/// Состояние камеры до первого взвода (к нему возвращает снятие).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CameraBaseline {
    stream_mode: Option<StreamMode>,
    three_a: Option<ThreeAProfile>,
    dual_cam: DualCamCamera,
}

/// Что модуль сейчас держит на камере (единственный владелец этих ручек в продукте; потребность пула — в
/// [`PoolDemandHold`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeldControls {
    optical_stabilization: OpticalStabilizationControl,
    dual_cam: DualCamCamera,
    /// Профиль 3A, который модуль последним ЗАКАЗАЛ (`None` — с последнего снятия не заказывал). Сверять с
    /// `camera.status()` нельзя: команда движку асинхронна, статус отстаёт, и возврат «уже Photo» пропустил бы
    /// ещё не применённый `Video`.
    three_a: Option<ThreeAProfile>,
}

impl HeldControls {
    /// База по владению: никто, кроме этого модуля, OIS и look-ahead не меняет.
    const BASELINE: Self = Self {
        optical_stabilization: OpticalStabilizationControl::VendorDefault,
        dual_cam: DualCamCamera::Off,
        three_a: None,
    };
}

/// Взведённый путь.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ArmedPath {
    spec: VideoArmSpec,
    targets: CameraTargets,
    lifetime: ArmLifetime,
    baseline: CameraBaseline,
}

/// Владелец взвода видеопути и всего, что взвод меняет на камере (см. документацию модуля).
pub struct VideoArming {
    render: Arc<dyn RenderControl>,
    render_status: Option<Arc<dyn RenderStatusSource>>,
    camera: Option<CameraHandle>,
    pool: PoolDemandHold,
    /// Потоки кадров сцены: взвод пересобирает поток под тумблер «RAW Scene», если он собран иначе.
    scene_stream: SceneStreamGate,
    /// Вступила ли потребность пула в силу после последнего применённого плана.
    pool_effect: PoolDemandEffect,
    rear_ois_mode: OisCompensationMode,
    /// Бюджеты запуска и база пула потока `PHOTO` (единый источник, см. [`VideoPoolPlan`]).
    pool_plan: VideoPoolPlan,
    timing: ArmingTiming,
    held: HeldControls,
    armed: Option<ArmedPath>,
    /// База, к которой камера ещё не вернулась после снятия взвода (частичный отказ возврата). Пока она есть,
    /// новая база с камеры НЕ снимается: на ней лежат наши же изменения.
    unrestored_baseline: Option<CameraBaseline>,
}

impl VideoArming {
    /// Модуль без камеры и пула (их подключают отдельно). Стратегия OIS задней камеры по умолчанию —
    /// гибрид OIS + гироскоп (решение A3).
    pub fn new(render: Arc<dyn RenderControl>) -> Self {
        Self {
            render,
            render_status: None,
            camera: None,
            pool: PoolDemandHold::new(VideoPoolPlan::default().photo_baseline()),
            scene_stream: SceneStreamGate::default(),
            pool_effect: PoolDemandEffect::InEffect,
            rear_ois_mode: OisCompensationMode::HybridWithOis,
            pool_plan: VideoPoolPlan::default(),
            timing: ArmingTiming::default(),
            held: HeldControls::BASELINE,
            armed: None,
            unrestored_baseline: None,
        }
    }

    pub(super) fn set_camera(&mut self, camera: CameraHandle) {
        self.camera = Some(camera);
    }

    pub(super) fn set_scene_stream(&mut self, port: Arc<dyn crate::scene_platform::RawSceneStreamPort>) {
        self.scene_stream.connect(port);
    }

    pub(super) fn set_pool_demand_control(&mut self, control: Arc<dyn VideoPoolDemandControl>) {
        self.pool.connect(control);
    }

    /// Вступила ли потребность пула в силу для текущего потока камеры (после последнего применённого плана).
    pub fn pool_demand_effect(&self) -> PoolDemandEffect {
        self.pool_effect
    }

    /// Сколько взводов закончилось с ростом потребности пула без перезапуска потока камеры (накопительно).
    pub fn pool_demand_shortfalls(&self) -> u64 {
        self.pool.shortfalls()
    }

    pub(super) fn set_render_status(&mut self, source: Arc<dyn RenderStatusSource>) {
        self.render_status = Some(source);
    }

    pub(super) fn set_rear_ois_mode(&mut self, mode: OisCompensationMode) {
        self.rear_ois_mode = mode;
    }

    /// План пула для следующих взводов (бюджеты запуска и база потока `PHOTO`); вызывается до первого взвода.
    pub(super) fn set_pool_plan(&mut self, plan: VideoPoolPlan) {
        self.pool.rebase_baseline(plan.photo_baseline());
        self.pool_plan = plan;
    }

    pub(super) fn set_timing(&mut self, timing: ArmingTiming) {
        self.timing = timing;
    }

    pub(super) fn camera(&self) -> Option<&CameraHandle> {
        self.camera.as_ref()
    }

    /// Взведённая спецификация (если взведено).
    pub fn armed_spec(&self) -> Option<VideoArmSpec> {
        self.armed.map(|armed| armed.spec)
    }

    /// Взведено ли сейчас.
    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Совпадает ли взведённый путь с форматом, под который открыт кодер.
    pub fn check_encoder_format(&self, expected: EncoderFormat) -> ArmedFormatCheck {
        match self.armed {
            None => ArmedFormatCheck::NotArmed,
            Some(armed) if armed.spec.encoder_format() == expected => ArmedFormatCheck::Matches(armed.lifetime),
            Some(armed) => ArmedFormatCheck::Mismatch {
                armed: armed.spec.encoder_format(),
            },
        }
    }

    /// Взводит (или перевзводит) путь. При сбое всё откатывается к базе и путь снимается.
    pub fn arm(&mut self, request: &VideoArmRequest) -> Result<ArmOutcome, VideoArmFailure> {
        if let Err(reason) = check_stabilization_fits_format(request) {
            let failure = VideoArmFailure::StabilizationUnavailableForFormat {
                mode: request.profile.stabilization,
                reason,
            };
            tracing::warn!(target: LOG_TARGET, %failure, "взвод отвергнут до изменений: путь снимается");
            // Сбой взвода всегда оставляет путь снятым (инвариант модуля; вызывающий сбрасывает по нему трекер
            // ориентации): прежний взвод, если был, снимается, а не оставляется под чужой запрос.
            self.disarm().log_if_incomplete("отказ взвода по правилу стабилизации");
            return Err(failure);
        }
        let plan = plan_arm(request, self.rear_ois_mode, self.pool_plan.budgets());
        if let Some(armed) = self.armed
            && same_chain_ignoring_orientation(&armed.spec, &plan.spec)
            && armed.targets == plan.camera
        {
            // Повтор той же просьбы (пачка правок свелась к прежнему): срок жизни мог смениться, больше ничего.
            // Отличие только в ориентации телефона тоже сюда: цепочку она не пересобирает (живой поворот «верха»
            // идёт отдельной командой), а `armed.spec` по-прежнему описывает то, с чем рендер реально взведён.
            self.armed = Some(ArmedPath {
                lifetime: request.lifetime,
                ..armed
            });
            return Ok(ArmOutcome::Unchanged);
        }
        let previous = self.armed;
        let baseline = match (previous, self.unrestored_baseline) {
            (Some(armed), _) => armed.baseline,
            // Прошлое снятие вернуло камеру не целиком: настоящая база — та, что мы так и не вернули.
            (None, Some(unrestored)) => unrestored,
            (None, None) => self.capture_baseline()?,
        };
        self.unrestored_baseline = None;
        match self.apply_plan(&plan, request.setup, &baseline, previous.map(|armed| armed.spec)) {
            Ok(()) => {
                self.armed = Some(ArmedPath {
                    spec: plan.spec,
                    targets: plan.camera,
                    lifetime: request.lifetime,
                    baseline,
                });
                Ok(if previous.is_some() {
                    ArmOutcome::Rearmed
                } else {
                    ArmOutcome::Armed
                })
            }
            Err(failure) => {
                tracing::warn!(target: LOG_TARGET, %failure, "взвод видеопути не удался: откат к базе");
                self.armed = Some(ArmedPath {
                    spec: plan.spec,
                    targets: plan.camera,
                    lifetime: request.lifetime,
                    baseline,
                });
                // Откат — тот же снятый взвод: его итог (в том числе неполный возврат базы) не теряется.
                self.disarm().log_if_incomplete("откат неудачного взвода");
                Err(failure)
            }
        }
    }

    /// Снимает взвод: рендер принимает команду сразу, снимает цепочку асинхронно (хвост стопа, простой шагов на
    /// GPU); модуль ДОЖИДАЕТСЯ фазы `Disarmed` (срок — [`ArmingTiming::render_teardown`]) и только затем возвращает
    /// камеру и пул к базе. Нельзя звать с потока рендера: ожидание опрашивает статус, который публикует он же.
    ///
    /// Если возврат прошёл не целиком, итог — [`DisarmOutcome::RestoreIncomplete`], а база сохраняется для
    /// повтора: следующее снятие (даже без взвода) пробует вернуть камеру ещё раз. Если рендер не подтвердил снятие
    /// ([`DisarmOutcome::RenderTeardownUnconfirmed`]), камера всё равно возвращается: держать её вечно нельзя.
    pub fn disarm(&mut self) -> DisarmOutcome {
        let (baseline, render_wait) = match (self.armed.take(), self.unrestored_baseline.take()) {
            (Some(armed), _) => (armed.baseline, self.send_render_disarm()),
            // Взвода нет, но прошлый возврат не доделан: цепочка рендера уже снята, повторяем только камеру.
            (None, Some(unrestored)) => (unrestored, RenderTeardownWait::StatusUnavailable),
            (None, None) => return DisarmOutcome::NothingArmed,
        };
        let failures = self.restore_baseline(&baseline);
        if !failures.is_empty() {
            self.unrestored_baseline = Some(baseline);
        }
        match (render_wait, failures.is_empty()) {
            (RenderTeardownWait::TimedOut | RenderTeardownWait::CommandNotDelivered, _) => {
                DisarmOutcome::RenderTeardownUnconfirmed {
                    render: render_wait,
                    restore_failures: failures,
                }
            }
            (_, true) => DisarmOutcome::Disarmed,
            (_, false) => DisarmOutcome::RestoreIncomplete { failures },
        }
    }

    /// Вторая камера вне взвода (сценарии `Dual-Cam`): база следующего взвода её учтёт и вернёт как было.
    pub fn set_dual_cam_camera(&mut self, wanted: DualCamCamera) -> Result<(), VideoArmFailure> {
        // Композицию в рендере включает только взвод (`VideoArmSpec::dual_cam`): здесь только камера.
        self.apply_dual_cam(wanted)
    }

    // ---- Применение ---------------------------------------------------------------------------------------------

    fn capture_baseline(&self) -> Result<CameraBaseline, VideoArmFailure> {
        let Some(camera) = &self.camera else {
            return Ok(CameraBaseline {
                stream_mode: None,
                three_a: None,
                dual_cam: self.held.dual_cam,
            });
        };
        let status = self.wait_for_streaming(camera)?;
        Ok(CameraBaseline {
            stream_mode: streaming_mode(&status),
            three_a: Some(status.three_a.profile),
            dual_cam: self.held.dual_cam,
        })
    }

    fn apply_plan(
        &mut self,
        plan: &ArmPlan,
        setup: CameraSetup,
        baseline: &CameraBaseline,
        armed_spec: Option<VideoArmSpec>,
    ) -> Result<(), VideoArmFailure> {
        let targets = plan.camera;
        // Потребность пула — ПЕРВОЙ: пул фиксируется на начале потока камеры, а `configure` начинает новый поток.
        // Поставленная после перенастройки, она бы вступила в силу только со следующего перезапуска. Ставится запас под
        // самый глубокий режим стабилизации (владелец: «сразу под максимум при входе в VIDEO»), а не глубина текущего
        // режима: смена режима без перенастройки камеры пул не исчерпает. Стабилизатор при этом держит глубину текущего.
        let pool_demand = armed_pool_demand(&plan.spec, setup, &self.pool_plan);
        self.pool.apply(pool_demand.reserved)?;
        let stream_change = match wanted_stream_mode(baseline, &targets) {
            Some(wanted) => self.apply_stream_mode(wanted)?,
            None => StreamChange::NoStream,
        };
        self.pool.note_stream_change(stream_change);
        self.apply_optical_stabilization(targets.optical_stabilization)?;
        self.apply_three_a(targets.three_a.or(baseline.three_a), baseline.three_a)?;
        // Композицию `Dual-Cam` в рендере включает и выключает только спецификация взвода (ниже): отдельной
        // команды «включить композицию» нет, поэтому карточка PiP без кадров фронталки на экране не остаётся.
        self.apply_dual_cam(targets.dual_cam)?;
        if !armed_spec.is_some_and(|armed| same_chain_ignoring_orientation(&armed, &plan.spec)) {
            self.send_render_arm(plan.spec)?;
        }
        let cause = match setup {
            CameraSetup::KeepCurrentStream => PoolShortfallCause::QuickTakeKeepsStream,
            CameraSetup::VideoMode => PoolShortfallCause::SameStreamMode,
        };
        self.pool_effect = self.pool.assess(stream_change, cause, pool_demand.needed);
        Ok(())
    }

    fn wait_for_streaming(&self, camera: &CameraHandle) -> Result<CameraStatus, VideoArmFailure> {
        camera
            .wait_until_status(self.timing.camera_mode_switch, |status| {
                matches!(status.state, CameraState::Streaming { .. })
            })
            .ok_or(VideoArmFailure::CameraNotStreaming)
    }

    /// Приводит поток камеры к режиму `wanted`. Итог говорит, начат ли новый поток (от этого зависит, вступила ли в
    /// силу потребность пула).
    fn apply_stream_mode(&self, wanted: StreamMode) -> Result<StreamChange, VideoArmFailure> {
        let Some(camera) = &self.camera else {
            return Ok(StreamChange::NoStream);
        };
        let status = self.wait_for_streaming(camera)?;
        if streaming_mode(&status).is_some_and(|current| same_readout_and_rate(current, wanted)) {
            // Режим нужный, но поток мог быть собран без чтения кадров процессором, а тумблер «RAW Scene» включён.
            return self.settle_scene_stream(camera);
        }
        camera
            .configure(wanted)
            .map_err(|error| camera_rejected("configure", &error))?;
        camera
            .wait_until_status(self.timing.camera_mode_switch, |status| {
                streaming_mode(status).is_some_and(|current| same_readout_and_rate(current, wanted))
            })
            .map(|_| StreamChange::Restarted)
            .ok_or(VideoArmFailure::CameraModeTimeout { wanted })
    }

    /// См. [`SceneStreamGate::settle_after_scene`].
    pub(super) fn settle_stream_after_scene(&self) {
        self.scene_stream.settle_after_scene();
    }

    /// Поток уже нужного режима: пересобирает его под тумблер «RAW Scene», если собран иначе, и дожидается камеры.
    fn settle_scene_stream(&self, camera: &CameraHandle) -> Result<StreamChange, VideoArmFailure> {
        let change = self.scene_stream.settle_matching_stream();
        if change == StreamChange::Restarted {
            // Новый поток начат: дальше взвод работает с уже идущей камерой.
            self.wait_for_streaming(camera)?;
        }
        Ok(change)
    }

    fn apply_optical_stabilization(&mut self, wanted: OpticalStabilizationControl) -> Result<(), VideoArmFailure> {
        if self.held.optical_stabilization == wanted {
            return Ok(());
        }
        if let Some(camera) = &self.camera {
            camera
                .set_optical_stabilization(wanted)
                .map_err(|error| camera_rejected("set_optical_stabilization", &error))?;
        }
        self.held.optical_stabilization = wanted;
        Ok(())
    }

    /// Заказывает профиль 3A, если он отличается от действующего (заказанного модулем или базового).
    fn apply_three_a(
        &mut self,
        wanted: Option<ThreeAProfile>,
        baseline: Option<ThreeAProfile>,
    ) -> Result<(), VideoArmFailure> {
        let (Some(camera), Some(wanted)) = (&self.camera, wanted) else {
            return Ok(());
        };
        if self.held.three_a.or(baseline) == Some(wanted) {
            return Ok(());
        }
        camera
            .set_three_a_profile(wanted)
            .map_err(|error| camera_rejected("set_three_a_profile", &error))?;
        self.held.three_a = Some(wanted);
        Ok(())
    }

    /// Возвращает базовый профиль 3A, если модуль заказывал другой. Заказ забывается только после подтверждения
    /// движка: при отказе или таймауте повтор снова увидит, что возвращать есть что.
    fn restore_three_a(&mut self, baseline: Option<ThreeAProfile>) -> Result<(), VideoArmFailure> {
        let Some(ordered) = self.held.three_a else {
            return Ok(());
        };
        let (Some(camera), Some(baseline)) = (&self.camera, baseline) else {
            self.held.three_a = None;
            return Ok(());
        };
        if ordered != baseline {
            camera
                .set_three_a_profile(baseline)
                .map_err(|error| camera_rejected("set_three_a_profile", &error))?;
            // База заказана; ждать подтверждения будем ниже, а при таймауте повтор лишь дождётся его снова.
            self.held.three_a = Some(baseline);
        }
        // Ждём, пока движок применит: следующий взвод снимет базу со статуса, и она не должна быть
        // устаревшим `Video` этого же взвода.
        camera
            .wait_until_status(self.timing.camera_mode_switch, |status| {
                status.three_a.profile == baseline
            })
            .ok_or(VideoArmFailure::ThreeAProfileTimeout { wanted: baseline })?;
        self.held.three_a = None;
        Ok(())
    }

    fn apply_dual_cam(&mut self, wanted: DualCamCamera) -> Result<(), VideoArmFailure> {
        if self.held.dual_cam == wanted {
            return Ok(());
        }
        if let Some(camera) = &self.camera {
            let request = match wanted {
                DualCamCamera::Off => DualCamCommandRequest::Off,
                DualCamCamera::RearPlusFront { fps } => DualCamCommandRequest::Active {
                    preferred_front_size: Some(DUAL_CAM_FRONT_SIZE),
                    // Частота фронталки — частота файла из спецификации (точный `[fps, fps]` на обеих камерах).
                    max_fps: fps.as_u32(),
                },
            };
            camera
                .set_dual_cam(request)
                .map_err(|error| camera_rejected("set_dual_cam", &error))?;
        }
        self.held.dual_cam = wanted;
        Ok(())
    }

    /// ЖИВОЙ канал геометрии `Dual-Cam` (перенос, щипок, зеркало карточки PiP) во взведённом пути. Включает и
    /// выключает режим ТОЛЬКО спецификация взвода ([`VideoArmSpec::dual_cam`]): этот канал всегда несёт
    /// `enabled: true`, а рендер применяет его лишь пока взведён путь с `DualCamArm::RearPlusFront`, и сбрасывает
    /// при снятии взвода.
    pub(super) fn send_live_dual_cam_geometry(
        &self,
        pip: PipGeometry,
        mirror_front_in_output: bool,
    ) -> Result<(), String> {
        let config = DualCamRenderConfig {
            enabled: true,
            pip,
            mirror_front_in_output,
        };
        match self
            .render
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(config)))
        {
            ControlDelivery::Delivered => Ok(()),
            other => Err(format!("команда SetDualCam не доставлена рендеру: {other:?}")),
        }
    }

    fn send_render_arm(&self, spec: VideoArmSpec) -> Result<(), VideoArmFailure> {
        let mark = self.render_status.as_deref().and_then(mark_command_log);
        match self.render.video_probe(VideoProbeCommand::Arm(spec)) {
            ControlDelivery::Delivered => {}
            not_delivered => {
                return Err(VideoArmFailure::RenderNotDelivered {
                    detail: format!("{not_delivered:?}"),
                });
            }
        }
        let Some(source) = self.render_status.as_deref() else {
            return Ok(());
        };
        match await_command(source, mark, VideoProbeCommandKind::Arm, self.timing.render_confirm) {
            RenderCommandConfirmation::Handled(VideoProbeCommandOutcome::Applied) => Ok(()),
            RenderCommandConfirmation::Handled(other) => Err(VideoArmFailure::RenderRejected {
                detail: format!("{other:?}"),
            }),
            RenderCommandConfirmation::TimedOut => Err(VideoArmFailure::RenderTimedOut),
            RenderCommandConfirmation::Unattributed => {
                // Итог команды в журнале вытеснила другая: судим по наблюдаемой фазе пути.
                let phase = observed_video_path_phase(source);
                match judge_unattributed(VideoProbeCommandKind::Arm, phase) {
                    UnattributedVerdict::EffectVisible => Ok(()),
                    UnattributedVerdict::EffectMissing => Err(VideoArmFailure::RenderRejected {
                        detail: format!("итог взвода вытеснен другой командой, цепочка не поднята ({phase:?})"),
                    }),
                    UnattributedVerdict::CannotTell => {
                        tracing::warn!(target: LOG_TARGET, "взвод видеопути доставлен, итог не подтверждён (фазы пути нет)");
                        Ok(())
                    }
                }
            }
            RenderCommandConfirmation::StatusUnavailable => {
                tracing::warn!(target: LOG_TARGET, "взвод видеопути доставлен, статуса рендера нет");
                Ok(())
            }
        }
    }

    /// Шлёт `Disarm` и ждёт, пока рендер доделает снятие: сначала итог самой команды (она `Applied` сразу), затем
    /// фаза `Disarmed`. Повторный `Disarm` при идущем снятии даёт `NothingToDetach` — фазу ждём и после него.
    fn send_render_disarm(&self) -> RenderTeardownWait {
        let mark = self.render_status.as_deref().and_then(mark_command_log);
        let delivery = self.render.video_probe(VideoProbeCommand::Disarm);
        if !matches!(delivery, ControlDelivery::Delivered) {
            tracing::warn!(target: LOG_TARGET, ?delivery, "снятие взвода не доставлено рендеру");
            return RenderTeardownWait::CommandNotDelivered;
        }
        let Some(source) = self.render_status.as_deref() else {
            return RenderTeardownWait::StatusUnavailable;
        };
        match await_command(source, mark, VideoProbeCommandKind::Disarm, self.timing.render_confirm) {
            RenderCommandConfirmation::Handled(
                VideoProbeCommandOutcome::Applied | VideoProbeCommandOutcome::NothingToDetach,
            ) => {}
            RenderCommandConfirmation::StatusUnavailable => return RenderTeardownWait::StatusUnavailable,
            RenderCommandConfirmation::TimedOut => {
                tracing::warn!(target: LOG_TARGET, "рендер не принял снятие взвода за срок");
                return RenderTeardownWait::TimedOut;
            }
            other => {
                // Итог команды вытеснила другая или рендер ответил иначе: судим по самой фазе пути ниже.
                tracing::warn!(target: LOG_TARGET, confirmation = ?other, "рендер не подтвердил снятие взвода прямым ответом");
            }
        }
        await_video_path_disarmed(source, self.timing.render_teardown)
    }

    /// Возврат к базе. Порядок: сначала пул и OIS (рендер уже вернул лизинги — фазу `Disarmed` дождались в
    /// [`Self::disarm`]; пул обязан вернуться ДО перенастройки потока, чтобы тот начался с базовым пулом), затем
    /// вторая камера, режим потока и 3A. Сбой одной ручки не мешает остальным; каждая громко в журнале и
    /// возвращается вызывающему (пустой список — возврат полный).
    fn restore_baseline(&mut self, baseline: &CameraBaseline) -> Vec<VideoArmFailure> {
        let restore_steps = [
            self.pool.restore_baseline(),
            self.apply_optical_stabilization(HeldControls::BASELINE.optical_stabilization),
            self.apply_dual_cam(baseline.dual_cam),
            baseline.stream_mode.map_or(Ok(()), |mode| {
                let change = self.apply_stream_mode(mode)?;
                self.pool.note_stream_change(change);
                Ok(())
            }),
            self.restore_three_a(baseline.three_a),
        ];
        restore_steps.into_iter().filter_map(Result::err).collect()
    }
}

/// Режим потока, которого требует взвод (`None` — камеры/базы нет, менять нечего).
fn wanted_stream_mode(baseline: &CameraBaseline, targets: &CameraTargets) -> Option<StreamMode> {
    let base = baseline.stream_mode?;
    Some(StreamMode {
        raw_format: base.raw_format,
        readout: targets.readout.unwrap_or(base.readout),
        frame_rate: targets.frame_rate.unwrap_or(base.frame_rate),
    })
}
