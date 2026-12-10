//! Эталонные снимки правила «`Horizon` в `4K` только до `30 к/с`» (решение владельца 10.12.2026) на настоящем Vulkan
//! `UiRenderer`: карточка STAB над затвором и страница выбора умолчания `Settings → Video → Stabilization`.
//!
//! Каждое место снято в двух форматах: `4K60` (`Horizon` неактивен, причина подписана) и `4K30` (всё как обычно).
//! Кроме сверки с эталоном тесты проверяют то, что эталон сам не гарантирует (его можно случайно перегенерировать с
//! поломкой): неактивный вариант отличается от активного, а соседние варианты остались прежними.

use std::sync::Arc;

use camera_screen::modes::CaptureMode;
use camera_screen::tools::ToolId;
use camera_screen::{PanelState, ScreenAction, SettingsPage};
use settings_contract::{
    AppSettings, PersistenceState, SettingItem, SettingsGeneration, SettingsSnapshot, VideoQuickDefaults,
};
use video_contract::{StabilizationMode, VideoFps, VideoResolution};

use crate::driver::{HEIGHT_PX, SETTLE_MS, ScreenDriver, WIDTH_PX};
use crate::golden_files::check_golden;
use crate::{Window, card_option_window, card_top_px, render, with_rig};

/// Сколько вариантов в ряду STAB: `Off`, `Standard`, `Action`, `Horizon`.
const STAB_OPTION_COUNT: usize = 4;
/// Номера вариантов в ряду STAB.
const ACTION_INDEX: usize = 2;
const HORIZON_INDEX: usize = 3;
/// Время открытия шторки меню перед выбором инструмента (мс).
const MENU_OPEN_MS: i64 = 700;
/// Время появления страницы настроек после перехода (мс).
const PAGE_SETTLE_MS: i64 = 300;
/// Порог средней разницы (0…1) между двумя кадрами в окне: «заметно отличается». У одинаковых окон разница около
/// нуля, у приглушённого варианта на порядок выше.
const MIN_VISIBLE_DIFFERENCE: f32 = 0.002;
/// Порог для страницы целиком: у страницы настроек отличаются две узкие строки текста на всём экране, поэтому
/// средняя разница по кадру мала (≈ 0,001), но на порядок выше нуля, который даёт одна и та же страница.
const MIN_PAGE_DIFFERENCE: f32 = 0.0005;
/// Допустимая разница у окон, которые обязаны остаться прежними (шум округления рендера).
const MAX_UNCHANGED_DIFFERENCE: f32 = 1.0e-4;
/// Окно подписи причины под рядом вариантов: центр `T + 160 pt` (`CardLayout::options_caption_center_from_top_pt`),
/// запас по высоте ±12 pt, по ширине — вся карточка без полей.
fn caption_window() -> Window {
    let scale = f64::from(crate::driver::PX_PER_PT);
    let center_y = f64::from(card_top_px()) + 160.0 * scale;
    (
        (20.0 * scale) as u32,
        (center_y - 12.0 * scale) as u32,
        WIDTH_PX - (20.0 * scale) as u32,
        (center_y + 12.0 * scale) as u32,
    )
}

/// Экран VIDEO с открытой карточкой STAB при формате `4K` на `fps`: меню и выбор инструмента — как у пользователя.
fn stabilization_card_at_4k(fps: VideoFps) -> ScreenDriver {
    let mut settings = AppSettings::default();
    settings.video.resolution = VideoResolution::Uhd4K;
    settings.video.fps = fps;
    settings.video.stabilization.mode = StabilizationMode::Standard;
    settings.video_defaults = VideoQuickDefaults::taken_from(&settings.video);

    let mut driver = ScreenDriver::new();
    driver.act(ScreenAction::SettingsFactsChanged(snapshot_of(settings)));
    driver.act(ScreenAction::ModeSelected(CaptureMode::Video));
    driver.run(SETTLE_MS);
    driver.act(ScreenAction::ControlsMenuOpenRequested);
    driver.run(MENU_OPEN_MS);
    driver.act(ScreenAction::ControlsItemSelected(ToolId::Stabilization));
    driver.run(SETTLE_MS);
    driver.drain_effects();
    driver
}

fn snapshot_of(settings: AppSettings) -> Arc<SettingsSnapshot> {
    Arc::new(SettingsSnapshot {
        generation: SettingsGeneration::INITIAL.next(),
        settings,
        persistence: PersistenceState::Saved,
        warnings: Vec::new(),
    })
}

#[test]
fn stabilization_card_shows_horizon_inactive_with_the_reason_at_4k60_and_normal_at_4k30() {
    with_rig(|rig| {
        let at_60 = stabilization_card_at_4k(VideoFps::Fps60);
        let at_30 = stabilization_card_at_4k(VideoFps::Fps30);
        for driver in [&at_60, &at_30] {
            assert_eq!(
                driver.screen().state().panel(),
                PanelState::Submenu(ToolId::Stabilization),
                "открыта именно карточка STAB"
            );
        }
        let snapshot_60 = render(rig, &at_60);
        let snapshot_30 = render(rig, &at_30);

        let horizon = card_option_window(HORIZON_INDEX, STAB_OPTION_COUNT);
        let action = card_option_window(ACTION_INDEX, STAB_OPTION_COUNT);
        assert!(
            snapshot_60.mean_difference_in(&snapshot_30, horizon) >= MIN_VISIBLE_DIFFERENCE,
            "Horizon при 4K60 приглушён и отличается от активного при 4K30"
        );
        assert!(
            snapshot_60.mean_difference_in(&snapshot_30, action) <= MAX_UNCHANGED_DIFFERENCE,
            "соседний вариант Action остался прежним"
        );
        assert!(
            snapshot_60.mean_difference_in(&snapshot_30, caption_window()) >= MIN_VISIBLE_DIFFERENCE,
            "причина подписана только при 4K60"
        );

        check_golden("stabilization_card_horizon_unavailable_4k60", &snapshot_60);
        check_golden("stabilization_card_horizon_available_4k30", &snapshot_30);
    });
}

/// Страница выбора умолчания стабилизации при формате умолчаний `4K` на `fps`.
fn stabilization_choice_page_at_4k(fps: VideoFps) -> ScreenDriver {
    let mut settings = AppSettings::default();
    settings.video.resolution = VideoResolution::Uhd4K;
    settings.video.fps = fps;
    settings.video_defaults = VideoQuickDefaults::taken_from(&settings.video);

    let mut driver = ScreenDriver::new();
    driver.act(ScreenAction::ControlsMenuOpenRequested);
    driver.run(MENU_OPEN_MS);
    driver.act(ScreenAction::ControlsItemSelected(ToolId::Settings));
    driver.act(ScreenAction::SettingsFactsChanged(snapshot_of(settings)));
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Video));
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
        SettingItem::VideoStabilizationMode,
    )));
    driver.run(PAGE_SETTLE_MS);
    driver
}

#[test]
fn stabilization_settings_page_shows_horizon_inactive_with_the_reason_at_4k60_and_normal_at_4k30() {
    with_rig(|rig| {
        let at_60 = stabilization_choice_page_at_4k(VideoFps::Fps60);
        let at_30 = stabilization_choice_page_at_4k(VideoFps::Fps30);
        for driver in [&at_60, &at_30] {
            assert_eq!(
                driver.screen().state().settings_view().route().current(),
                Some(SettingsPage::Choice(SettingItem::VideoStabilizationMode)),
                "открыта именно страница выбора стабилизации"
            );
        }
        let snapshot_60 = render(rig, &at_60);
        let snapshot_30 = render(rig, &at_30);

        // Страницы одной раскладки, но у 4K60 неактивна строка Horizon и в сноске названа причина: разница видна.
        let difference = snapshot_60.mean_difference_in(&snapshot_30, (0, 0, WIDTH_PX, HEIGHT_PX));
        assert!(
            difference >= MIN_PAGE_DIFFERENCE,
            "страница 4K60 не отличается от 4K30 (разница {difference:.5}): неактивная строка не нарисована"
        );

        check_golden("settings_stabilization_horizon_unavailable_4k60", &snapshot_60);
        check_golden("settings_stabilization_horizon_available_4k30", &snapshot_30);
    });
}
