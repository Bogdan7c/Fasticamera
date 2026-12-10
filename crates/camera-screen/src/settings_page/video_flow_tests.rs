//! Потоки страницы `Settings → Video ›` на живом редьюсере: ввод чисел с клавиатуры (зажим, отмена, не число),
//! двойной тап пикера папки, жизнь уведомлений, быстрый выбор стабилизации из меню.

use settings_contract::{SettingChange, VideoQuickChoice};
use shell_contract::haptics::HapticPattern;
use shell_contract::saf_storage::{SafPickOutcome, SafPickRequestId, SafPickResult, SafRejectionCause};
use shell_contract::text_input::{TextInputOutcome, TextInputResult, TextRequestId};
use video_contract::{BitratePreset, ManualBitrateMbps, StabilizationMode, StorageDestination};

use super::{
    ClampEdge, NumericNotice, NumericNoticeKind, SafNotice, SafPickerTarget, SettingsPageConfig, SliderTarget,
    SliderValue, current_page,
};
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason};
use crate::settings_view::SettingsPage;
use crate::test_support::Screen;

/// Экран с открытой страницей `Settings → Video ›`.
fn screen_on_video_page() -> Screen {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(crate::tools::ToolId::Settings));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Video));
    screen
}

/// Открывает клавиатуру для `target`, выдаёт номер и возвращает эффекты ответа `entered`.
fn type_number(screen: &mut Screen, target: SliderTarget, id: u64, entered: TextInputOutcome) -> Vec<Effect> {
    screen.step(ScreenAction::SettingsSliderKeyboardRequested(target));
    screen.step(ScreenAction::TextRequestIssued { id: TextRequestId(id) });
    screen
        .step(ScreenAction::TextInputFinished(TextInputResult {
            id: TextRequestId(id),
            outcome: entered,
        }))
        .effects
}

fn settings_changes(effects: &[Effect]) -> Vec<&SettingChange> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Settings(change) => Some(change),
            _ => None,
        })
        .collect()
}

fn format_footnote(screen: &Screen) -> String {
    let page = current_page(&screen.state, &SettingsPageConfig::default()).expect("страница открыта");
    page.groups[0].footnote.clone().unwrap_or_default()
}

#[test]
fn a_bitrate_above_the_range_is_applied_at_the_maximum_with_a_notice_under_the_row() {
    let mut screen = screen_on_video_page();
    let effects = type_number(
        &mut screen,
        SliderTarget::VideoManualBitrateMbps,
        1,
        TextInputOutcome::Entered("999".into()),
    );
    assert_eq!(
        settings_changes(&effects),
        [&SettingChange::VideoBitratePreset(BitratePreset::ManualMbps(
            ManualBitrateMbps::MAX
        ))]
    );
    assert_eq!(
        screen.state.settings_view().numeric_notice(),
        Some(NumericNotice {
            target: SliderTarget::VideoManualBitrateMbps,
            kind: NumericNoticeKind::Clamped {
                edge: ClampEdge::Maximum,
                applied: SliderValue::ManualBitrate(ManualBitrateMbps::MAX),
            },
        })
    );
    assert!(format_footnote(&screen).starts_with("Maximum 220 Mbps."));

    // Следующий ввод в диапазоне — уведомление уходит.
    let within = type_number(
        &mut screen,
        SliderTarget::VideoManualBitrateMbps,
        2,
        TextInputOutcome::Entered("80".into()),
    );
    assert_eq!(settings_changes(&within).len(), 1);
    assert_eq!(screen.state.settings_view().numeric_notice(), None);
}

#[test]
fn an_empty_entry_cancels_without_any_change_or_notice() {
    let mut screen = screen_on_video_page();
    let effects = type_number(
        &mut screen,
        SliderTarget::VideoAudioGainDb,
        3,
        TextInputOutcome::Entered("  ".into()),
    );
    assert!(settings_changes(&effects).is_empty());
    assert!(!effects.contains(&Effect::Haptic(HapticPattern::Error)));
    assert_eq!(screen.state.settings_view().numeric_notice(), None);
}

#[test]
fn a_non_number_changes_nothing_and_says_so() {
    let mut screen = screen_on_video_page();
    let effects = type_number(
        &mut screen,
        SliderTarget::VideoStabilizationSensitivity,
        4,
        TextInputOutcome::Entered("5.5".into()),
    );
    assert!(settings_changes(&effects).is_empty());
    assert!(effects.contains(&Effect::Haptic(HapticPattern::Error)));
    assert_eq!(
        screen.state.settings_view().numeric_notice(),
        Some(NumericNotice {
            target: SliderTarget::VideoStabilizationSensitivity,
            kind: NumericNoticeKind::NotANumber,
        })
    );
}

#[test]
fn a_second_keyboard_tap_while_the_dialog_is_on_its_way_opens_nothing() {
    let mut screen = screen_on_video_page();
    let first = screen.step(ScreenAction::SettingsSliderKeyboardRequested(
        SliderTarget::VideoAudioGainDb,
    ));
    assert!(first.effects.iter().any(|e| matches!(e, Effect::RequestText { .. })));
    let second = screen.step(ScreenAction::SettingsSliderKeyboardRequested(
        SliderTarget::VideoAudioGainDb,
    ));
    assert_eq!(
        second.outcome,
        ActionOutcome::NoChange(NoChangeReason::RequestAlreadyInFlight)
    );
    assert!(second.effects.is_empty());
}

#[test]
fn a_double_tap_on_choose_usb_opens_one_picker_and_a_repeated_id_is_a_no_op() {
    let mut screen = screen_on_video_page();
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::VideoStorageDestination));
    let first = screen.step(ScreenAction::SafPickerRequested(SafPickerTarget::UsbOtg));
    assert!(
        first
            .effects
            .iter()
            .any(|e| matches!(e, Effect::RequestSafDirectory { .. }))
    );
    let second = screen.step(ScreenAction::SafPickerRequested(SafPickerTarget::UsbOtg));
    assert_eq!(
        second.outcome,
        ActionOutcome::NoChange(NoChangeReason::RequestAlreadyInFlight)
    );
    assert!(second.effects.is_empty(), "второй пикер не просим");

    let id = SafPickRequestId(9);
    let issued = ScreenAction::SafDirectoryRequestIssued {
        id,
        target: SafPickerTarget::UsbOtg,
    };
    assert_eq!(screen.step(issued.clone()).outcome, ActionOutcome::Applied);
    assert_eq!(
        screen.step(issued).outcome,
        ActionOutcome::NoChange(NoChangeReason::StaleTextResult)
    );
    // Пока ждём выбора, повторный тап тоже ничего не открывает.
    let while_pending = screen.step(ScreenAction::SafPickerRequested(SafPickerTarget::CustomFolder));
    assert!(while_pending.effects.is_empty());
}

/// Доводит выбор для `target` до ответа `outcome`.
fn pick(screen: &mut Screen, target: SafPickerTarget, id: u64, outcome: SafPickOutcome) -> Vec<Effect> {
    screen.step(ScreenAction::SafPickerRequested(target));
    screen.step(ScreenAction::SafDirectoryRequestIssued {
        id: SafPickRequestId(id),
        target,
    });
    screen
        .step(ScreenAction::SafDirectoryPicked(SafPickResult {
            id: SafPickRequestId(id),
            outcome,
        }))
        .effects
}

#[test]
fn each_typed_platform_refusal_becomes_its_own_footnote() {
    let mut screen = screen_on_video_page();
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::VideoStorageDestination));
    let cases = [
        (
            SafPickerTarget::UsbOtg,
            SafPickOutcome::Rejected {
                cause: SafRejectionCause::NotRemovableUsb,
            },
            SafNotice::UsbDriveNotRemovable,
            "This folder isn't on a removable USB OTG drive.",
        ),
        (
            SafPickerTarget::UsbOtg,
            SafPickOutcome::Rejected {
                cause: SafRejectionCause::VolumeNotMounted,
            },
            SafNotice::VolumeNotMounted,
            "The drive with this folder isn't connected.",
        ),
        (
            SafPickerTarget::CustomFolder,
            SafPickOutcome::Rejected {
                cause: SafRejectionCause::NotWritable,
            },
            SafNotice::FolderNotWritable,
            "New files can't be created in this folder.",
        ),
        (
            SafPickerTarget::CustomFolder,
            SafPickOutcome::Rejected {
                cause: SafRejectionCause::ProbeFailed,
            },
            SafNotice::FolderUnavailable,
            "This folder can't be used for recording.",
        ),
        (
            SafPickerTarget::UsbOtg,
            SafPickOutcome::Unavailable,
            SafNotice::FolderUnavailable,
            "This folder can't be used for recording.",
        ),
    ];
    for (index, (target, outcome, notice, footnote_start)) in cases.into_iter().enumerate() {
        let effects = pick(&mut screen, target, 11 + index as u64, outcome);
        assert!(
            settings_changes(&effects).is_empty(),
            "{notice:?}: место записи не меняется"
        );
        assert!(effects.contains(&Effect::Haptic(HapticPattern::Error)), "{notice:?}");
        assert_eq!(screen.state.settings_view().saf_notice(), Some(notice));
        let page = current_page(&screen.state, &SettingsPageConfig::default()).expect("подстраница открыта");
        let footnote = page.groups[0].footnote.clone().unwrap_or_default();
        assert!(footnote.starts_with(footnote_start), "{notice:?}: {footnote}");
    }
}

#[test]
fn the_storage_notice_goes_away_on_back_and_when_dcim_is_chosen() {
    let mut screen = screen_on_video_page();
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::VideoStorageDestination));
    let refusal = SafPickOutcome::Unavailable;
    pick(&mut screen, SafPickerTarget::UsbOtg, 21, refusal.clone());
    assert!(screen.state.settings_view().saf_notice().is_some());

    screen.step(ScreenAction::SettingChangeRequested(
        SettingChange::VideoStorageDestination(StorageDestination::DefaultMediaStore),
    ));
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        None,
        "выбор DCIM гасит уведомление"
    );

    pick(&mut screen, SafPickerTarget::UsbOtg, 22, refusal);
    assert!(screen.state.settings_view().saf_notice().is_some());
    screen.step(ScreenAction::SettingsBackRequested);
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        None,
        "«назад» гасит уведомление"
    );
}

#[test]
fn leaving_the_page_forgets_the_numeric_notice() {
    let mut screen = screen_on_video_page();
    type_number(
        &mut screen,
        SliderTarget::VideoAudioGainDb,
        31,
        TextInputOutcome::Entered("x".into()),
    );
    assert!(screen.state.settings_view().numeric_notice().is_some());
    screen.step(ScreenAction::SettingsBackRequested);
    assert_eq!(screen.state.settings_view().numeric_notice(), None);
}

#[test]
fn the_video_menu_changes_the_live_stabilization_not_the_settings_default() {
    use crate::tools::{ToolId, ToolOption};

    let mut screen = Screen::ready();
    screen.step(ScreenAction::ModeSelected(crate::modes::CaptureMode::Video));
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Stabilization));
    let effects = screen
        .step(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(
            StabilizationMode::Action,
        )))
        .effects;
    assert!(
        effects.contains(&Effect::Settings(SettingChange::VideoQuick(
            VideoQuickChoice::Stabilization(StabilizationMode::Action)
        ))),
        "{effects:?}"
    );
}

/// Намерение отмеченной строки текущей страницы выбора (то, что уходит редьюсеру при тапе по ней).
fn intent_of_checked_row(screen: &Screen) -> SettingChange {
    use super::RowIntent;
    use ui_kit::list::{CheckState, RowAccessory};

    let page = current_page(&screen.state, &SettingsPageConfig::default()).expect("страница открыта");
    page.groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .find_map(|row| match (&row.accessory, &row.intent) {
            (RowAccessory::Check(CheckState::Checked), RowIntent::Choose(change)) => Some(change.clone()),
            _ => None,
        })
        .expect("на странице есть отмеченная строка выбора")
}

#[test]
fn tapping_the_checked_default_keeps_the_live_value_and_sends_nothing() {
    use video_contract::VideoResolution;

    let mut screen = screen_on_video_page();
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
        settings_contract::SettingItem::VideoResolution,
    )));
    // Умолчание — 1080p, а на экране съёмки сейчас выбрано 4K.
    screen.step(crate::test_support::settings_facts(|settings| {
        settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
        settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::Uhd4K));
    }));
    let checked = intent_of_checked_row(&screen);
    assert_eq!(
        checked,
        SettingChange::VideoDefault(VideoQuickChoice::Resolution(VideoResolution::P1080))
    );

    let step = screen.step(ScreenAction::SettingChangeRequested(checked));

    assert_eq!(step.outcome, ActionOutcome::NoChange(NoChangeReason::ValueUnchanged));
    assert!(settings_changes(&step.effects).is_empty(), "{:?}", step.effects);

    // Другое умолчание — по-прежнему обычное изменение, уходит владельцу.
    let other = screen.step(ScreenAction::SettingChangeRequested(SettingChange::VideoDefault(
        VideoQuickChoice::Resolution(VideoResolution::P720),
    )));
    assert_eq!(other.outcome, ActionOutcome::Applied);
    assert_eq!(settings_changes(&other.effects).len(), 1);
}

/// Снимок с ручным битрейтом `mbps` (остальное по умолчанию).
fn snapshot_with_manual_bitrate(mbps: u16) -> ScreenAction {
    crate::test_support::settings_facts(|settings| {
        settings.video.bitrate_preset =
            BitratePreset::ManualMbps(ManualBitrateMbps::try_from(mbps).expect("допустимый битрейт"));
    })
}

#[test]
fn the_numeric_notice_goes_away_when_the_value_moves_from_another_source_but_not_for_its_own_snapshot() {
    let mut screen = screen_on_video_page();
    screen.step(snapshot_with_manual_bitrate(80));
    type_number(
        &mut screen,
        SliderTarget::VideoManualBitrateMbps,
        41,
        TextInputOutcome::Entered("1000".into()),
    );
    assert!(format_footnote(&screen).starts_with("Maximum 220 Mbps."));

    // Ответ владельца на сам ввод (прижатое 220) уведомление не гасит.
    screen.step(snapshot_with_manual_bitrate(220));
    assert!(screen.state.settings_view().numeric_notice().is_some());
    // Чужая настройка при том же значении ползунка — тоже.
    screen.step(crate::test_support::settings_facts(|settings| {
        settings.video.bitrate_preset = BitratePreset::ManualMbps(ManualBitrateMbps::MAX);
        settings.video.low_space_warning = video_contract::LowSpaceWarningThreshold::Gb10;
    }));
    assert!(screen.state.settings_view().numeric_notice().is_some());

    // Значение ушло в другое место (ползунок, другой источник): «Maximum 220» уже неправда.
    screen.step(snapshot_with_manual_bitrate(50));
    assert_eq!(screen.state.settings_view().numeric_notice(), None);
    assert!(!format_footnote(&screen).starts_with("Maximum"));
}

#[test]
fn a_not_a_number_notice_goes_away_when_the_value_changes_elsewhere() {
    let mut screen = screen_on_video_page();
    type_number(
        &mut screen,
        SliderTarget::VideoAudioGainDb,
        42,
        TextInputOutcome::Entered("abc".into()),
    );
    assert!(screen.state.settings_view().numeric_notice().is_some());
    // Снимок без сдвига значения — уведомление на месте.
    screen.step(snapshot_with_manual_bitrate(80));
    assert!(screen.state.settings_view().numeric_notice().is_some());
    // Усиление сдвинулось (его меняют не через уведомление) — уведомление гаснет.
    screen.step(crate::test_support::settings_facts(|settings| {
        settings.video.audio.dsp.gain_db = video_contract::AudioGainDb::clamped_from(6).value;
    }));
    assert_eq!(screen.state.settings_view().numeric_notice(), None);
}
