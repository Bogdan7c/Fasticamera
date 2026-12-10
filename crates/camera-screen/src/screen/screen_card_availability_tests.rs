//! Карточка STAB через настоящие касания: `Horizon` в `4K` на `50/60 к/с` неактивен, подписан причиной и не ловит
//! касания; в допустимом формате работает как все (решение владельца 10.12.2026).

use settings_contract::{SettingChange, VideoQuickChoice};
use ui_core::geometry::Point;
use ui_kit::tokens::TextRoleKind;
use video_contract::{StabilizationMode, VideoFps, VideoResolution};

use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::modes::CaptureMode;
use crate::outcome::Rejection;
use crate::screen::test_rig::*;
use crate::test_support::settings_facts;
use crate::tools::ToolId;

/// Подпись причины под рядом вариантов (одна на карточку и страницу настроек).
const CAPTION: &str = "Available up to 30 fps or in 1080p";

/// Порядок ряда STAB: `Off, Std, Action, Horizon` — `Horizon` последний, четвёртый слот из четырёх.
const HORIZON_SLOT: usize = 3;
const ACTION_SLOT: usize = 2;
const SLOT_COUNT: usize = 4;

fn snapshot(fps: VideoFps, mode: StabilizationMode) -> ScreenAction {
    settings_facts(move |settings| {
        settings.video.resolution = VideoResolution::Uhd4K;
        settings.video.fps = fps;
        settings.video.stabilization.mode = mode;
    })
}

/// Экран VIDEO с настоящей открытой карточкой STAB и снимком настроек `4K` на `fps`.
fn rig_with_stab_card(fps: VideoFps) -> Rig {
    let mut rig = Rig::new();
    rig.screen.handle_action(snapshot(fps, StabilizationMode::Standard));
    rig.screen.handle_action(ScreenAction::ModeSelected(CaptureMode::Video));
    rig.screen.handle_action(ScreenAction::ControlsMenuOpenRequested);
    rig.screen
        .handle_action(ScreenAction::ControlsItemSelected(ToolId::Stabilization));
    rig.run(700);
    rig.effects();
    rig
}

fn slot_center(rig: &Rig, slot: usize) -> Point {
    rig.center_with(|geometry| geometry.card_option_slot(slot, SLOT_COUNT))
}

fn settings_changes(effects: &[Effect]) -> Vec<SettingChange> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Settings(change) => Some(change.clone()),
            _ => None,
        })
        .collect()
}

fn caption_count(rig: &Rig) -> usize {
    text_count_of(&rig.last, CAPTION, TextRoleKind::Caption)
}

fn horizon_rejections(rig: &Rig) -> u32 {
    rig.screen
        .state()
        .rejections()
        .get(Rejection::StabilizationUnavailableForFormat)
}

#[test]
fn horizon_in_4k60_is_captioned_dimmed_and_ignores_touches_while_the_other_modes_work() {
    let mut rig = rig_with_stab_card(VideoFps::Fps60);
    assert_eq!(caption_count(&rig), 1, "причина написана под рядом");

    // Тап по Horizon: до редьюсера он не доходит (касания слота сняты), владельцу ничего не уходит.
    let horizon = slot_center(&rig, HORIZON_SLOT);
    rig.tap(horizon);
    rig.run(100);
    assert!(settings_changes(&rig.effects()).is_empty(), "Horizon не выбирается");
    assert_eq!(
        horizon_rejections(&rig),
        0,
        "касание глушится слотом, а не отказом редьюсера"
    );

    // Соседний вариант работает как раньше.
    let action = slot_center(&rig, ACTION_SLOT);
    rig.tap(action);
    assert_eq!(
        settings_changes(&rig.effects()),
        vec![SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Action
        ))]
    );
}

#[test]
fn the_inactive_option_is_drawn_dimmer_than_its_neighbours() {
    let rig = rig_with_stab_card(VideoFps::Fps60);
    let horizon = texts_of(&rig.last, "Horizon", TextRoleKind::CardOption);
    let action = texts_of(&rig.last, "Action", TextRoleKind::CardOption);
    assert_eq!(horizon.len(), 1);
    assert_eq!(action.len(), 1);
    assert!(
        horizon[0].opacity.get() < action[0].opacity.get() * 0.6,
        "неактивный вариант приглушён: {} против {}",
        horizon[0].opacity.get(),
        action[0].opacity.get()
    );
}

#[test]
fn horizon_in_4k30_has_no_caption_and_is_selectable() {
    let mut rig = rig_with_stab_card(VideoFps::Fps30);
    assert_eq!(caption_count(&rig), 0, "формат допускает Horizon: подписи нет");

    let horizon = slot_center(&rig, HORIZON_SLOT);
    rig.tap(horizon);
    assert_eq!(
        settings_changes(&rig.effects()),
        vec![SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Horizon
        ))]
    );
}

#[test]
fn a_format_change_under_the_open_card_updates_the_option_without_reopening() {
    let mut rig = rig_with_stab_card(VideoFps::Fps30);
    assert_eq!(caption_count(&rig), 0);

    // Под открытой карточкой пришёл снимок: формат стал 4K60.
    rig.screen
        .handle_action(snapshot(VideoFps::Fps60, StabilizationMode::Standard));
    rig.run(100);
    assert_eq!(caption_count(&rig), 1, "карточка узнала про новый формат на лету");
    let horizon = slot_center(&rig, HORIZON_SLOT);
    rig.tap(horizon);
    assert!(
        settings_changes(&rig.effects()).is_empty(),
        "теперь Horizon не ловит касаний"
    );

    // И обратно: формат вернулся на 4K30, вариант снова живой.
    rig.screen
        .handle_action(snapshot(VideoFps::Fps30, StabilizationMode::Standard));
    rig.run(100);
    assert_eq!(caption_count(&rig), 0);
    rig.tap(horizon);
    assert_eq!(
        settings_changes(&rig.effects()),
        vec![SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Horizon
        ))]
    );
}
