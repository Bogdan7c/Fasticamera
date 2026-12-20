//! Редьюсер экрана: чистая функция `(состояние, действие, конфиг) → (новое состояние, эффекты, итог)`.
//!
//! Без часов, ввода-вывода и случайности: один и тот же вход даёт один и тот же выход. Обработчики
//! разбиты по темам: видоискатель и фокус, меню и настройки, затвор и таймер, факты камеры,
//! экспозиция, время и датчики.
//!
//! # Инварианты
//! * Отказ ([`ActionOutcome::Rejected`]) не меняет состояние, кроме счётчика отказов и метки
//!   последнего известного времени (время идёт и при отказе), и не выдаёт эффектов. Единственное
//!   исключение — обработчик, который явно вызвал [`Ctx::keep_changes_despite_rejection`]
//!   (невалидный размер surface сбрасывает раскладку).
//! * Исключение второе: любое пользовательское действие, кроме подтверждающего тапа Delete, снимает взвод удаления
//!   пресета даже при отказе и при итоге `NoChange` (отмена намерения «удалить» — не изменение значений экрана).
//! * Входное состояние никогда не изменяется (работаем с копией).
//! * Действие, которое ничего не изменило (не считая метки времени) и не выдало эффектов,
//!   получает итог `NoChange`: `Tick` без видимых изменений — тоже `NoChange`.

mod bars;
mod calibration;
mod exposure;
mod facts;
mod look;
mod manual_exposure;
mod menu;
mod mode_change;
mod mode_guard;
mod pip;
mod presets;
mod preview_pause;
mod quicktake;
mod scope_labels;
mod scopes;
mod sensors;
mod settings;
mod settings_debug;
mod settings_scene_sharing;
mod settings_video;
mod shutter;
mod video;
mod video_horizon;
mod video_stabilization_notice;
mod video_sync;
mod video_sync_arming;
mod viewfinder;
mod wheels;
mod white;
mod zoom;

#[cfg(test)]
#[path = "bars_tests.rs"]
mod bars_tests;
#[cfg(test)]
#[path = "calibration_mode_tests.rs"]
mod calibration_mode_tests;
#[cfg(test)]
#[path = "calibration_tests.rs"]
mod calibration_tests;
#[cfg(test)]
#[path = "card_tests.rs"]
mod card_tests;
#[cfg(test)]
#[path = "exposure_tests.rs"]
mod exposure_tests;
#[cfg(test)]
#[path = "facts_tests.rs"]
mod facts_tests;
#[cfg(test)]
#[path = "flash_tests.rs"]
mod flash_tests;
#[cfg(test)]
#[path = "look_tests.rs"]
mod look_tests;
#[cfg(test)]
#[path = "manual_exposure_tests.rs"]
mod manual_exposure_tests;
#[cfg(test)]
#[path = "menu_tests.rs"]
mod menu_tests;
#[cfg(test)]
#[path = "mode_guard_tests.rs"]
mod mode_guard_tests;
#[cfg(test)]
#[path = "pip_tests.rs"]
mod pip_tests;
#[cfg(test)]
#[path = "presets_tests.rs"]
mod presets_tests;
#[cfg(test)]
#[path = "preview_pause_tests.rs"]
mod preview_pause_tests;
#[cfg(test)]
#[path = "saving_tests.rs"]
mod saving_tests;
#[cfg(test)]
#[path = "scope_labels_tests.rs"]
mod scope_labels_tests;
#[cfg(test)]
#[path = "scopes_tests.rs"]
mod scopes_tests;
#[cfg(test)]
#[path = "sensors_tests.rs"]
mod sensors_tests;
#[cfg(test)]
#[path = "settings_debug_scenes_tests.rs"]
mod settings_debug_scenes_tests;
#[cfg(test)]
#[path = "settings_debug_tests.rs"]
mod settings_debug_tests;
#[cfg(test)]
#[path = "settings_scene_sharing_tests.rs"]
mod settings_scene_sharing_tests;
#[cfg(test)]
#[path = "settings_tests.rs"]
mod settings_tests;
#[cfg(test)]
#[path = "shutter_tests.rs"]
mod shutter_tests;
#[cfg(test)]
#[path = "standby_tests.rs"]
mod standby_tests;
#[cfg(test)]
#[path = "thumbnail_tests.rs"]
mod thumbnail_tests;
#[cfg(test)]
#[path = "video_finishing_tests.rs"]
mod video_finishing_tests;
#[cfg(test)]
#[path = "video_horizon_tests.rs"]
mod video_horizon_tests;
#[cfg(test)]
#[path = "video_quick_ui_tests.rs"]
mod video_quick_ui_tests;
#[cfg(test)]
#[path = "video_raw_scene_tests.rs"]
mod video_raw_scene_tests;
#[cfg(test)]
#[path = "video_shutter_wish_tests.rs"]
mod video_shutter_wish_tests;
#[cfg(test)]
#[path = "video_stabilization_notice_tests.rs"]
mod video_stabilization_notice_tests;
#[cfg(test)]
#[path = "video_sync_arming_tests.rs"]
mod video_sync_arming_tests;
#[cfg(test)]
#[path = "video_sync_tests.rs"]
mod video_sync_tests;
#[cfg(test)]
#[path = "video_tests.rs"]
mod video_tests;
#[cfg(test)]
#[path = "viewfinder_display_roll_tests.rs"]
mod viewfinder_display_roll_tests;
#[cfg(test)]
#[path = "viewfinder_tests.rs"]
mod viewfinder_tests;
#[cfg(test)]
#[path = "wheels_tests.rs"]
mod wheels_tests;
#[cfg(test)]
#[path = "white_section_tests.rs"]
mod white_section_tests;
#[cfg(test)]
#[path = "white_tests.rs"]
mod white_tests;
#[cfg(test)]
#[path = "zoom_gesture_tests.rs"]
mod zoom_gesture_tests;
#[cfg(test)]
#[path = "zoom_tests.rs"]
mod zoom_tests;

use shell_contract::clock::MonotonicNanos;

use crate::action::ScreenAction;
use crate::config::ScreenConfig;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::settings_view::ClearTarget;
use crate::state::ScreenState;

/// Результат применения действия.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenTransition {
    /// Новое состояние.
    pub state: ScreenState,
    /// Намерения наружу, в порядке исполнения.
    pub effects: Vec<Effect>,
    /// Явный итог действия.
    pub outcome: ActionOutcome,
}

/// Рабочий контекст обработчиков: изменяемая копия состояния, список эффектов и конфиг.
pub(crate) struct Ctx<'a> {
    pub(crate) state: &'a mut ScreenState,
    pub(crate) effects: &'a mut Vec<Effect>,
    pub(crate) config: &'a ScreenConfig,
    /// Выставляется обработчиком, чьи изменения должны пережить отказ.
    keeps_changes_on_rejection: bool,
}

impl Ctx<'_> {
    /// Изменения этого действия сохраняются, даже если итог — отказ (эффекты всё равно отбрасываются).
    /// Нужен, когда отказ сам по себе делает прежнее состояние неверным, а не просто «не применяется».
    pub(crate) fn keep_changes_despite_rejection(&mut self) {
        self.keeps_changes_on_rejection = true;
    }

    pub(crate) fn emit(&mut self, effect: Effect) {
        self.effects.push(effect);
    }
}

/// Применяет действие к состоянию.
pub fn reduce(state: &ScreenState, action: ScreenAction, config: &ScreenConfig) -> ScreenTransition {
    let mut next = state.clone();
    if let Some(moment) = moment_of(&action) {
        next.last_time = next.last_time.max(moment);
    }
    // Взвод удаления снимается ДО обработчика (он увидит `Idle`) и заново ПОСЛЕ отказа: отказ откатывает рабочую
    // копию, но отменённое намерение «удалить» не должно воскреснуть от неудачного тапа по чему-то другому.
    let disarm_delete = presets::should_disarm_delete(state, &action);
    if disarm_delete {
        next.calibration
            .set_delete_confirmation(crate::calibration::DeleteConfirmation::Idle);
    }
    let mut effects = Vec::new();
    let (outcome, keeps_changes_on_rejection) = {
        let mut ctx = Ctx {
            state: &mut next,
            effects: &mut effects,
            config,
            keeps_changes_on_rejection: false,
        };
        let outcome = dispatch(&mut ctx, action);
        (outcome, ctx.keeps_changes_on_rejection)
    };
    match outcome {
        ActionOutcome::Rejected(reason) if keeps_changes_on_rejection => {
            next.rejections.record(reason);
            ScreenTransition {
                state: next,
                effects: Vec::new(),
                outcome,
            }
        }
        ActionOutcome::Rejected(reason) => {
            let mut rejected = reject(state, reason, next.last_time);
            if disarm_delete {
                rejected
                    .state
                    .calibration
                    .set_delete_confirmation(crate::calibration::DeleteConfirmation::Idle);
            }
            rejected
        }
        ActionOutcome::Applied if effects.is_empty() && is_unchanged_apart_from_time(state, &mut next) => {
            ScreenTransition {
                state: next,
                effects,
                outcome: ActionOutcome::NoChange(NoChangeReason::ValueUnchanged),
            }
        }
        outcome => ScreenTransition {
            state: next,
            effects,
            outcome,
        },
    }
}

/// Совпадает ли `next` со старым состоянием, не считая метки времени (она продвигается каждым
/// `Tick` и сама по себе изменением экрана не является).
fn is_unchanged_apart_from_time(state: &ScreenState, next: &mut ScreenState) -> bool {
    let advanced_time = next.last_time;
    next.last_time = state.last_time;
    let unchanged = *next == *state;
    next.last_time = advanced_time;
    unchanged
}

/// Отказ: состояние как было, плюс счётчик причины и продвинутое время (иначе индикатор,
/// созданный позже по факту камеры, получил бы устаревшее `since`).
fn reject(state: &ScreenState, reason: Rejection, advanced_time: MonotonicNanos) -> ScreenTransition {
    let mut unchanged = state.clone();
    unchanged.last_time = advanced_time;
    unchanged.rejections.record(reason);
    ScreenTransition {
        state: unchanged,
        effects: Vec::new(),
        outcome: ActionOutcome::Rejected(reason),
    }
}

/// Момент времени, который несёт действие (если несёт).
fn moment_of(action: &ScreenAction) -> Option<MonotonicNanos> {
    match action {
        ScreenAction::ViewfinderTapped { at, .. }
        | ScreenAction::ViewfinderLongPressed { at, .. }
        | ScreenAction::ExposureDragged { at, .. }
        | ScreenAction::FocusSunHeld { at }
        | ScreenAction::ShutterTapped { at }
        | ScreenAction::VolumeKey { at, .. }
        | ScreenAction::ZoomStopTapped { at, .. }
        | ScreenAction::ZoomStripPressBegan { at }
        | ScreenAction::ZoomStripPressEnded { at }
        | ScreenAction::ZoomWheelTouched { at }
        | ScreenAction::ZoomWheelReleased { at }
        | ScreenAction::ZoomWheelDragged { at, .. }
        | ScreenAction::ZoomPinchBegan { at }
        | ScreenAction::ZoomPinchChanged { at, .. }
        | ScreenAction::ZoomPinchEnded { at }
        | ScreenAction::FlipCameraRequested { at }
        | ScreenAction::PipDragBegan { at, .. }
        | ScreenAction::PipDragged { at, .. }
        | ScreenAction::PipDragEnded { at }
        | ScreenAction::PipPinchBegan { at }
        | ScreenAction::PipPinchChanged { at, .. }
        | ScreenAction::PipPinchEnded { at }
        | ScreenAction::PipDoubleTapped { at, .. }
        | ScreenAction::VideoPauseResumeTapped { at }
        | ScreenAction::VideoStillShutterTapped { at }
        | ScreenAction::QuickTakeBegan { at }
        | ScreenAction::QuickTakeDragged { at, .. }
        | ScreenAction::QuickTakeEnded { at }
        | ScreenAction::VideoHorizonFactsChanged { at, .. } => Some(*at),
        ScreenAction::Tick(now) => Some(*now),
        _ => None,
    }
}

/// Применяет действие, а затем сверяет спрос на тёплого соседа: любое действие могло открыть колесо, начать
/// щипок или закрыть их, а переход спроса обязан дойти до движка (см. `zoom::sync_standby_demand`).
/// Отказ состояние не меняет, поэтому сверять после него нечего.
fn dispatch(ctx: &mut Ctx<'_>, action: ScreenAction) -> ActionOutcome {
    // Память съёмки: слепок до и сравнение после — одно место на все причины изменения (кроме самого восстановления).
    let shooting_watch =
        (!matches!(action, ScreenAction::ShootingRestored(_))).then(|| settings::ShootingWatch::capture(ctx));
    let recording_was_locked = video_sync_arming::capture_recording_lock(ctx);
    let outcome = dispatch_action(ctx, action);
    if !matches!(outcome, ActionOutcome::Rejected(_))
        && let Some(watch) = shooting_watch
    {
        watch.emit_if_changed(ctx);
    }
    if !matches!(outcome, ActionOutcome::Rejected(_)) {
        zoom::sync_standby_demand(ctx);
        // Режим, поворот, размер surface и выбор прибора вместе решают, какой запрос прибора нужен рендеру.
        calibration::sync_after_action(ctx);
        // Режим, настройки, сторона камеры и конец записи вместе решают, какой взвод превью видео нужен службе.
        video_sync_arming::reconcile_preview_arming(ctx, recording_was_locked);
        // Режим и настройка стабилизации решают, живёт ли дебаунс индикатора горизонта; время идёт и без фактов.
        video_horizon::sync_after_action(ctx);
    }
    outcome
}

fn dispatch_action(ctx: &mut Ctx<'_>, action: ScreenAction) -> ActionOutcome {
    if let Err(rejected) = settings::require_page_closed(ctx, &action) {
        return rejected;
    }
    if let Err(rejected) = preview_pause::require_preview_running(ctx, &action) {
        return rejected;
    }
    if let Err(rejected) = mode_guard::require_camera_controls(ctx, &action) {
        return rejected;
    }
    match action {
        ScreenAction::ViewfinderTapped { point, at } => viewfinder::on_tap(ctx, point, at),
        ScreenAction::ViewfinderLongPressed { point, at } => viewfinder::on_long_press(ctx, point, at),
        ScreenAction::ExposureDragged { requested, at } => exposure::on_drag(ctx, requested, at),
        ScreenAction::FocusSunHeld { at } => exposure::on_sun_held(ctx, at),
        ScreenAction::ExposureResetRequested => exposure::on_reset(ctx),
        ScreenAction::ExposurePanelCloseRequested => exposure::on_panel_close(ctx),
        ScreenAction::ModeSelected(mode) => menu::on_mode_selected(ctx, mode),
        ScreenAction::ControlsMenuOpenRequested => menu::on_open(ctx),
        ScreenAction::ControlsMenuCloseRequested => menu::on_close(ctx),
        ScreenAction::ControlsItemSelected(tool) => menu::on_item_selected(ctx, tool),
        ScreenAction::SubmenuOptionSelected(option) => menu::on_option_selected(ctx, option),
        ScreenAction::SubmenuBackRequested => menu::on_submenu_back(ctx),
        ScreenAction::StripToolTapped(tool) => menu::on_strip_tool_tapped(ctx, tool),
        ScreenAction::ShutterTapped { at } => shutter::on_shutter_button(ctx, at),
        ScreenAction::VolumeKey { phase, at } => shutter::on_volume_key(ctx, phase, at),
        ScreenAction::ThumbnailTapped => shutter::on_thumbnail_tapped(ctx),
        ScreenAction::CaptureSecured { request } => shutter::on_capture_secured(ctx, request),
        ScreenAction::CaptureFinished { request, outcome } => shutter::on_capture_finished(ctx, request, outcome),
        ScreenAction::CameraFactsChanged(facts) => facts::on_facts_changed(ctx, facts),
        ScreenAction::DeviceOrientationChanged(orientation) => sensors::on_orientation(ctx, orientation),
        ScreenAction::GravityChanged(gravity) => sensors::on_gravity(ctx, gravity),
        ScreenAction::Tick(now) => sensors::on_tick(ctx, now),
        ScreenAction::SurfaceResized(size) => sensors::on_surface_resized(ctx, size),
        ScreenAction::SafeAreaChanged(insets) => sensors::on_safe_area(ctx, insets),
        ScreenAction::ZoomStopTapped { stop, at } => zoom::on_stop_tapped(ctx, stop, at),
        ScreenAction::ZoomStripPressBegan { at } => zoom::on_strip_press_began(ctx, at),
        ScreenAction::ZoomStripPressEnded { at } => zoom::on_strip_press_ended(ctx, at),
        ScreenAction::ZoomWheelTouched { at } => zoom::on_wheel_touched(ctx, at),
        ScreenAction::ZoomWheelReleased { at } => zoom::on_wheel_released(ctx, at),
        ScreenAction::ZoomWheelDragged { requested, at } => zoom::on_wheel_dragged(ctx, requested, at),
        ScreenAction::ZoomPinchBegan { at } => zoom::on_pinch_began(ctx, at),
        ScreenAction::ZoomPinchChanged { scale, at } => zoom::on_pinch_changed(ctx, scale, at),
        ScreenAction::ZoomPinchEnded { at } => zoom::on_pinch_ended(ctx, at),
        ScreenAction::FlipCameraRequested { at } => zoom::on_flip(ctx, at),
        ScreenAction::DualCamToggled(toggle) => pip::on_toggle(ctx, toggle),
        ScreenAction::PipDragBegan { point, at } => pip::on_drag_began(ctx, point, at),
        ScreenAction::PipDragged {
            delta_x_pt,
            delta_y_pt,
            at,
        } => pip::on_dragged(ctx, delta_x_pt, delta_y_pt, at),
        ScreenAction::PipDragEnded { at } => pip::on_drag_ended(ctx, at),
        ScreenAction::PipPinchBegan { at } => pip::on_pinch_began(ctx, at),
        ScreenAction::PipPinchChanged { scale, at } => pip::on_pinch_changed(ctx, scale, at),
        ScreenAction::PipPinchEnded { at } => pip::on_pinch_ended(ctx, at),
        ScreenAction::PipDoubleTapped { point, at } => pip::on_double_tap(ctx, point, at),
        ScreenAction::Look(intent) => look::on_look(ctx, intent),
        ScreenAction::Scopes(intent) => scopes::on_scopes(ctx, intent),
        ScreenAction::LookFactsChanged(facts) => look::on_facts_changed(ctx, *facts),
        ScreenAction::LookStartupProblem(kind) => look::on_startup_problem(ctx, kind),
        ScreenAction::LookWhiteStopsChanged(stops) => look::on_white_stops_changed(ctx, stops),
        ScreenAction::ScopeLabelsChanged(labels) => scope_labels::on_scope_labels_changed(ctx, labels),
        ScreenAction::KnobDragged { knob, value } => calibration::on_knob_dragged(ctx, knob, value),
        ScreenAction::BandKnobDragged { band, axis, value } => {
            calibration::on_band_knob_dragged(ctx, band, axis, value)
        }
        ScreenAction::ControlViewSelected(view) => wheels::on_control_view_selected(ctx, view),
        ScreenAction::ScalesScrollRemembered { offset_pt } => wheels::on_scales_scroll_remembered(ctx, offset_pt),
        ScreenAction::WheelSelected(zone) => wheels::on_wheel_selected(ctx, zone),
        ScreenAction::WheelPushDragged { zone, push } => wheels::on_wheel_push_dragged(ctx, zone, push),
        ScreenAction::WheelRingDragged { zone, ring } => wheels::on_wheel_ring_dragged(ctx, zone, ring),
        ScreenAction::PrimaryDragged { zone, channel, value } => bars::on_primary_dragged(ctx, zone, channel, value),
        ScreenAction::ToneBaseSelected(base) => calibration::on_tone_base_selected(ctx, base),
        ScreenAction::ResetControlTapped(control) => calibration::on_reset_control(ctx, control),
        ScreenAction::ScopeKindSelected(kind) => calibration::on_scope_kind_selected(ctx, kind),
        ScreenAction::VectorscopeAxesSelected(axes) => calibration::on_axes_selected(ctx, axes),
        ScreenAction::VectorscopeZoomSelected(zoom) => calibration::on_zoom_selected(ctx, zoom),
        ScreenAction::HistogramModeSelected(mode) => calibration::on_histogram_mode_selected(ctx, mode),
        ScreenAction::CieDiagramSelected(diagram) => calibration::on_cie_diagram_selected(ctx, diagram),
        ScreenAction::CleanViewPressed => calibration::on_clean_view_pressed(ctx),
        ScreenAction::CleanViewReleased => calibration::on_clean_view_released(ctx),
        ScreenAction::BandSelected(band) => calibration::on_band_selected(ctx, band),
        ScreenAction::PresetSelected(preset) => presets::on_preset_selected(ctx, preset),
        ScreenAction::DiscardEditsTapped => presets::on_discard_edits(ctx),
        ScreenAction::OverwritePresetTapped => presets::on_overwrite_preset(ctx),
        ScreenAction::CreatePresetTapped => presets::on_create_preset(ctx),
        ScreenAction::RenamePresetTapped(preset) => presets::on_rename_preset(ctx, preset),
        ScreenAction::DeletePresetTapped(preset) => presets::on_delete_preset(ctx, preset),
        ScreenAction::TextRequestIssued { id } => {
            if settings_video::try_claim_text_request_id(ctx, id) {
                ActionOutcome::Applied
            } else {
                presets::on_text_request_issued(ctx, id)
            }
        }
        ScreenAction::TextRequestNotSent => {
            if settings_video::try_clear_text_request_not_sent(ctx) {
                ActionOutcome::Applied
            } else {
                presets::on_text_request_not_sent(ctx)
            }
        }
        ScreenAction::TextInputFinished(result) => {
            if let Some(outcome) = settings_video::try_finish_numeric_input(ctx, &result) {
                outcome
            } else {
                presets::on_text_input_finished(ctx, result)
            }
        }
        ScreenAction::ProblemDismissed { number } => look::on_problem_dismissed(ctx, number),
        ScreenAction::ScopeDemandLost => calibration::on_scope_demand_lost(ctx),
        ScreenAction::WhiteButtonTapped => white::on_button_tapped(ctx),
        ScreenAction::WhiteButtonLongPressed => white::on_button_long_pressed(ctx),
        ScreenAction::WhiteAutoTapped => white::on_auto_tapped(ctx),
        ScreenAction::WhitePhoneTapped => white::on_phone_tapped(ctx),
        ScreenAction::WhiteLightSelected(index) => white::on_light_selected(ctx, index),
        ScreenAction::WhiteAxisSelected(axis) => white::on_axis_selected(ctx, axis),
        ScreenAction::WhiteTemperatureDragged(temperature) => white::on_temperature_dragged(ctx, temperature),
        ScreenAction::WhiteTintDragged(tint) => white::on_tint_dragged(ctx, tint),
        ScreenAction::WhiteTakeNotDelivered => white::on_take_not_delivered(ctx),
        ScreenAction::WhiteFollowNotDelivered => white::on_follow_not_delivered(ctx),
        ScreenAction::ManualExposureButtonTapped => manual_exposure::on_button_tapped(ctx),
        ScreenAction::ManualExposureButtonLongPressed => manual_exposure::on_button_long_pressed(ctx),
        ScreenAction::ManualShutterDragged(shutter) => manual_exposure::on_shutter_dragged(ctx, shutter),
        ScreenAction::ManualIsoDragged(iso) => manual_exposure::on_iso_dragged(ctx, iso),
        ScreenAction::ManualShutterAutoTapped => manual_exposure::on_shutter_auto_tapped(ctx),
        ScreenAction::ManualIsoAutoTapped => manual_exposure::on_iso_auto_tapped(ctx),
        ScreenAction::SettingsFactsChanged(snapshot) => {
            let outcome = settings::on_facts_changed(ctx, snapshot);
            settings_video::release_unused_saf_tree(ctx);
            outcome
        }
        ScreenAction::DebugBadgeFactChanged(visibility) => settings::on_debug_badge_changed(ctx, visibility),
        ScreenAction::PausePreviewFactChanged(switch) => preview_pause::on_fact_changed(ctx, switch),
        ScreenAction::SettingRejected(rejected) => settings::on_setting_rejected(ctx, rejected),
        ScreenAction::ShootingRestored(restored) => settings::on_shooting_restored(ctx, restored),
        ScreenAction::SettingsPagePushed(page) => settings::on_page_pushed(ctx, page),
        ScreenAction::SettingChangeRequested(change) => settings::on_change_requested(ctx, change),
        ScreenAction::SettingsBackRequested => settings::on_back(ctx),
        ScreenAction::SettingsSliderKeyboardRequested(target) => {
            settings_video::on_slider_keyboard_requested(ctx, target)
        }
        ScreenAction::ClearJournalsTapped => settings_debug::on_clear_tapped(ctx, ClearTarget::Journals),
        ScreenAction::ClearScenesTapped => settings_debug::on_clear_tapped(ctx, ClearTarget::Scenes),
        ScreenAction::SceneSharingTapped => settings_scene_sharing::on_tapped(ctx),
        ScreenAction::SceneSharingSwitchRestored(switch) => settings_scene_sharing::on_switch_restored(ctx, switch),
        ScreenAction::SceneSharingStatusChanged(status) => settings_scene_sharing::on_status_changed(ctx, status),
        ScreenAction::SafPickerRequested(target) => settings_video::on_saf_picker_requested(ctx, target),
        ScreenAction::SafDirectoryRequestIssued { id, target } => {
            settings_video::on_saf_request_issued(ctx, id, target)
        }
        ScreenAction::SafDirectoryRequestNotSent => settings_video::on_saf_request_not_sent(ctx),
        ScreenAction::SafDirectoryPicked(result) => settings_video::on_saf_picked(ctx, result),
        ScreenAction::VideoFactsChanged(facts) => video::on_facts_changed(ctx, facts),
        ScreenAction::VideoRecorderUpdated(update) => video_sync::on_recorder_updated(ctx, update),
        ScreenAction::VideoCommandSubmitted { kind, submission } => {
            video_sync::on_command_submitted(ctx, kind, submission)
        }
        ScreenAction::VideoFormatPillTapped => video::on_format_pill_tapped(ctx),
        ScreenAction::VideoResolutionSelected(resolution) => video::on_resolution_selected(ctx, resolution),
        ScreenAction::VideoFpsSelected(fps) => video::on_fps_selected(ctx, fps),
        ScreenAction::VideoColorProfileSelected(profile) => video::on_color_selected(ctx, profile),
        ScreenAction::VideoViewAssistToggled => video::on_view_assist_toggled(ctx),
        ScreenAction::VideoPauseResumeTapped { at } => video::on_pause_resume_tapped(ctx, at),
        ScreenAction::VideoStillShutterTapped { at } => video::on_still_shutter_tapped(ctx, at),
        ScreenAction::ManualShutterPresetSelected(preset) => manual_exposure::on_preset_selected(ctx, preset),
        ScreenAction::QuickTakeBegan { at } => quicktake::on_began(ctx, at),
        ScreenAction::QuickTakeDragged { delta_x_pt, at } => quicktake::on_dragged(ctx, delta_x_pt, at),
        ScreenAction::QuickTakeEnded { at } => quicktake::on_ended(ctx, at),
        ScreenAction::QuickTakeCancelled => quicktake::on_cancelled(ctx),
        ScreenAction::VideoAssistantOverlaysChanged(flags) => video::on_assistant_overlays_changed(ctx, flags),
        ScreenAction::VideoHorizonFactsChanged { facts, at } => video_horizon::on_facts_changed(ctx, facts, at),
    }
}
