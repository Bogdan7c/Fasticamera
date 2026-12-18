//! Настройки приложения в редьюсере (16, решения 346–357): снимок настроек, страница и память съёмки.
//!
//! # Инварианты
//! * Экран значения настроек не хранит: снимок только принимается (`SettingsView`), изменение уходит владельцу
//!   эффектом `Effect::Settings` и вступает в силу, когда придёт новый снимок.
//! * Пока страница открыта, затвор, клавиши громкости, видоискатель, зум и шторка не работают
//!   ([`require_page_closed`]); камера при этом на паузе — это решает приложение по `camera_activity_wish()`.
//! * Память съёмки ([`ShootingWatch`]): любое изменение aspect, RAW или EV, а также включение тумблера
//!   «Сохранять …» снимком, кроме самого восстановления, даёт `Effect::RememberShooting` — одним местом, а не
//!   россыпью эффектов по обработчикам.

use std::sync::Arc;

use camera_contract::control::ExposureBias;
use settings_contract::{
    Preserve, PreserveSettings, RestoredShooting, SettingChange, SettingItem, SettingRejected, SettingsSnapshot,
    ShootingMemory,
};
use shell_contract::haptics::HapticPattern;

use super::{Ctx, exposure, menu, shutter};
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::facts::CameraPresence;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::settings::{AspectRatio, RawCapture};
use crate::settings_page::SliderTarget;
use crate::settings_view::DebugBadgeVisibility;
use crate::settings_view::memory::{
    aspect_of_remembered, raw_of_remembered, remembered_aspect, remembered_bias, remembered_raw,
};
use crate::settings_view::{BackOutcome, SettingsPage};

/// Действия, которым страница настроек не даёт работать (решение 350: камера на паузе, снимать нельзя).
const fn is_blocked_by_page(action: &ScreenAction) -> bool {
    matches!(
        action,
        ScreenAction::ViewfinderTapped { .. }
            | ScreenAction::ViewfinderLongPressed { .. }
            | ScreenAction::ExposureDragged { .. }
            | ScreenAction::FocusSunHeld { .. }
            | ScreenAction::ExposureResetRequested
            | ScreenAction::ExposurePanelCloseRequested
            | ScreenAction::ModeSelected(_)
            | ScreenAction::ControlsMenuOpenRequested
            | ScreenAction::ControlsMenuCloseRequested
            | ScreenAction::ControlsItemSelected(_)
            | ScreenAction::SubmenuOptionSelected(_)
            | ScreenAction::SubmenuBackRequested
            | ScreenAction::StripToolTapped(_)
            | ScreenAction::ShutterTapped { .. }
            | ScreenAction::VolumeKey { .. }
            | ScreenAction::ThumbnailTapped
            | ScreenAction::ZoomStopTapped { .. }
            | ScreenAction::ZoomStripPressBegan { .. }
            | ScreenAction::ZoomStripPressEnded { .. }
            | ScreenAction::ZoomWheelTouched { .. }
            | ScreenAction::ZoomWheelReleased { .. }
            | ScreenAction::ZoomWheelDragged { .. }
            | ScreenAction::ZoomPinchBegan { .. }
            | ScreenAction::ZoomPinchChanged { .. }
            | ScreenAction::ZoomPinchEnded { .. }
            | ScreenAction::FlipCameraRequested { .. }
            | ScreenAction::DualCamToggled(_)
            | ScreenAction::PipDragBegan { .. }
            | ScreenAction::PipDragged { .. }
            | ScreenAction::PipDragEnded { .. }
            | ScreenAction::PipPinchBegan { .. }
            | ScreenAction::PipPinchChanged { .. }
            | ScreenAction::PipPinchEnded { .. }
            | ScreenAction::PipDoubleTapped { .. }
            | ScreenAction::WhiteButtonTapped
            | ScreenAction::WhiteButtonLongPressed
            | ScreenAction::WhiteAutoTapped
            | ScreenAction::WhitePhoneTapped
            | ScreenAction::ManualExposureButtonTapped
            | ScreenAction::ManualExposureButtonLongPressed
            | ScreenAction::ManualShutterDragged(_)
            | ScreenAction::ManualIsoDragged(_)
            | ScreenAction::ManualShutterAutoTapped
            | ScreenAction::ManualIsoAutoTapped
            | ScreenAction::VideoFormatPillTapped
            | ScreenAction::VideoResolutionSelected(_)
            | ScreenAction::VideoFpsSelected(_)
            | ScreenAction::VideoColorProfileSelected(_)
            | ScreenAction::VideoViewAssistToggled
            | ScreenAction::VideoPauseResumeTapped { .. }
            | ScreenAction::VideoStillShutterTapped { .. }
            | ScreenAction::ManualShutterPresetSelected(_)
            | ScreenAction::QuickTakeBegan { .. }
            | ScreenAction::QuickTakeDragged { .. }
            | ScreenAction::QuickTakeEnded { .. }
            | ScreenAction::QuickTakeCancelled
    )
}

/// Охрана: при открытой странице действия камеры и съёмки отвергаются явным отказом (счётчик), а не молча.
/// Окончания жестов (`...Ended`, `...Released`) тоже здесь: жест, начатый до открытия, не должен ничего менять.
pub(super) fn require_page_closed(ctx: &Ctx<'_>, action: &ScreenAction) -> Result<(), ActionOutcome> {
    if ctx.state.is_settings_page_open() && is_blocked_by_page(action) {
        return Err(ActionOutcome::Rejected(Rejection::SettingsPageOpen));
    }
    Ok(())
}

/// Пункт шторки «Settings»: открывает страницу, шторка закрыта (решение 354; после выхода — PHOTO с закрытой шторкой).
pub(super) fn open_page_from_menu(ctx: &mut Ctx<'_>) {
    ctx.state.panel = crate::state::PanelState::Closed;
    // Идущий отсчёт таймера и рамка фокуса не должны пережить паузу камеры.
    shutter::cancel_countdown(ctx.state);
    ctx.state.focus.hide();
    ctx.state.settings_view.open_main_page();
}

/// Приложение сообщило действующее состояние значка «Debug»: экран его запоминает и рисует.
pub(super) fn on_debug_badge_changed(ctx: &mut Ctx<'_>, visibility: DebugBadgeVisibility) -> ActionOutcome {
    ctx.state.settings_view.accept_debug_badge(visibility);
    ActionOutcome::Applied
}

pub(super) fn on_facts_changed(ctx: &mut Ctx<'_>, snapshot: Arc<SettingsSnapshot>) -> ActionOutcome {
    let previous_config = ctx.state.exposure_config();
    let previous_fps = ctx.state.effective_video_fps();
    let previous_video = ctx.state.settings_view.video();
    let previous_storage = previous_video.storage.clone();
    ctx.state.settings_view.accept_snapshot(Arc::clone(&snapshot));
    // Смена формата могла перевести стабилизацию на ближайший доступный режим: человеку надо сказать об этом.
    super::video_stabilization_notice::announce_fallback_if_any(ctx, &previous_video);
    // Значение ползунка, о вводе которого говорит уведомление, сдвинулось другим путём: уведомление устарело.
    if let Some(notice) = ctx.state.settings_view.numeric_notice()
        && notice.is_outdated_by(&previous_video, &snapshot.settings.video)
    {
        ctx.state.settings_view.forget_numeric_notice_of(notice.target);
    }
    // Уведомление выбора папки/USB относилось к прежнему месту записи: новое место (любым путём) его гасит.
    if snapshot.settings.video.storage != previous_storage {
        ctx.state.settings_view.set_saf_notice(None);
    }
    let current_config = ctx.state.exposure_config();
    // Шаг или размах EV сменились: шкала и камера должны остаться согласованными (решение 346).
    if current_config != previous_config {
        let value_moved = ctx.state.exposure.reconfigure(&previous_config, &current_config);
        if value_moved {
            exposure::send_or_defer_bias(ctx);
        }
    }
    super::pip::on_settings_snapshot(ctx, &snapshot);
    if let crate::state::PanelState::Submenu(tool) = ctx.state.panel
        && !ctx.state.is_tool_available(tool)
    {
        ctx.state.panel = crate::state::PanelState::Closed;
    }
    let current_fps = ctx.state.effective_video_fps();
    if current_fps != previous_fps {
        super::video::sync_manual_shutter_to_fps(ctx, current_fps);
    }
    ActionOutcome::Applied
}

pub(super) fn on_setting_rejected(ctx: &mut Ctx<'_>, rejected: SettingRejected) -> ActionOutcome {
    // Отказ по месту записи после удачного пикера: выбранный каталог так и не принят, его право не должно утечь.
    if rejected.item == SettingItem::VideoStorageDestination {
        super::settings_video::release_rejected_saf_proposal(ctx);
    }
    // Значение на странице остаётся из снимка (оно не менялось); пользователь узнаёт об отказе хаптикой.
    ctx.state.settings_view.note_rejection();
    ctx.emit(Effect::Haptic(HapticPattern::Error));
    ActionOutcome::Applied
}

pub(super) fn on_page_pushed(ctx: &mut Ctx<'_>, page: SettingsPage) -> ActionOutcome {
    if !ctx.state.is_settings_page_open() {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    if !page.exists() || page == SettingsPage::Main {
        return ActionOutcome::Rejected(Rejection::UnknownSettingsPage);
    }
    ctx.state.settings_view.push_page(page);
    ActionOutcome::Applied
}

pub(super) fn on_change_requested(ctx: &mut Ctx<'_>, change: SettingChange) -> ActionOutcome {
    if !ctx.state.is_settings_page_open() {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    // Тап по уже отмеченному умолчанию (`Settings → Video`): ничего не меняется и владельцу не уходит —
    // иначе живое значение с экрана съёмки (например, 4K при умолчании 1080p) молча сбросилось бы.
    if let SettingChange::VideoDefault(choice) = change
        && ctx
            .state
            .settings_view
            .snapshot()
            .is_some_and(|snapshot| snapshot.settings.video_default_holds(choice))
    {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    forget_notices_outdated_by(ctx, &change);
    super::settings_debug::cancel_confirmation_on_other_row(ctx);
    ctx.emit(Effect::Settings(change));
    ActionOutcome::Applied
}

/// Новый выбор пользователя делает устаревшими уведомления о прежнем: выбор места записи (в том числе повторный
/// `DCIM`) гасит уведомление пикера, новое значение ползунка — уведомление его ввода с клавиатуры.
fn forget_notices_outdated_by(ctx: &mut Ctx<'_>, change: &SettingChange) {
    let view = &mut ctx.state.settings_view;
    match change {
        SettingChange::VideoStorageDestination(_) => view.set_saf_notice(None),
        SettingChange::VideoBitratePreset(_) => view.forget_numeric_notice_of(SliderTarget::VideoManualBitrateMbps),
        SettingChange::VideoStabilizationSensitivity(_) => {
            view.forget_numeric_notice_of(SliderTarget::VideoStabilizationSensitivity)
        }
        SettingChange::VideoAudioGainDb(_) => view.forget_numeric_notice_of(SliderTarget::VideoAudioGainDb),
        _ => {}
    }
}

pub(super) fn on_back(ctx: &mut Ctx<'_>) -> ActionOutcome {
    match ctx.state.settings_view.go_back() {
        BackOutcome::NothingOpen => ActionOutcome::Rejected(Rejection::SettingsPageClosed),
        // Закрытие страницы возвращает на PHOTO с закрытой шторкой (iOS возвращает к камере, не в меню).
        BackOutcome::PoppedToParent | BackOutcome::ClosedPage => ActionOutcome::Applied,
    }
}

/// Восстановление памяти съёмки при старте: поля применяются так, как будто их выбрал пользователь, но
/// `RememberShooting` за это не уходит (иначе только что прочитанное писалось бы обратно).
pub(super) fn on_shooting_restored(ctx: &mut Ctx<'_>, restored: RestoredShooting) -> ActionOutcome {
    if restored == RestoredShooting::default() {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    if let Some(aspect) = restored.aspect {
        menu::change_aspect(ctx, aspect_of_remembered(aspect));
    }
    if let Some(raw) = restored.raw {
        ctx.state.settings.raw = raw_of_remembered(raw);
    }
    if let Some(bias) = restored.exposure_bias {
        // Значение словаря проверено на конечность, но `ExposureBias` строится отдельной проверкой: отказ — явный.
        let Ok(requested) = ExposureBias::from_ev(bias.value()) else {
            return ActionOutcome::Rejected(Rejection::UnsupportedOption);
        };
        let config = ctx.state.exposure_config();
        let steps = ctx.state.exposure.quantize(requested, &config);
        ctx.state.exposure.set_by_user(steps);
        // Камера может быть ещё не живой (старт): тогда значение уйдёт ей, когда она станет живой.
        exposure::send_or_defer_bias(ctx);
    }
    ActionOutcome::Applied
}

/// Слепок живого состояния съёмки до действия; после действия сравнивается и при отличии выдаёт `RememberShooting`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ShootingWatch {
    aspect: AspectRatio,
    raw: RawCapture,
    exposure_ev: f32,
    /// Тумблеры «Сохранять …» из принятого снимка; `None` — снимка ещё не было (старт до ответа хранилища).
    preserve: Option<PreserveSettings>,
}

impl ShootingWatch {
    pub(super) fn capture(ctx: &Ctx<'_>) -> Self {
        Self {
            aspect: ctx.state.settings.aspect,
            raw: ctx.state.settings.raw,
            exposure_ev: ctx.state.exposure.bias(&ctx.state.exposure_config()).ev(),
            preserve: ctx
                .state
                .settings_view
                .snapshot()
                .map(|snapshot| snapshot.settings.preserve),
        }
    }

    /// Выдаёт `RememberShooting`, если aspect, RAW или EV изменились (по любой причине, кроме восстановления:
    /// и выбор пользователя, и пересчёт EV при смене шага, и сдвиг диапазоном камеры меняют то, что надо помнить)
    /// либо если снимок включил тумблер «Сохранять …».
    ///
    /// Последнее нужно потому, что хранилище кладёт в файл только поля с включённым тумблером НА МОМЕНТ записи:
    /// RAW, выбранный до включения «Сохранять RAW», иначе нигде бы не лежал и после перезапуска потерялся.
    pub(super) fn emit_if_changed(self, ctx: &mut Ctx<'_>) {
        let now = Self::capture(ctx);
        let values_changed = (now.aspect, now.raw, now.exposure_ev) != (self.aspect, self.raw, self.exposure_ev);
        if !values_changed && !preserve_was_newly_enabled(self.preserve, now.preserve) {
            return;
        }
        // EV вне допустимого словарём диапазона не запоминается (случай недостижим при штатных пределах ±3).
        let Some(exposure_bias) = remembered_bias(now.exposure_ev) else {
            return;
        };
        ctx.emit(Effect::RememberShooting(ShootingMemory {
            aspect: remembered_aspect(now.aspect),
            raw: remembered_raw(now.raw),
            exposure_bias,
        }));
    }
}

/// Какой-либо тумблер «Сохранять …» перешёл из `Reset` в `Keep`. Первый снимок (`before == None`) переходом не
/// считается: на старте живое состояние ещё умолчательное, и запись его поверх сохранённой памяти стёрла бы её
/// до восстановления.
fn preserve_was_newly_enabled(before: Option<PreserveSettings>, after: Option<PreserveSettings>) -> bool {
    let (Some(before), Some(after)) = (before, after) else {
        return false;
    };
    [
        (before.aspect, after.aspect),
        (before.raw, after.raw),
        (before.exposure, after.exposure),
    ]
    .into_iter()
    .any(|(was, is)| was == Preserve::Reset && is == Preserve::Keep)
}

/// Камера готова принять команду EV прямо сейчас.
pub(super) fn camera_is_live(ctx: &Ctx<'_>) -> bool {
    ctx.state.facts.presence == CameraPresence::Live
}
