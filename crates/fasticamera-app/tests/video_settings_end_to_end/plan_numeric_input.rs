//! Ввод числа с системной клавиатуры в ползунки `Settings → Video ›`: число вне диапазона доходит до экрана целиком,
//! а не обрезается диалогом до другого допустимого числа.

use camera_screen::settings_page::{ClampEdge, NumericNotice, NumericNoticeKind, SliderTarget, SliderValue};
use camera_screen::{ScreenAction, SettingsPage};
use settings_contract::{SettingChange, SettingItem};
use shell_contract::text_input::{TextInputOutcome, TextInputResult};
use video_contract::{BitratePreset, ManualBitrateMbps};

use super::stand::Stand;

const BITRATE_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoBitratePreset);

fn choose_manual_bitrate(stand: &mut Stand) {
    stand.open_subpage(SettingsPage::Video, BITRATE_PAGE);
    stand.choose(
        BITRATE_PAGE,
        SettingChange::VideoBitratePreset(BitratePreset::ManualMbps(ManualBitrateMbps::default())),
    );
    stand.back();
}

fn bitrate_preset(stand: &Stand) -> BitratePreset {
    stand.store.snapshot().settings.video.bitrate_preset
}

/// Четыре цифры в поле диапазона до `220`: до Rust доходит «1000» (а не обрезанное до допустимого «100»), значение
/// зажимается у максимума и под строкой появляется уведомление «Maximum».
#[test]
fn four_digits_typed_into_the_bitrate_slider_are_clamped_to_the_maximum_with_a_notice() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    choose_manual_bitrate(&mut stand);

    stand.enter_number(SliderTarget::VideoManualBitrateMbps, "1000");

    assert_eq!(
        bitrate_preset(&stand),
        BitratePreset::ManualMbps(ManualBitrateMbps::MAX)
    );
    assert_eq!(
        stand.screen_state().settings_view().numeric_notice(),
        Some(NumericNotice {
            target: SliderTarget::VideoManualBitrateMbps,
            kind: NumericNoticeKind::Clamped {
                edge: ClampEdge::Maximum,
                applied: SliderValue::ManualBitrate(ManualBitrateMbps::MAX),
            },
        })
    );
}

/// Ответ клавиатуры, пришедший ПРЯМО ВНУТРИ вызова диалога, не обгоняет номер запроса: экран узнаёт номер раньше,
/// чем читает ответ, и применяет введённое число.
#[test]
fn a_keyboard_answer_given_inside_the_dialog_call_is_applied_after_the_request_number() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    choose_manual_bitrate(&mut stand);
    let injector = stand.input_injector();
    stand.text_shell.reply_inside_request(move |request| {
        injector.inject(ScreenAction::TextInputFinished(TextInputResult {
            id: request.id,
            outcome: TextInputOutcome::Entered("150".to_owned()),
        }));
    });

    stand.send(ScreenAction::SettingsSliderKeyboardRequested(
        SliderTarget::VideoManualBitrateMbps,
    ));
    stand.ui_frames(2);

    assert_eq!(
        bitrate_preset(&stand),
        BitratePreset::ManualMbps(ManualBitrateMbps::try_from(150).expect("в диапазоне"))
    );
}
