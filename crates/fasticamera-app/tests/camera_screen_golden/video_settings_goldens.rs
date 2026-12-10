//! Эталонные снимки раздела `Settings → Video ›` на настоящем Vulkan `UiRenderer` (Mesa RADV).
//!
//! Каждая страница раздела снимается в портрете и в альбомной ориентации телефона и сверяется с хранимым эталоном
//! (`test-assets/camera-screen/golden/video_settings_*.pam`, допуск и перегенерация — `golden_files`). Страница
//! настроек не поворачивается вместе с телефоном, поэтому у страницы один эталон на обе ориентации (см. `check_page`).
//! Кроме сверки с эталоном каждый тест проверяет то, что эталон сам не гарантирует (его можно случайно
//! перегенерировать с поломанной страницей): открыта именно нужная страница, подложка непрозрачна, страница
//! нарисована (а не пустая) и визуально отличается от соседней страницы с теми же настройками.
//!
//! Что покрыто (страницы из `SettingsPage`): корень `Video` в трёх положениях прокрутки (формат / звук /
//! хранение), выбор стандарта HDR, качество `AAC`, качество `WAV`, место сохранения (`USB OTG` не подключён),
//! подстраница выбора кодека под `HDR` (кодек прибит к `HEVC`).

use std::sync::Arc;

use camera_screen::tools::ToolId;
use camera_screen::{CheckedStorage, ScreenAction, SettingsPage, VideoFacts};
use settings_contract::{
    AppSettings, PersistenceState, SettingItem, SettingsGeneration, SettingsSnapshot, VideoQuickDefaults, VideoSettings,
};
use shell_contract::orientation::DeviceOrientation;
use ui_core::geometry::Point;
use video_contract::{
    AacBitrateKbps, AudioFormat, AudioGainDb, AudioPipelineMode, BitratePreset, HdrStandard, ManualBitrateMbps,
    PcmBitDepth, StorageAvailability, StorageDestination, UriRef, VideoColorProfile,
};

use crate::driver::{HEIGHT_PX, ScreenDriver, WIDTH_PX};
use crate::golden_files::{check_golden, is_update_mode};
use crate::render_rig::Snapshot;
use crate::{near_black, render, with_rig};

/// Ширина левого поля списка (px), где у непрозрачной страницы обязана быть чистая чёрная подложка:
/// боковое поле списка — 16 pt (≈ 39 px), берём меньше.
const MARGIN_STRIP_PX: u32 = 20;
/// Какую долю площади области списка обязаны занимать «чернила» (не чёрные пиксели): пустая или не
/// дорисованная страница даёт почти ноль, а у настоящей страницы карточки, текст и значки занимают заметную долю.
const MIN_INK_FRACTION: f32 = 0.02;
/// Минимальная средняя разница по каналам (0…1) между двумя разными страницами одного раздела: у страниц с
/// разным содержимым разница на порядок выше, у одной и той же страницы — ноль.
const MIN_PAGE_DIFFERENCE: f32 = 0.005;
/// Сколько раз тянем список пальцем до положения «середина» и «низ». Один жест сдвигает список на
/// `SCROLL_DRAG_DISTANCE_PT`; три жеста гарантированно доводят до конца (дальше список упирается в край).
const SCROLL_DRAGS_TO_MIDDLE: usize = 1;
const SCROLL_DRAGS_TO_BOTTOM: usize = 3;
/// Начало и конец одного жеста прокрутки (pt): палец идёт снизу вверх по центру списка.
const SCROLL_FROM_PT: Point = Point { x: 220.0, y: 800.0 };
const SCROLL_TO_PT: Point = Point { x: 220.0, y: 120.0 };
/// Время успокоения инерции списка после жестов (мс).
const SCROLL_SETTLE_MS: i64 = 2_500;
/// Время появления страницы после открытия или перехода по стопке (мс).
const PAGE_SETTLE_MS: i64 = 300;
/// Время открытия шторки меню перед выбором «Settings» (мс).
const MENU_OPEN_MS: i64 = 700;
/// Время поворота значков/страницы после смены ориентации телефона (мс).
const ROTATION_SETTLE_MS: i64 = 1_200;
/// Поворот значков при ориентации «влево» (по часовой, градусы) и допуск сверки поворота.
const LANDSCAPE_LEFT_ICON_ROTATION_DEGREES: f32 = 90.0;
const ROTATION_TOLERANCE_DEGREES: f32 = 0.5;
/// Допустимая средняя разница между портретным и альбомным кадром одной страницы: страница не поворачивается,
/// кадры совпадают пиксель в пиксель, допуск — только на шум округления рендера.
const SAME_PAGE_MAX_DIFFERENCE: f32 = 1.0e-4;
/// Ручной битрейт, показанный на корне (внутри потолка устройства), Мбит/с.
const MANUAL_BITRATE_MBPS: u16 = 120;
/// Усиление собственного DSP звука, дБ: заметное положение ползунка `Input gain`.
const OWN_DSP_GAIN_DB: i8 = 9;

/// Ориентация телефона в кадре: значки и страница поворачиваются, подложка остаётся портретной.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posture {
    Portrait,
    LandscapeLeft,
}

impl Posture {
    const ALL: [Self; 2] = [Self::Portrait, Self::LandscapeLeft];

    /// На сколько градусов экран обязан повернуть значки камеры при такой ориентации телефона.
    fn icon_rotation_degrees(self) -> f32 {
        match self {
            Self::Portrait => 0.0,
            Self::LandscapeLeft => LANDSCAPE_LEFT_ICON_ROTATION_DEGREES,
        }
    }

    fn orientation(self) -> DeviceOrientation {
        match self {
            Self::Portrait => DeviceOrientation::Portrait,
            Self::LandscapeLeft => DeviceOrientation::LandscapeLeft,
        }
    }
}

/// Описание одного кадра страницы: что настроить, куда перейти, насколько прокрутить.
struct PageShot {
    /// Правка живых видео-настроек; умолчания быстрых ручек берутся из результата.
    edit: fn(&mut VideoSettings),
    /// Факты видео (носитель и т. п.), если они нужны странице.
    facts: Option<fn() -> VideoFacts>,
    /// Страницы, которые нужно открыть поверх `Video` (стопка).
    pushed: &'static [SettingsPage],
    /// Сколько жестов прокрутки сделать на открытой странице.
    scroll_drags: usize,
}

impl PageShot {
    /// Страница, которую обязан показывать кадр: последняя в стопке (или корень `Video`).
    fn expected_page(&self) -> SettingsPage {
        self.pushed.last().copied().unwrap_or(SettingsPage::Video)
    }

    /// Тот же кадр, но на родительской странице (без последней страницы стопки): «соседняя» страница для сравнения.
    fn parent(&self) -> Self {
        Self {
            edit: self.edit,
            facts: self.facts,
            pushed: &self.pushed[..self.pushed.len().saturating_sub(1)],
            scroll_drags: 0,
        }
    }
}

/// Экран на странице, заданной `shot`, в ориентации `posture`: путь тот же, что у пользователя
/// (шторка → «Settings» → страницы стопкой → прокрутка пальцем).
fn driver_for(shot: &PageShot, posture: Posture) -> ScreenDriver {
    let mut settings = AppSettings::default();
    (shot.edit)(&mut settings.video);
    // Страница `Settings` показывает умолчания быстрых ручек (W4): на «свежей установке» они равны живым значениям.
    settings.video_defaults = VideoQuickDefaults::taken_from(&settings.video);

    let mut driver = ScreenDriver::new();
    driver.act(ScreenAction::DeviceOrientationChanged(posture.orientation()));
    driver.run(ROTATION_SETTLE_MS);
    driver.act(ScreenAction::ControlsMenuOpenRequested);
    driver.run(MENU_OPEN_MS);
    driver.act(ScreenAction::ControlsItemSelected(ToolId::Settings));
    driver.act(ScreenAction::SettingsFactsChanged(Arc::new(SettingsSnapshot {
        generation: SettingsGeneration::INITIAL.next(),
        settings,
        persistence: PersistenceState::Saved,
        warnings: Vec::new(),
    })));
    if let Some(facts) = shot.facts {
        driver.act(ScreenAction::VideoFactsChanged(facts()));
    }
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Video));
    for page in shot.pushed {
        driver.act(ScreenAction::SettingsPagePushed(*page));
    }
    driver.run(PAGE_SETTLE_MS);
    for _ in 0..shot.scroll_drags {
        driver.drag(SCROLL_FROM_PT, SCROLL_TO_PT);
    }
    if shot.scroll_drags > 0 {
        driver.run(SCROLL_SETTLE_MS);
    }
    driver
}

/// Область страницы без бокового поля: по ней считаем «чернила».
fn page_body_window() -> (u32, u32, u32, u32) {
    (MARGIN_STRIP_PX, 0, WIDTH_PX, HEIGHT_PX)
}

/// Чёрная подложка на боковом поле: ни пикселя кадра камеры, ни карточек.
fn margin_strip_is_black(snapshot: &Snapshot) -> bool {
    let (top, bottom) = (HEIGHT_PX / 8, HEIGHT_PX - HEIGHT_PX / 8);
    snapshot.count_in((0, top, MARGIN_STRIP_PX, bottom), |pixel| !near_black(pixel)) == 0
}

/// Доля не чёрных пикселей в области страницы.
fn ink_fraction(snapshot: &Snapshot) -> f32 {
    let window = page_body_window();
    let area = ((window.2 - window.0) * (window.3 - window.1)) as f32;
    snapshot.count_in(window, |pixel| !near_black(pixel)) as f32 / area
}

/// Средняя разница двух кадров по всей странице.
fn page_difference(first: &Snapshot, second: &Snapshot) -> f32 {
    first.mean_difference_in(second, (0, 0, WIDTH_PX, HEIGHT_PX))
}

/// Снимает страницу `shot` в обеих ориентациях, проверяет её и сверяет с эталоном `name`.
///
/// Страница настроек НЕ поворачивается вместе с телефоном (поворачиваются только значки камеры): в альбомной
/// ориентации она обязана выглядеть так же, как в портретной, поэтому хранится один эталон на страницу, а
/// альбомный кадр сверяется с ним же и дополнительно с портретным кадром напрямую. Сам поворот при этом
/// обязан дойти до экрана (иначе тест ничего не проверял бы про альбомную ориентацию).
/// Возвращает портретный кадр — для сравнения с соседней страницей.
fn check_page(rig: &mut crate::render_rig::RenderRig, name: &str, shot: &PageShot) -> Snapshot {
    let mut portrait_snapshot = None;
    let mut landscape_snapshot = None;
    for posture in Posture::ALL {
        let driver = driver_for(shot, posture);
        let route = driver.screen().state().settings_view().route().current();
        assert_eq!(
            route,
            Some(shot.expected_page()),
            "{name} ({posture:?}): открыта не та страница"
        );
        let rotation = driver.screen().state().icon_rotation_clockwise_degrees();
        assert!(
            (rotation - posture.icon_rotation_degrees()).abs() < ROTATION_TOLERANCE_DEGREES,
            "{name} ({posture:?}): ориентация телефона не дошла до экрана, поворот значков {rotation}°"
        );
        let snapshot = render(rig, &driver);
        assert!(
            margin_strip_is_black(&snapshot),
            "{name} ({posture:?}): под страницей виден кадр камеры или другая картинка"
        );
        assert!(
            ink_fraction(&snapshot) >= MIN_INK_FRACTION,
            "{name} ({posture:?}): страница пустая, чернил {:.4} < {MIN_INK_FRACTION}",
            ink_fraction(&snapshot)
        );
        match posture {
            Posture::Portrait => {
                check_golden(name, &snapshot);
                portrait_snapshot = Some(snapshot);
            }
            Posture::LandscapeLeft => {
                // При перегенерации эталон пишет только портретный кадр: альбомный не должен его затирать.
                if !is_update_mode() {
                    check_golden(name, &snapshot);
                }
                landscape_snapshot = Some(snapshot);
            }
        }
    }
    let portrait = portrait_snapshot.expect("портретный кадр снят");
    let landscape = landscape_snapshot.expect("альбомный кадр снят");
    let difference = page_difference(&portrait, &landscape);
    assert!(
        difference <= SAME_PAGE_MAX_DIFFERENCE,
        "{name}: страница в альбомной ориентации отличается от портретной (разница {difference:.5}); если \
         страница стала поворачиваться намеренно — заведите отдельные альбомные эталоны"
    );
    portrait
}

/// Страница обязана отличаться от своей родительской страницы с теми же настройками.
fn assert_differs_from_parent(rig: &mut crate::render_rig::RenderRig, name: &str, shot: &PageShot, page: &Snapshot) {
    let parent = driver_for(&shot.parent(), Posture::Portrait);
    let parent_snapshot = render(rig, &parent);
    let difference = page_difference(page, &parent_snapshot);
    assert!(
        difference >= MIN_PAGE_DIFFERENCE,
        "{name}: страница не отличается от родительской (разница {difference:.4} < {MIN_PAGE_DIFFERENCE})"
    );
}

// --- Настройки и факты кадров -------------------------------------------------------------------------------------

/// HDR PQ и ручной битрейт: наверху корня виден слайдер битрейта и прибитый кодек.
fn hdr_pq_manual_bitrate(video: &mut VideoSettings) {
    video.hdr_standard = HdrStandard::Pq;
    video.color = VideoColorProfile::Hdr10Pq;
    video.bitrate_preset = BitratePreset::ManualMbps(
        ManualBitrateMbps::try_from(MANUAL_BITRATE_MBPS).expect("ручной битрейт в пределах контракта"),
    );
}

/// Собственный DSP с усилением: в середине корня виден ползунок `Input gain` и ветрозащита.
fn own_dsp_with_gain(video: &mut VideoSettings) {
    video.audio.pipeline = AudioPipelineMode::OwnDsp;
    video.audio.dsp.gain_db = AudioGainDb::try_from(OWN_DSP_GAIN_DB).expect("усиление в пределах контракта");
}

/// USB OTG выбран местом сохранения, но не подключён: внизу корня и на странице места виден статус.
fn usb_otg_selected(video: &mut VideoSettings) {
    video.storage = usb_destination();
}

fn usb_destination() -> StorageDestination {
    StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/tree".to_owned()).expect("корректный URI дерева"))
}

fn usb_disconnected_facts() -> VideoFacts {
    VideoFacts {
        storage: Some(CheckedStorage {
            destination: usb_destination(),
            availability: StorageAvailability::ExternalStorageUnavailable {
                reason: "USB disconnected".to_owned(),
            },
        }),
        ..VideoFacts::default()
    }
}

fn aac_320(video: &mut VideoSettings) {
    video.audio.format = AudioFormat::Aac {
        bitrate_kbps: AacBitrateKbps::Kbps320,
    };
}

fn wav_24_bit(video: &mut VideoSettings) {
    video.audio.format = AudioFormat::WavLpcm {
        bits: PcmBitDepth::Bits24,
    };
}

// --- Тесты --------------------------------------------------------------------------------------------------------

#[test]
fn video_settings_root_scroll_positions_match_reference_in_portrait_and_landscape_and_differ_from_each_other() {
    with_rig(|rig| {
        let top = PageShot {
            edit: hdr_pq_manual_bitrate,
            facts: None,
            pushed: &[],
            scroll_drags: 0,
        };
        let middle = PageShot {
            edit: |video| {
                hdr_pq_manual_bitrate(video);
                own_dsp_with_gain(video);
            },
            facts: None,
            pushed: &[],
            scroll_drags: SCROLL_DRAGS_TO_MIDDLE,
        };
        let bottom = PageShot {
            edit: |video| {
                hdr_pq_manual_bitrate(video);
                own_dsp_with_gain(video);
                usb_otg_selected(video);
            },
            facts: Some(usb_disconnected_facts),
            pushed: &[],
            scroll_drags: SCROLL_DRAGS_TO_BOTTOM,
        };
        let top_snapshot = check_page(rig, "video_settings_root_top", &top);
        let middle_snapshot = check_page(rig, "video_settings_root_middle", &middle);
        let bottom_snapshot = check_page(rig, "video_settings_root_bottom", &bottom);
        for (first, second, what) in [
            (&top_snapshot, &middle_snapshot, "верх и середина"),
            (&middle_snapshot, &bottom_snapshot, "середина и низ"),
            (&top_snapshot, &bottom_snapshot, "верх и низ"),
        ] {
            assert!(
                page_difference(first, second) >= MIN_PAGE_DIFFERENCE,
                "прокрутка корня Video не меняет картинку: {what}"
            );
        }
    });
}

#[test]
fn video_settings_hdr_standard_page_matches_reference_in_portrait_and_landscape() {
    with_rig(|rig| {
        let shot = PageShot {
            edit: hdr_pq_manual_bitrate,
            facts: None,
            pushed: &[SettingsPage::VideoHdrStandard],
            scroll_drags: 0,
        };
        let page = check_page(rig, "video_settings_hdr_standard", &shot);
        assert_differs_from_parent(rig, "video_settings_hdr_standard", &shot, &page);
    });
}

#[test]
fn video_settings_aac_quality_page_matches_reference_in_portrait_and_landscape() {
    with_rig(|rig| {
        let shot = PageShot {
            edit: aac_320,
            facts: None,
            pushed: &[SettingsPage::VideoAudioQuality],
            scroll_drags: 0,
        };
        let page = check_page(rig, "video_settings_audio_quality_aac", &shot);
        assert_differs_from_parent(rig, "video_settings_audio_quality_aac", &shot, &page);
    });
}

#[test]
fn video_settings_wav_quality_page_matches_reference_in_portrait_and_landscape_and_differs_from_aac() {
    with_rig(|rig| {
        let shot = PageShot {
            edit: wav_24_bit,
            facts: None,
            pushed: &[SettingsPage::VideoAudioQuality],
            scroll_drags: 0,
        };
        let page = check_page(rig, "video_settings_audio_quality_wav", &shot);
        assert_differs_from_parent(rig, "video_settings_audio_quality_wav", &shot, &page);
        // Страница качества показывает варианты выбранного формата: у WAV они другие, чем у AAC.
        let aac_shot = PageShot { edit: aac_320, ..shot };
        let aac_page = render(rig, &driver_for(&aac_shot, Posture::Portrait));
        assert!(
            page_difference(&page, &aac_page) >= MIN_PAGE_DIFFERENCE,
            "страница качества WAV не отличается от страницы AAC"
        );
    });
}

#[test]
fn video_settings_storage_destination_page_with_disconnected_usb_matches_reference_in_portrait_and_landscape() {
    with_rig(|rig| {
        let shot = PageShot {
            edit: usb_otg_selected,
            facts: Some(usb_disconnected_facts),
            pushed: &[SettingsPage::VideoStorageDestination],
            scroll_drags: 0,
        };
        let page = check_page(rig, "video_settings_storage_destination_usb", &shot);
        assert_differs_from_parent(rig, "video_settings_storage_destination_usb", &shot, &page);
    });
}

#[test]
fn video_settings_codec_choice_page_under_hdr_matches_reference_in_portrait_and_landscape() {
    with_rig(|rig| {
        let shot = PageShot {
            edit: hdr_pq_manual_bitrate,
            facts: None,
            pushed: &[SettingsPage::Choice(SettingItem::VideoCodec)],
            scroll_drags: 0,
        };
        let page = check_page(rig, "video_settings_codec_choice_hdr", &shot);
        assert_differs_from_parent(rig, "video_settings_codec_choice_hdr", &shot, &page);
    });
}
