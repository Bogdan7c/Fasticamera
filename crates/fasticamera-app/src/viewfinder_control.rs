//! Регулировки рендера из сценариев: чем рисует видоискатель, какие стадии ISP включены, какая
//! политика линии кадра, включён ли стенд запаса под видео, какая частота экрана (сессия 07).
//!
//! Зачем отдельный модуль. Сценарии замера (`viewfinder-latency`, `viewfinder-stage-budget`,
//! `video-headroom-bench`) меняют настройки потока рендера на ходу. Продукт после сценария обязан
//! вернуться в штатный вид при ЛЮБОМ конце сценария (успех, провал, паника, вытеснение другим
//! сценарием) — ровно как камера (`CameraServices::scenario_ended`). Поэтому:
//! * сценарий меняет рендер только intent-методами `GpuServices::*_for_scenario`, и каждый метод
//!   запоминает, ЧТО именно сценарий трогал ([`RenderScenarioClaim`]);
//! * маршрутизатор в `finish` вызывает [`GpuServices::render_scenario_ended`], и тот возвращает
//!   штатное значение только тронутых настроек (значения — из конфига рендера, не догадка).
//!
//! Сценарии не знают ни `RenderInbox`, ни потока рендера: только трейт [`RenderControl`]
//! (на телефоне — ящик потока рендера, в тестах — запись запросов).
//!
//! UI и стекло поверх видоискателя (сессия 11) устроены так же, но идут отдельным методом
//! [`RenderControl::ui_overlay`]: команда владеет источником кадра UI и не `Copy`, поэтому в
//! [`RenderAdjustment`] она не входит. По умолчанию UI выключен (продукт до сессии 12 стекла не рисует);
//! включает только сценарий (`glass`), а конец сценария снимает источник при ЛЮБОМ исходе.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use isp_vulkan::viewfinder::IspStageSet;
use render_loop::config::{
    AdpfMode, DepthReductionMode, LateLatchMode, PresentTimelinePolicy, ViewfinderDenoiseAlignment,
    ViewfinderDenoiseMode, ViewfinderDenoisePolicy,
};
use render_loop::mailbox::{InboxDelivery, RenderInbox};
use render_loop::path_timing::TimingCommand;
use render_loop::thread::{AdpfCommand, PresentTargetCommand};
use render_loop::ui_overlay::UiOverlayCommand;
use render_loop::viewfinder::{
    GpuWorkSuppression, HeadroomBench, VideoProbeCommand, ViewfinderCommand, ViewfinderPainter,
};
use serde::Serialize;
use shell_contract::commands::{FrameRate, FrameRateOutcome, InvalidFrameRate, ShellCommands};
use ui_draw::frame_source::UiFrameSource;

use crate::gpu_services::GpuServices;
use crate::look_recipe_log::{RecipeOrigin, log_recipe};
use crate::look_render_claim::LookRenderClaim;
use look_contract::LookRecipe;

const LOG_TARGET: &str = "fasticamera::render::scenario_control";

/// Политика линии кадра, поздний захват и сход на ближнюю линию — одной настройкой (так их
/// принимает поток рендера).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PresentTargetSetting {
    pub policy: PresentTimelinePolicy,
    pub late_latch: LateLatchMode,
    /// Сход на ближнюю линию пропуском vsync (решение 54).
    pub depth_reduction: DepthReductionMode,
}

/// Одна регулировка рендера. Каждая описывает намерение целиком.
/// С сессии 13 не `Copy`: команда видоискателя несёт каталог зума (`Arc`).
#[derive(Debug, Clone, PartialEq)]
pub enum RenderAdjustment {
    /// Команда видоискателю (рисовальщик, стадии ISP, стенд запаса).
    Viewfinder(ViewfinderCommand),
    /// Политика линии кадра.
    PresentTarget(PresentTargetSetting),
    /// Режим подсказок производительности системе (ADPF).
    Adpf(AdpfMode),
}

/// Дошла ли регулировка до потока рендера. Итог ПРИМЕНЕНИЯ поток пишет в свой статус
/// (`viewfinder_commands`, `present_target_commands`); здесь — только доставка.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "delivery", rename_all = "snake_case")]
pub enum ControlDelivery {
    /// Лежит в ящике потока рендера.
    Delivered,
    /// Поток рендера уже завершён: регулировка потеряна.
    RenderGone,
    /// Рендер не поднимался (GPU или vsync): регулировать нечего.
    RenderUnavailable { reason: String },
}

impl ControlDelivery {
    fn of_inbox(delivery: InboxDelivery) -> Self {
        match delivery {
            InboxDelivery::Delivered => Self::Delivered,
            InboxDelivery::ReceiverGone => Self::RenderGone,
        }
    }

    /// Доставлено ли.
    pub fn is_delivered(&self) -> bool {
        matches!(self, Self::Delivered)
    }
}

/// Куда сценарии шлют регулировки (на телефоне — ящик потока рендера, в тестах — запись).
pub trait RenderControl: Send + Sync {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery;

    /// Поставить или снять источник кадра UI поверх видоискателя. Итог применения поток рендера пишет
    /// в диагностику (`ViewfinderDiagnostics::ui_overlay`); здесь — только доставка.
    fn ui_overlay(&self, command: UiOverlayCommand) -> ControlDelivery;

    /// Подключить или отсоединить приёмник видеокодера измерительной пробы 06a.
    fn video_probe(&self, _command: VideoProbeCommand) -> ControlDelivery {
        ControlDelivery::RenderUnavailable {
            reason: "video_probe не поддержан этим управлением рендером".to_owned(),
        }
    }

    /// Команда постоянному измерителю видеопути (начало окна замера). Итог — номер окна в
    /// `RenderStatus::video_path_timing`; здесь только доставка. Умолчание — «не поддержано»: фейки без измерителя
    /// остаются как были, а сценарий замера получает честный отказ, а не молчание.
    fn timing_command(&self, _command: TimingCommand) -> ControlDelivery {
        ControlDelivery::RenderUnavailable {
            reason: "измеритель видеопути не поддержан этим управлением рендером".to_owned(),
        }
    }

    /// Заявка на «какой вид сейчас на рендере» (14o): общая у сценария замера и исполнителя вида экрана. Управление
    /// рендером отдаёт ТОТ ЖЕ объект каждому, кто спросит (клоны делят состояние). Умолчание — новая свободная заявка:
    /// фейкам без вида она ни к чему, а исполнитель вида на ней просто никогда не увидит заявки.
    fn look_claim(&self) -> LookRenderClaim {
        LookRenderClaim::default()
    }
}

/// Живой поток рендера: регулировки идут тем же ящиком, что события surface.
pub struct InboxRenderControl {
    inbox: RenderInbox,
    /// Заявка сценария на вид рендера: одна на процесс, раздаётся и сценариям, и исполнителю вида.
    look_claim: LookRenderClaim,
}

impl InboxRenderControl {
    pub fn new(inbox: RenderInbox) -> Self {
        Self {
            inbox,
            look_claim: LookRenderClaim::default(),
        }
    }
}

impl RenderControl for InboxRenderControl {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery {
        let delivery = match adjustment {
            RenderAdjustment::Viewfinder(command) => self.inbox.viewfinder_command(command),
            RenderAdjustment::PresentTarget(setting) => self.inbox.present_target_command(PresentTargetCommand::Set {
                policy: setting.policy,
                late_latch: setting.late_latch,
                depth_reduction: setting.depth_reduction,
            }),
            RenderAdjustment::Adpf(mode) => self.inbox.adpf_command(AdpfCommand::Set { mode }),
        };
        ControlDelivery::of_inbox(delivery)
    }

    fn ui_overlay(&self, command: UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::of_inbox(self.inbox.ui_overlay_command(command))
    }

    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        ControlDelivery::of_inbox(self.inbox.video_probe_command(command))
    }

    fn timing_command(&self, command: TimingCommand) -> ControlDelivery {
        ControlDelivery::of_inbox(self.inbox.timing_command(command))
    }

    fn look_claim(&self) -> LookRenderClaim {
        self.look_claim.clone()
    }
}

/// Рендер не поднялся: каждая регулировка честно отвечает причиной.
pub struct UnavailableRenderControl {
    reason: String,
}

impl UnavailableRenderControl {
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

impl RenderControl for UnavailableRenderControl {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::RenderUnavailable {
            reason: self.reason.clone(),
        }
    }

    fn ui_overlay(&self, _command: UiOverlayCommand) -> ControlDelivery {
        // Источник из `Install` уничтожается здесь же вместе с командой: ставить его некуда.
        ControlDelivery::RenderUnavailable {
            reason: self.reason.clone(),
        }
    }

    fn video_probe(&self, _command: VideoProbeCommand) -> ControlDelivery {
        ControlDelivery::RenderUnavailable {
            reason: self.reason.clone(),
        }
    }

    fn timing_command(&self, _command: TimingCommand) -> ControlDelivery {
        ControlDelivery::RenderUnavailable {
            reason: self.reason.clone(),
        }
    }
}

/// Вид для окна замера: что показать и к чему вернуть рендер.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenarioLook {
    /// Рецепт, который окно замера показывает на рендере.
    pub shown: LookRecipe,
    /// Рецепт продукта (активный пресет с правками): к нему рендер возвращается при конце сценария.
    pub restore_to: LookRecipe,
}

/// Какие настройки рендера тронул текущий сценарий (их и только их вернёт конец сценария).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TouchedRenderSettings {
    painter: bool,
    isp_stages: bool,
    headroom_bench: bool,
    /// Сценарий подавлял работу GPU для замера A/B (16a).
    gpu_work_suppression: bool,
    present_target: bool,
    adpf: bool,
    display_refresh: bool,
    /// Сценарий поставил источник кадра UI и ещё не снял его сам.
    ui_overlay: bool,
    /// Сценарий заявил вид на рендере (14o): конец сценария снимает заявку и возвращает вид продукта.
    look: bool,
    /// Сценарий подключал входную `Surface` видеопробы 06a: конец сценария отсоединит её.
    video_probe: bool,
    /// Сценарий менял режим шумодава видоискателя (10a): конец сценария вернёт конфиг.
    denoise_mode: bool,
    /// Сценарий менял политику шумодава видоискателя (10c): конец сценария вернёт конфиг.
    denoise_policy: bool,
    /// Сценарий менял силу шумодава видоискателя (11): конец сценария вернёт конфиг.
    denoise_strength: bool,
    /// Сценарий менял политику совмещения шумодава (10a): конец сценария вернёт конфиг.
    denoise_alignment: bool,
}

impl TouchedRenderSettings {
    fn any(self) -> bool {
        self.painter
            || self.isp_stages
            || self.headroom_bench
            || self.gpu_work_suppression
            || self.present_target
            || self.adpf
            || self.display_refresh
            || self.ui_overlay
            || self.look
            || self.video_probe
            || self.denoise_mode
            || self.denoise_policy
            || self.denoise_strength
            || self.denoise_alignment
    }
}

/// Учёт тронутых сценарием настроек рендера. Владелец — `GpuServices` (общий на клоны).
#[derive(Debug, Default)]
pub struct RenderScenarioClaim {
    touched: Mutex<TouchedRenderSettings>,
}

impl RenderScenarioClaim {
    fn lock(&self) -> MutexGuard<'_, TouchedRenderSettings> {
        // Флаги — простые bool: «отравленный» замок не портит их смысла.
        self.touched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, mark: impl FnOnce(&mut TouchedRenderSettings)) {
        mark(&mut self.lock());
    }

    /// Забирает учёт (после этого «ничего не тронуто»).
    fn take(&self) -> TouchedRenderSettings {
        std::mem::take(&mut *self.lock())
    }
}

/// Что вернула в штатный вид [`GpuServices::render_scenario_ended`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderRestoreEffects {
    /// Регулировки возврата и их доставка (только для тронутых настроек).
    pub adjustments: Vec<(&'static str, ControlDelivery)>,
    /// Частота экрана возвращена к цели рендера (`Some` — сценарий её менял).
    pub display_refresh: Option<FrameRateOutcome>,
}

impl RenderRestoreEffects {
    /// Сценарий рендер не трогал — возвращать нечего.
    pub fn is_empty(&self) -> bool {
        self.adjustments.is_empty() && self.display_refresh.is_none()
    }
}

impl GpuServices {
    /// Сценарий: рисовать видоискатель этим рисовальщиком (вернётся к рисовальщику из конфига).
    pub fn set_viewfinder_painter_for_scenario(&self, painter: ViewfinderPainter) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.painter = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetPainter(painter)))
    }

    /// Сценарий: включить ровно этот набор стадий ISP (вернётся к `IspStageSet::ALL`).
    pub fn set_isp_stages_for_scenario(&self, stages: IspStageSet) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.isp_stages = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetIspStages(stages)))
    }

    /// Сценарий: включить или выключить стенд запаса под видео (вернётся к `Disabled`).
    pub fn set_headroom_bench_for_scenario(&self, bench: HeadroomBench) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.headroom_bench = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetHeadroomBench(bench)))
    }

    /// Сценарий замера A/B: не выполнять ровно эти работы GPU (приборы, рисование UI); вернётся к
    /// `GpuWorkSuppression::NONE`. Это маска рендера, а не команда экрана: запрос приборов и источник UI экрана камеры
    /// остаются как были, а после снятия маски работа возобновляется сама. Учёт «сценарий подавлял» ведётся с момента
    /// вызова, а не доставки: даже недоставленная команда не должна остаться без возврата.
    pub fn suppress_gpu_work_for_scenario(&self, suppression: GpuWorkSuppression) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.gpu_work_suppression = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SuppressGpuWork(
                suppression,
            )))
    }

    /// Сценарий замера (10a): переключить режим шумодава видоискателя на ходу; конец сценария вернёт конфиг.
    pub fn set_denoise_mode_for_scenario(&self, mode: ViewfinderDenoiseMode) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.denoise_mode = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseMode(mode)))
    }

    /// Сценарий замера (10c): переключить политику шумодава видоискателя; конец сценария вернёт конфиг.
    pub fn set_denoise_policy_for_scenario(&self, policy: ViewfinderDenoisePolicy) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.denoise_policy = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoisePolicy(
                policy,
            )))
    }

    /// Сценарий замера (11): переключить силу шумодава видоискателя; конец сценария вернёт конфиг.
    pub fn set_denoise_strength_for_scenario(&self, strength: render_loop::config::DenoiseStrength) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.denoise_strength = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseStrength(
                strength,
            )))
    }

    /// Сценарий замера (10a): переключить политику совмещения шумодава; конец сценария вернёт конфиг.
    pub fn set_denoise_alignment_for_scenario(&self, alignment: ViewfinderDenoiseAlignment) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.denoise_alignment = true);
        self.control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseAlignment(
                alignment,
            )))
    }

    /// Сценарий замера (14o): показать на рендере вид `look` вместо вида продукта. Это ЗАЯВКА на владение видом на
    /// рендере ([`LookRenderClaim`]): пока она держится, исполнитель вида экрана рендеру ничего не шлёт. Библиотеки
    /// пресетов и файла владельца метод не касается. Вернётся рецептом `restore_to` (вид продукта на момент заявки)
    /// при конце сценария. Учёт «сценарий заявлял» ведётся с момента вызова, а не доставки: недоставленная команда
    /// не должна остаться без возврата. Доставка — по обеим командам (основа, затем значения): `Delivered` только
    /// если дошли обе, иначе первая недоставленная.
    pub fn show_look_for_scenario(&self, look: ScenarioLook) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.look = true);
        self.control.look_claim().hold(look.restore_to);
        log_recipe(RecipeOrigin::ScenarioClaim, &look.shown);
        self.send_look(&look.shown)
    }

    /// Сценарий: отдать вид рендера продукту посреди сценария (следующая строка вида не трогает). Рендеру уходит рецепт
    /// продукта из заявки; исполнитель вида экрана на следующем кадре досылает свой. `None` — заявка не держалась.
    pub fn release_look_for_scenario(&self) -> Option<ControlDelivery> {
        let product = self.control.look_claim().release()?;
        log_recipe(RecipeOrigin::ScenarioRelease, &product);
        Some(self.send_look(&product))
    }

    /// Обе команды вида рендеру: основа, затем значения ручек. Возвращает первую недоставленную или `Delivered`.
    fn send_look(&self, recipe: &LookRecipe) -> ControlDelivery {
        let base = self
            .control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetToneBase(
                recipe.base,
            )));
        let settings = self
            .control
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetLook(Arc::new(
                recipe.settings.clone(),
            ))));
        if base.is_delivered() { settings } else { base }
    }

    /// Сценарий: политика линии кадра (вернётся к `render.present_target` из конфига).
    pub fn set_present_target_for_scenario(&self, setting: PresentTargetSetting) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.present_target = true);
        self.control.adjust(RenderAdjustment::PresentTarget(setting))
    }

    /// Сценарий: режим ADPF (вернётся к `render.adpf.mode` из конфига).
    pub fn set_adpf_for_scenario(&self, mode: AdpfMode) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.adpf = true);
        self.control.adjust(RenderAdjustment::Adpf(mode))
    }

    /// Сценарий: попросить у платформы частоту экрана `hertz` (вернётся к
    /// `render.preferred_frame_rate_hz`). Касание экрана, которое на OxygenOS снимает колпак 60 Гц,
    /// — забота скрипта smoke, не этого метода.
    pub fn request_display_refresh_for_scenario(
        &self,
        commands: &dyn ShellCommands,
        hertz: f32,
    ) -> Result<FrameRateOutcome, InvalidFrameRate> {
        let rate = FrameRate::new(hertz)?;
        self.scenario_claim.note(|touched| touched.display_refresh = true);
        Ok(commands.set_preferred_frame_rate(rate))
    }

    /// Сценарий: поставить источник кадра UI поверх видоискателя (конец сценария снимет его сам).
    /// Источник живёт на потоке рендера и вызывается там раз на показанный кадр. Прежний источник, если был,
    /// заменяется. Учёт «сценарий ставил источник» ведётся с момента вызова, а не с момента доставки:
    /// даже недоставленная установка не должна остаться без возврата.
    pub fn install_ui_overlay_for_scenario(&self, source: Box<dyn UiFrameSource>) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.ui_overlay = true);
        self.control.ui_overlay(UiOverlayCommand::Install(source))
    }

    /// Сценарий: снять источник кадра UI. Если доставлено, конец сценария второй раз его не снимает.
    /// Снятие без установки безвредно: поток рендера ответит «уже снят».
    pub fn remove_ui_overlay_for_scenario(&self) -> ControlDelivery {
        let delivery = self.control.ui_overlay(UiOverlayCommand::Remove);
        if delivery.is_delivered() {
            self.scenario_claim.note(|touched| touched.ui_overlay = false);
        }
        delivery
    }

    /// Сценарий 06a: взвести видеопуть по `spec` и подключить к нему входную `Surface` видеокодера.
    /// Пишется с первого кадра после подключения (сценарию граница по часам не нужна).
    pub fn attach_video_probe_for_scenario(
        &self,
        spec: render_loop::viewfinder::VideoArmSpec,
        surface: shell_contract::surface::NativeSurface,
    ) -> ControlDelivery {
        self.scenario_claim.note(|touched| touched.video_probe = true);
        let armed = self.control.video_probe(VideoProbeCommand::Arm(spec));
        if !armed.is_delivered() {
            return armed;
        }
        self.control.video_probe(VideoProbeCommand::AttachEncoder(
            render_loop::viewfinder::EncoderAttachRequest {
                surface,
                expected: spec.encoder_format(),
                starts_at: SCENARIO_RECORD_FROM_FIRST_FRAME,
                // Сценарий пишет файл в той же ориентации «верха», с которой собрана стабилизация спецификации
                // (альбомная — если стабилизации нет): контейнерный поворот сценарий не задаёт.
                file_orientation: spec.orientation_hint().unwrap_or_default(),
            },
        ))
    }

    /// Сценарий 06a: отключить кодер сразу (без хвоста) и снять взвод видеопути.
    pub fn detach_video_probe_for_scenario(&self) -> ControlDelivery {
        let delivery = detach_and_disarm_video_path(self.control.as_ref());
        if delivery.is_delivered() {
            self.scenario_claim.note(|touched| touched.video_probe = false);
        }
        delivery
    }

    /// Продукт: поставить источник кадра UI экрана камеры БЕЗ учёта сценария. Постоянная установка: конец
    /// сценария её не снимает (экран снимает и возвращает сервис экрана, `camera_screen_service`).
    pub fn install_product_ui_overlay(&self, source: Box<dyn UiFrameSource>) -> ControlDelivery {
        self.control.ui_overlay(UiOverlayCommand::Install(source))
    }

    /// Продукт: снять источник кадра UI экрана камеры (на время сценария). Снятие без установки безвредно.
    pub fn remove_product_ui_overlay(&self) -> ControlDelivery {
        self.control.ui_overlay(UiOverlayCommand::Remove)
    }

    /// Управление рендером для исполнителей продуктовых намерений (место видоискателя от экрана).
    /// Намерения продукта идут мимо учёта сценария: сценарий не должен откатывать то, что решил экран.
    pub fn render_control(&self) -> Arc<dyn RenderControl> {
        Arc::clone(&self.control)
    }

    /// Штатная политика линии кадра — из конфига рендера.
    pub fn configured_present_target(&self) -> PresentTargetSetting {
        PresentTargetSetting {
            policy: self.render_config.present_target.policy,
            late_latch: self.render_config.present_target.late_latch,
            depth_reduction: self.render_config.present_target.depth_reduction,
        }
    }

    /// Сценарий закончился любым путём: вернуть штатные значения тронутых настроек рендера.
    /// Вызывает маршрутизатор в `finish` (до строки результата), сценарии — никогда.
    pub fn render_scenario_ended(&self, commands: &dyn ShellCommands) -> RenderRestoreEffects {
        let touched = self.scenario_claim.take();
        let mut effects = RenderRestoreEffects::default();
        if !touched.any() {
            return effects;
        }
        if touched.ui_overlay {
            // UI первым: стекло над видоискателем не должно пережить сценарий и мешать остальным возвратам.
            let delivery = self.control.ui_overlay(UiOverlayCommand::Remove);
            if !delivery.is_delivered() {
                tracing::warn!(target: LOG_TARGET, setting = "ui_overlay", ?delivery, "снятие источника UI не доставлено");
            }
            effects.adjustments.push(("ui_overlay", delivery));
        }
        if touched.video_probe {
            let delivery = detach_and_disarm_video_path(self.control.as_ref());
            if !delivery.is_delivered() {
                tracing::warn!(target: LOG_TARGET, setting = "video_probe", ?delivery, "отсоединение видеокодера не доставлено");
            }
            effects.adjustments.push(("video_probe", delivery));
        }
        if touched.look {
            // Заявку снимаем и возвращаем вид продукта сами (экрана может не быть: голый видоискатель), а исполнитель
            // вида, заметив снятие, на следующем кадре досылает свой (с учётом чистого вида).
            if let Some(delivery) = self.release_look_for_scenario() {
                if !delivery.is_delivered() {
                    tracing::warn!(target: LOG_TARGET, setting = "look", ?delivery, "возврат вида продукта не доставлен");
                }
                effects.adjustments.push(("look", delivery));
            }
        }
        let mut send = |name: &'static str, adjustment: RenderAdjustment| {
            let delivery = self.control.adjust(adjustment);
            if !delivery.is_delivered() {
                tracing::warn!(target: LOG_TARGET, setting = name, ?delivery, "возврат настройки рендера не доставлен");
            }
            effects.adjustments.push((name, delivery));
        };
        if touched.headroom_bench {
            // Стенд первым: он самый тяжёлый для GPU и тепла.
            send(
                "headroom_bench",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetHeadroomBench(HeadroomBench::Disabled)),
            );
        }
        if touched.gpu_work_suppression {
            // Подавление снимается ДО возврата рисовальщика и стадий (порядок не влияет на корректность: маска не
            // зависит от них и не меняет их): так продуктовая работа GPU возвращается первой и не остаётся
            // выключенной, даже если дальнейший возврат не дойдёт.
            send(
                "gpu_work_suppression",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SuppressGpuWork(GpuWorkSuppression::NONE)),
            );
        }
        if touched.painter {
            send(
                "painter",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetPainter(self.render_config.viewfinder.painter)),
            );
        }
        if touched.isp_stages {
            send(
                "isp_stages",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetIspStages(IspStageSet::ALL)),
            );
        }
        if touched.denoise_mode {
            send(
                "denoise_mode",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseMode(
                    self.render_config.viewfinder.denoise.mode,
                )),
            );
        }
        if touched.denoise_policy {
            send(
                "denoise_policy",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoisePolicy(
                    self.render_config.viewfinder.denoise.policy,
                )),
            );
        }
        if touched.denoise_strength {
            send(
                "denoise_strength",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseStrength(
                    self.render_config.viewfinder.denoise.strength,
                )),
            );
        }
        if touched.denoise_alignment {
            send(
                "denoise_alignment",
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseAlignment(
                    self.render_config.viewfinder.denoise.alignment,
                )),
            );
        }
        if touched.present_target {
            send(
                "present_target",
                RenderAdjustment::PresentTarget(self.configured_present_target()),
            );
        }
        if touched.adpf {
            send("adpf", RenderAdjustment::Adpf(self.render_config.adpf.mode));
        }
        if touched.display_refresh {
            effects.display_refresh = match FrameRate::new(self.render_config.preferred_frame_rate_hz) {
                Ok(rate) => Some(commands.set_preferred_frame_rate(rate)),
                Err(error) => {
                    // Конфиг рендера проверен при старте; сюда не попадаем, но молча не глотаем.
                    tracing::error!(target: LOG_TARGET, %error, "частота экрана из конфига неверна: не возвращена");
                    None
                }
            };
        }
        effects
    }
}

#[cfg(test)]
#[path = "viewfinder_control_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "viewfinder_control_look_tests.rs"]
mod look_tests;

/// Сколько команд видеопути шлёт один переход сценария (`Arm` + `AttachEncoder` или `DetachEncoder` + `Disarm`):
/// подтверждение перехода — когда журнал команд рендера вырос на это число (итог последней — итог перехода).
pub const SCENARIO_VIDEO_COMMANDS_PER_TRANSITION: u64 = 2;

/// Граница старта записи сценария: раньше любого кадра камеры — пишется первый же кадр после подключения.
const SCENARIO_RECORD_FROM_FIRST_FRAME: render_loop::viewfinder::RecordBoundary =
    render_loop::viewfinder::RecordBoundary::from_nanos(0);

/// Граница стопа сценария не позже старта: кодер отключается сразу, хвост не дописывается.
const SCENARIO_STOP_IMMEDIATELY: render_loop::viewfinder::RecordBoundary = SCENARIO_RECORD_FROM_FIRST_FRAME;

/// Отключает кодер сценария и снимает взвод видеопути; итог — доставка последней из двух команд
/// (недоставленное отключение кодера возвращается сразу).
fn detach_and_disarm_video_path(control: &dyn RenderControl) -> ControlDelivery {
    let detached = control.video_probe(VideoProbeCommand::DetachEncoder {
        ends_at: SCENARIO_STOP_IMMEDIATELY,
    });
    if !detached.is_delivered() {
        return detached;
    }
    control.video_probe(VideoProbeCommand::Disarm)
}
