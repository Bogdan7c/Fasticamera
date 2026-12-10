//! Содержимое нижней карточки по инструменту: заголовок, крупное значение, ряд вариантов, выбранный вариант.
//!
//! Чистые функции от `(состояние, конфиг)` без сцены и рисования: что написано в карточке — решает этот
//! модуль, где и как это нарисовано — `tool_card.rs` и `tool_card_options.rs`. Тексты на английском (UI).
//! Содержимое Timer/Flash/RAW/Grid/Level — `[estimate]` по аналогии с Aspect (видео D бета-27 показывает тот
//! же шаблон «заголовок — значение — ряд»); Aspect и Exposure измерены (`[measured: C t=40.0, t=54.0]`).

use ui_draw::icons::IconId;

use super::exposure_link::format_ev;
use super::tool_card_availability::OptionAvailability;
use crate::config::ScreenConfig;
use settings_contract::Aid;
use video_contract::{DualCamToggle, StabilizationMode, TorchVideoMode, ViewAssistMode};

use crate::settings::{AspectRatio, FlashMode, RawCapture, TimerSetting};
use crate::state::{PanelState, ScreenState};
use crate::tools::{ToolId, ToolOption};

/// Как нарисован вариант в ряду: значок или короткий текст.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OptionFace {
    Icon(IconId),
    Label(String),
}

/// Вариант ряда: что выбирается и как выглядит.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OptionEntry {
    pub option: ToolOption,
    pub face: OptionFace,
    /// Можно ли выбрать вариант сейчас; ряд строится как доступный, недоступность проставляет
    /// [`super::tool_card_availability::with_availability`] по состоянию экрана.
    pub availability: OptionAvailability,
}

/// Инструмент открытой карточки: подменю `tool` или панель Exposure. `None` — карточки нет.
pub(crate) fn open_card_tool(state: &ScreenState) -> Option<ToolId> {
    match state.panel() {
        PanelState::Submenu(tool) => Some(tool),
        PanelState::ExposurePanel => Some(ToolId::Exposure),
        PanelState::Closed | PanelState::ControlsMenu | PanelState::VideoFormatPopover => None,
    }
}

/// Имя инструмента ЗАГЛАВНЫМИ: заголовок карточки и подпись пункта шторки Controls (одна функция на оба места,
/// чтобы подписи не разошлись).
pub(crate) fn tool_title(tool: ToolId) -> &'static str {
    match tool {
        ToolId::White => "WHITE",
        ToolId::ManualExposure => "SHUTTER",
        ToolId::Timer => "TIMER",
        ToolId::Flash => "FLASH",
        ToolId::Aspect => "ASPECT",
        ToolId::Raw => "RAW",
        ToolId::Exposure => "EXPOSURE",
        ToolId::Grid => "GRID",
        ToolId::Level => "LEVEL",
        ToolId::Live => "LIVE",
        ToolId::Styles => "STYLES",
        ToolId::Night => "NIGHT",
        ToolId::Torch => "TORCH",
        ToolId::DualCam => "DUAL",
        ToolId::Stabilization => "STAB",
        ToolId::ViewAssist => "ASSIST",
        ToolId::Settings => "SETTINGS",
    }
}

fn on_off(is_on: bool) -> &'static str {
    if is_on { "On" } else { "Off" }
}

/// Подпись таймера: `Off` или `3s`.
fn timer_value(timer: &crate::shutter::TimerConfig, setting: TimerSetting) -> String {
    timer
        .seconds_for(setting)
        .map_or_else(|| "Off".to_owned(), |seconds| format!("{seconds}s"))
}

fn aspect_label(aspect: AspectRatio) -> &'static str {
    match aspect {
        AspectRatio::FourByThree => "4:3",
        AspectRatio::SixteenByNine => "16:9",
        AspectRatio::Square => "1:1",
    }
}

/// Значок режима вспышки: молния / молния с «A» / перечёркнутая молния. Один источник для значка над
/// кадром, пункта шторки и карточки.
pub(crate) const fn flash_icon(mode: FlashMode) -> IconId {
    match mode {
        FlashMode::Off => IconId::FlashOff,
        FlashMode::On => IconId::FlashOn,
        FlashMode::Auto => IconId::FlashAuto,
    }
}

/// Значок режима фонарика видео (по той же визуальной схеме, что и вспышка).
pub(crate) const fn torch_icon(mode: TorchVideoMode) -> IconId {
    match mode {
        TorchVideoMode::Off => IconId::FlashOff,
        TorchVideoMode::On => IconId::FlashOn,
        TorchVideoMode::Auto => IconId::FlashAuto,
    }
}

fn torch_label(mode: TorchVideoMode) -> &'static str {
    match mode {
        TorchVideoMode::Auto => "Auto",
        TorchVideoMode::On => "On",
        TorchVideoMode::Off => "Off",
    }
}

fn stabilization_label(mode: StabilizationMode) -> &'static str {
    match mode {
        StabilizationMode::Off => "Off",
        StabilizationMode::Standard => "Std",
        StabilizationMode::Action => "Action",
        StabilizationMode::Horizon => "Horizon",
    }
}

fn view_assist_label(mode: ViewAssistMode) -> &'static str {
    match mode {
        ViewAssistMode::FlatLog => "Flat",
        ViewAssistMode::Rec709Preview => "709",
    }
}

/// Подпись режима вспышки для крупного значения карточки.
fn flash_label(mode: FlashMode) -> &'static str {
    match mode {
        FlashMode::Auto => "Auto",
        FlashMode::On => "On",
        FlashMode::Off => "Off",
    }
}

/// Крупное значение карточки по текущему состоянию («Off», «3s», «4:3», «−2.0»).
pub(crate) fn card_value(state: &ScreenState, config: &ScreenConfig, tool: ToolId) -> String {
    let settings = state.settings();
    match tool {
        ToolId::Timer => timer_value(&state.settings_view().timer_config(), settings.timer),
        ToolId::Flash => flash_label(settings.flash).to_owned(),
        ToolId::Raw => on_off(settings.raw == RawCapture::On).to_owned(),
        ToolId::Aspect => aspect_label(settings.aspect).to_owned(),
        ToolId::Grid => on_off(state.settings_view().grid_is_on()).to_owned(),
        ToolId::Level => on_off(state.settings_view().level_is_on()).to_owned(),
        ToolId::Exposure => format_ev(state.exposure().bias(&state.exposure_config()).ev()),
        // Крупного значения у белой карточки нет: её содержимое рисует `white_card.rs` (оба числа осей в верхней
        // строке). Ветка нужна полноте `match`; число — из модели показа.
        ToolId::White => {
            crate::white_display::kelvin_text(state.camera_facts().white.held.setting.temperature, &config.white)
        }
        ToolId::ManualExposure => crate::manual_exposure_display::format_shutter_or_missing(
            state.camera_facts().manual_exposure.displayed_shutter(),
        ),
        ToolId::Torch => torch_label(state.settings_view().video().torch).to_owned(),
        ToolId::DualCam => on_off(state.settings_view().video().dual_cam.enabled.is_enabled()).to_owned(),
        ToolId::Stabilization => stabilization_label(state.settings_view().video().stabilization.mode).to_owned(),
        ToolId::ViewAssist => view_assist_label(state.settings_view().video().view_assist).to_owned(),
        ToolId::Live | ToolId::Styles | ToolId::Night | ToolId::Settings => String::new(),
    }
}

fn label(option: ToolOption, text: &str) -> OptionEntry {
    OptionEntry {
        option,
        face: OptionFace::Label(text.to_owned()),
        availability: OptionAvailability::Selectable,
    }
}

fn icon(option: ToolOption, icon: IconId) -> OptionEntry {
    OptionEntry {
        option,
        face: OptionFace::Icon(icon),
        availability: OptionAvailability::Selectable,
    }
}

/// Есть ли у инструмента ряд вариантов. Дёшево (без выделений памяти): виджет спрашивает это на каждом кадре,
/// а сам ряд строит [`option_entries`] только при смене инструмента.
pub(crate) fn has_option_row(tool: ToolId) -> bool {
    match tool {
        ToolId::Timer
        | ToolId::Flash
        | ToolId::Aspect
        | ToolId::Raw
        | ToolId::Grid
        | ToolId::Level
        | ToolId::Torch
        | ToolId::DualCam
        | ToolId::Stabilization
        | ToolId::ViewAssist => true,
        ToolId::White
        | ToolId::ManualExposure
        | ToolId::Exposure
        | ToolId::Live
        | ToolId::Styles
        | ToolId::Night
        | ToolId::Settings => false,
    }
}

/// Ряд вариантов инструмента слева направо. Выбор «Auto» вспышки не предлагается (инвариант 6); у вспышки
/// порядок iOS без Auto: «On, Off». У Exposure ряда нет (там линейка).
pub(crate) fn option_entries(timer: &crate::shutter::TimerConfig, tool: ToolId) -> Vec<OptionEntry> {
    let off_on = |off: ToolOption, on: ToolOption| vec![label(off, "Off"), label(on, "On")];
    match tool {
        ToolId::Timer => {
            // Первым стоит значок «таймер выключен», дальше — секунды из конфига.
            let mut row = vec![icon(ToolOption::Timer(TimerSetting::Off), IconId::Timer)];
            for setting in [TimerSetting::Seconds3, TimerSetting::Seconds5, TimerSetting::Seconds10] {
                let seconds = timer.seconds_for(setting).map_or_else(String::new, |n| n.to_string());
                row.push(label(ToolOption::Timer(setting), &seconds));
            }
            row
        }
        ToolId::Flash => vec![
            // Порядок карточки iOS 27: Auto, On, Off.
            icon(ToolOption::Flash(FlashMode::Auto), flash_icon(FlashMode::Auto)),
            icon(ToolOption::Flash(FlashMode::On), flash_icon(FlashMode::On)),
            icon(ToolOption::Flash(FlashMode::Off), flash_icon(FlashMode::Off)),
        ],
        ToolId::Aspect => [
            AspectRatio::FourByThree,
            AspectRatio::SixteenByNine,
            AspectRatio::Square,
        ]
        .into_iter()
        .map(|aspect| label(ToolOption::Aspect(aspect), aspect_label(aspect)))
        .collect(),
        ToolId::Raw => off_on(ToolOption::Raw(RawCapture::Off), ToolOption::Raw(RawCapture::On)),
        ToolId::Grid => off_on(ToolOption::Grid(Aid::Off), ToolOption::Grid(Aid::On)),
        ToolId::Level => off_on(ToolOption::Level(Aid::Off), ToolOption::Level(Aid::On)),
        ToolId::Torch => vec![
            icon(
                ToolOption::Torch(TorchVideoMode::Auto),
                torch_icon(TorchVideoMode::Auto),
            ),
            icon(ToolOption::Torch(TorchVideoMode::On), torch_icon(TorchVideoMode::On)),
            icon(ToolOption::Torch(TorchVideoMode::Off), torch_icon(TorchVideoMode::Off)),
        ],
        ToolId::DualCam => off_on(
            ToolOption::DualCam(DualCamToggle::Off),
            ToolOption::DualCam(DualCamToggle::On),
        ),
        ToolId::Stabilization => [
            StabilizationMode::Off,
            StabilizationMode::Standard,
            StabilizationMode::Action,
            StabilizationMode::Horizon,
        ]
        .into_iter()
        .map(|mode| label(ToolOption::Stabilization(mode), stabilization_label(mode)))
        .collect(),
        ToolId::ViewAssist => vec![
            label(ToolOption::ViewAssist(ViewAssistMode::FlatLog), "Flat"),
            label(ToolOption::ViewAssist(ViewAssistMode::Rec709Preview), "Rec709"),
        ],
        ToolId::White
        | ToolId::ManualExposure
        | ToolId::Exposure
        | ToolId::Live
        | ToolId::Styles
        | ToolId::Night
        | ToolId::Settings => Vec::new(),
    }
}

/// Выбранный сейчас вариант инструмента (владелец выбора — состояние экрана).
pub(crate) fn current_option(state: &ScreenState, tool: ToolId) -> Option<ToolOption> {
    let settings = state.settings();
    let video = state.settings_view().video();
    match tool {
        ToolId::Flash => Some(ToolOption::Flash(settings.flash)),
        ToolId::Raw => Some(ToolOption::Raw(settings.raw)),
        ToolId::Timer => Some(ToolOption::Timer(settings.timer)),
        ToolId::Aspect => Some(ToolOption::Aspect(settings.aspect)),
        ToolId::Grid => Some(ToolOption::Grid(state.settings_view().framing_aids().grid)),
        ToolId::Level => Some(ToolOption::Level(state.settings_view().framing_aids().level)),
        ToolId::Torch => Some(ToolOption::Torch(video.torch)),
        ToolId::DualCam => Some(ToolOption::DualCam(video.dual_cam.enabled)),
        ToolId::Stabilization => Some(ToolOption::Stabilization(video.stabilization.mode)),
        ToolId::ViewAssist => Some(ToolOption::ViewAssist(video.view_assist)),
        ToolId::White
        | ToolId::ManualExposure
        | ToolId::Exposure
        | ToolId::Live
        | ToolId::Styles
        | ToolId::Night
        | ToolId::Settings => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::ScreenAction;
    use crate::test_support::Screen;

    #[test]
    fn titles_are_uppercase_tool_names() {
        let titles: Vec<_> = [
            ToolId::Timer,
            ToolId::Flash,
            ToolId::Aspect,
            ToolId::Raw,
            ToolId::Exposure,
        ]
        .into_iter()
        .map(tool_title)
        .collect();
        assert_eq!(titles, ["TIMER", "FLASH", "ASPECT", "RAW", "EXPOSURE"]);
    }

    #[test]
    fn has_option_row_agrees_with_the_entries_it_guards() {
        let config = ScreenConfig::default();
        for tool in [
            ToolId::Flash,
            ToolId::Raw,
            ToolId::Timer,
            ToolId::Exposure,
            ToolId::Aspect,
            ToolId::Grid,
            ToolId::Level,
            ToolId::Live,
            ToolId::Styles,
            ToolId::Night,
        ] {
            assert_eq!(
                has_option_row(tool),
                !option_entries(&config.timer, tool).is_empty(),
                "{tool:?}"
            );
        }
    }

    #[test]
    fn option_rows_follow_the_approved_sketch() {
        let config = ScreenConfig::default();
        let faces = |tool| -> Vec<OptionFace> {
            option_entries(&config.timer, tool)
                .into_iter()
                .map(|entry| entry.face)
                .collect()
        };
        let text = |value: &str| OptionFace::Label(value.to_owned());
        assert_eq!(
            faces(ToolId::Timer),
            [OptionFace::Icon(IconId::Timer), text("3"), text("5"), text("10")]
        );
        assert_eq!(
            faces(ToolId::Flash),
            [
                OptionFace::Icon(IconId::FlashAuto),
                OptionFace::Icon(IconId::FlashOn),
                OptionFace::Icon(IconId::FlashOff)
            ]
        );
        assert_eq!(faces(ToolId::Aspect), [text("4:3"), text("16:9"), text("1:1")]);
        assert_eq!(faces(ToolId::Raw), [text("Off"), text("On")]);
        assert!(faces(ToolId::Exposure).is_empty(), "у Exposure вместо ряда линейка");
    }

    #[test]
    fn values_follow_the_state_after_selection() {
        let config = ScreenConfig::default();
        let mut screen = Screen::ready();
        assert_eq!(card_value(&screen.state, &config, ToolId::Timer), "Off");
        screen.step(ScreenAction::ControlsMenuOpenRequested);
        screen.step(ScreenAction::ControlsItemSelected(ToolId::Timer));
        screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Timer(
            TimerSetting::Seconds5,
        )));
        assert_eq!(card_value(&screen.state, &config, ToolId::Timer), "5s");
        assert_eq!(
            current_option(&screen.state, ToolId::Timer),
            Some(ToolOption::Timer(TimerSetting::Seconds5))
        );
        assert_eq!(open_card_tool(&screen.state), Some(ToolId::Timer));
        assert_eq!(card_value(&screen.state, &config, ToolId::Aspect), "4:3");
        assert_eq!(card_value(&screen.state, &config, ToolId::Flash), "Off");
        for (mode, label) in [
            (FlashMode::Auto, "Auto"),
            (FlashMode::On, "On"),
            (FlashMode::Off, "Off"),
        ] {
            screen.state.settings.flash = mode;
            assert_eq!(card_value(&screen.state, &config, ToolId::Flash), label);
        }
    }
}
