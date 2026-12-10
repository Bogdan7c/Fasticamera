//! Страница выбора умолчания стабилизации (`Settings → Video`): `Horizon` в `4K` на `50/60 к/с` — неактивная строка
//! с причиной (решение владельца 10.12.2026), а в доступных форматах — обычная строка выбора.

use settings_contract::{AppSettings, SettingChange, SettingItem, VideoQuickChoice};
use ui_kit::list::RowAccessory;
use video_contract::{StabilizationMode, VideoFps, VideoResolution};

use super::RowIntent;
use super::content_tests::{checked_labels, row, rows, simple};
use crate::settings_view::SettingsPage;

fn stabilization_page(settings: &AppSettings) -> super::PageContent {
    simple(SettingsPage::Choice(SettingItem::VideoStabilizationMode), settings)
}

fn footnote_of(page: &super::PageContent) -> String {
    page.groups
        .iter()
        .filter_map(|group| group.footnote.clone())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn horizon_is_an_inert_row_with_the_reason_at_the_default_4k60() {
    // Заводской формат умолчаний — 4K60.
    let settings = AppSettings::default();
    let page = stabilization_page(&settings);

    let horizon = row(&page, "Horizon Leveling ±31°");
    assert_eq!(horizon.intent, RowIntent::Inert, "нажатия нет");
    assert_eq!(horizon.accessory, RowAccessory::None, "галочки нет");
    assert_eq!(horizon.value.as_deref(), Some("Unavailable"));
    assert!(
        footnote_of(&page).contains("Available up to 30 fps or in 1080p"),
        "причина названа в сноске: {}",
        footnote_of(&page)
    );
    // Остальные режимы остаются обычными строками выбора, галочка — у текущего умолчания.
    assert_eq!(checked_labels(&page), ["Standard"]);
    let selectable: Vec<_> = rows(&page)
        .into_iter()
        .filter(|row| matches!(row.intent, RowIntent::Choose(_)))
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(selectable, ["Off", "Standard", "Action"]);
}

#[test]
fn horizon_becomes_a_normal_choice_when_the_default_format_allows_it() {
    for (resolution, fps) in [
        (VideoResolution::Uhd4K, VideoFps::Fps30),
        (VideoResolution::Uhd4K, VideoFps::Fps24),
        (VideoResolution::P1080, VideoFps::Fps60),
        (VideoResolution::P720, VideoFps::Fps60),
    ] {
        let mut settings = AppSettings::default();
        settings.choose_video_default(VideoQuickChoice::Resolution(resolution));
        settings.choose_video_default(VideoQuickChoice::Fps(fps));
        let page = stabilization_page(&settings);

        let horizon = rows(&page)
            .into_iter()
            .find(|row| {
                row.intent
                    == RowIntent::Choose(SettingChange::VideoDefault(VideoQuickChoice::Stabilization(
                        StabilizationMode::Horizon,
                    )))
            })
            .unwrap_or_else(|| panic!("{resolution:?} {fps:?}: Horizon должен быть выбираемой строкой"));
        assert!(
            matches!(horizon.accessory, RowAccessory::Check(_)),
            "{resolution:?} {fps:?}"
        );
        assert!(
            !footnote_of(&page).contains("Available up to 30 fps"),
            "{resolution:?} {fps:?}: подписи о недоступности быть не должно"
        );
    }
}

#[test]
fn the_inert_row_follows_the_default_format_not_the_live_one() {
    // Живой формат ушёл на 1080p, но формат умолчаний остался 4K60: страница судит по умолчаниям.
    let mut settings = AppSettings::default();
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P1080));
    let page = stabilization_page(&settings);
    assert_eq!(row(&page, "Horizon Leveling ±31°").intent, RowIntent::Inert);
}
