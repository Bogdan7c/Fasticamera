//! Тесты возврата ручной выдержки человека после урезания пределом кадра (решение владельца 19.12.2026, `A3`).
//!
//! Эталонный сценарий: на фронтальной камере (30 к/с) стоит ручная `1/40`; переворот на заднюю (60 к/с) ставит
//! предел `1/60`; переворот обратно обязан вернуть `1/40`. Тесты проверяют отправленные камере команды и память
//! экрана, а не факт вызова пересчёта; факты камеры подаются так, как их строит приложение: верхний предел
//! выдержки в них равен длительности кадра ТЕКУЩЕГО потока.

use camera_contract::control::{Control, ExposureTime, Iso, ManualExposureAdjustment};
use camera_contract::ids::LensRole;
use video_contract::{SpaceStatus, VideoFps, VideoResolution};

use super::video_tests::{enter_video, ready_storage, shutter_ns};
use crate::action::ScreenAction;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::manual_exposure_facts::{ManualExposureFacts, ManualExposureRanges, ManualExposureSupport};
use crate::modes::CaptureMode;
use crate::state::PanelState;
use crate::test_support::{Screen, at_ms, settings_facts, zoom_facts};
use crate::tools::ToolId;
use crate::video::{ClippedShutterWish, adjust_manual_shutter_on_fps_change, shutter_presets_for_fps};

/// `1/40` с: выдержка человека из эталонного сценария.
const HUMAN_ONE_FORTIETH_NS: u64 = 25_000_000;
/// Предел кадра 60 к/с так, как его считает экран (`1e9 / 60`, целочисленно).
const CAP_60_NS: u64 = 1_000_000_000 / 60;
/// Предел кадра 30 к/с.
const CAP_30_NS: u64 = 1_000_000_000 / 30;
/// Предел кадра 24 к/с.
const CAP_24_NS: u64 = 1_000_000_000 / 24;

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ненулевой ISO")
}

/// Факты камеры `role` с ручной выдержкой `shutter` и верхним пределом, равным кадру `stream_fps`.
fn camera_facts(role: LensRole, shutter: Control<ExposureTime>, stream_fps: u64) -> ScreenAction {
    let mut facts = zoom_facts(role);
    facts.manual_exposure = ManualExposureFacts {
        shutter_control: shutter,
        iso_control: Control::Auto,
        live_shutter: match shutter {
            Control::Manual(value) => Some(value),
            Control::Auto => Some(shutter_ns(8_333_333)),
        },
        live_iso: None,
        support: ManualExposureSupport::Supported(ManualExposureRanges {
            min_shutter: shutter_ns(100_000),
            max_shutter: shutter_ns(1_000_000_000 / stream_fps),
            min_iso: iso(100),
            max_iso: iso(6400),
        }),
    };
    ScreenAction::CameraFactsChanged(facts)
}

/// Настройки 4K60: на фронтальной камере действующая частота падает до 30, на задней остаётся 60.
fn set_settings_4k60(screen: &mut Screen) {
    screen.step(settings_facts(|settings| {
        settings.video.resolution = VideoResolution::Uhd4K;
        settings.video.fps = VideoFps::Fps60;
    }));
}

/// Экран в `VIDEO` на задней камере (4K60), выдержка в автомате; потом человек уходит на фронтальную и ставит `1/40`.
fn screen_with_human_shutter_on_front() -> Screen {
    let mut screen = Screen::ready();
    screen.step(camera_facts(LensRole::Wide, Control::Auto, 60));
    set_settings_4k60(&mut screen);
    enter_video(&mut screen);
    // Переворот на фронтальную (30 к/с), факты фронтальной приходят.
    screen.step(ScreenAction::FlipCameraRequested { at: at_ms(100) });
    screen.step(camera_facts(LensRole::Front, Control::Auto, 30));
    human_drags_shutter(&mut screen, HUMAN_ONE_FORTIETH_NS, LensRole::Front, 30);
    screen
}

/// Человек тянет шкалу выдержки; движок подтверждает фактом `Manual(value)` (предел кадра `stream_fps`).
fn human_drags_shutter(screen: &mut Screen, nanos: u64, role: LensRole, stream_fps: u64) {
    if screen.state.panel != PanelState::Submenu(ToolId::ManualExposure) {
        screen.step(ScreenAction::ManualExposureButtonTapped);
    }
    let drag = screen.step(ScreenAction::ManualShutterDragged(shutter_ns(nanos)));
    assert_eq!(
        shutter_commands(&drag.effects),
        [Control::Manual(shutter_ns(nanos))],
        "шкала шлёт выдержку человека как есть"
    );
    screen.step(camera_facts(role, Control::Manual(shutter_ns(nanos)), stream_fps));
}

/// Все команды ручной выдержки среди эффектов, по порядку.
fn shutter_commands(effects: &[Effect]) -> Vec<Control<ExposureTime>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Camera(ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter { value })) => {
                Some(*value)
            }
            _ => None,
        })
        .collect()
}

/// Есть ли среди эффектов любое изменение экспозиции камеры.
fn has_any_exposure_command(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Camera(ScreenCameraIntent::AdjustExposure(_))))
}

fn flip(screen: &mut Screen, at: i64) -> Vec<Effect> {
    screen.step(ScreenAction::FlipCameraRequested { at: at_ms(at) }).effects
}

#[test]
fn flipping_to_back_and_forth_returns_the_humans_one_fortieth() {
    let mut screen = screen_with_human_shutter_on_front();

    // Фронтальная -> задняя (30 -> 60 к/с): предел 1/60 ставится, но желаемое человека запомнено.
    let to_back = flip(&mut screen, 1_000);
    assert_eq!(
        shutter_commands(&to_back),
        [Control::Manual(shutter_ns(CAP_60_NS))],
        "на 60 к/с камера снимает предел 1/60"
    );
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::ClippedFrom {
            wished: shutter_ns(HUMAN_ONE_FORTIETH_NS)
        }
    );
    // Факты задней камеры: выдержка 1/60, предел кадра 1/60.
    screen.step(camera_facts(LensRole::Wide, Control::Manual(shutter_ns(CAP_60_NS)), 60));

    // Задняя -> фронтальная: возвращается ровно 1/40, память пуста.
    let to_front = flip(&mut screen, 2_000);
    assert_eq!(
        shutter_commands(&to_front),
        [Control::Manual(shutter_ns(HUMAN_ONE_FORTIETH_NS))],
        "обратный переворот возвращает 1/40, а не оставляет урезанное 1/60"
    );
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
}

#[test]
fn the_wish_survives_flips_during_recording_too() {
    let mut screen = screen_with_human_shutter_on_front();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(500) });
    assert!(screen.state.shutter.is_video_active(), "запись идёт");

    let to_back = flip(&mut screen, 1_000);
    assert_eq!(shutter_commands(&to_back), [Control::Manual(shutter_ns(CAP_60_NS))]);
    screen.step(camera_facts(LensRole::Wide, Control::Manual(shutter_ns(CAP_60_NS)), 60));

    let to_front = flip(&mut screen, 2_000);
    assert_eq!(
        shutter_commands(&to_front),
        [Control::Manual(shutter_ns(HUMAN_ONE_FORTIETH_NS))]
    );
}

#[test]
fn double_flip_before_new_facts_arrive_does_not_leave_the_clipped_value() {
    let mut screen = screen_with_human_shutter_on_front();

    let to_back = flip(&mut screen, 1_000);
    assert_eq!(shutter_commands(&to_back), [Control::Manual(shutter_ns(CAP_60_NS))]);
    // Факты новой камеры НЕ пришли: в `facts.manual_exposure` всё ещё фронтальная камера с 1/40, то есть
    // сравнение с фактами ошибочно решило бы, что слать нечего, а у движка уже лежит урезанное 1/60.
    let back_to_front = flip(&mut screen, 1_050);
    assert_eq!(
        shutter_commands(&back_to_front),
        [Control::Manual(shutter_ns(HUMAN_ONE_FORTIETH_NS))],
        "вторая команда обязана перебить урезание, даже если факты ещё не обновились"
    );
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
}

/// Прогоняет цепочку 24 -> 60 -> 30 -> 24 на задней камере; `refresh_facts` — приходят ли факты между шагами.
fn run_fps_chain(refresh_facts: bool) {
    let mut screen = Screen::ready();
    screen.step(camera_facts(LensRole::Wide, Control::Auto, 24));
    screen.step(settings_facts(|settings| {
        settings.video.resolution = VideoResolution::Uhd4K;
        settings.video.fps = VideoFps::Fps24;
    }));
    enter_video(&mut screen);
    human_drags_shutter(&mut screen, CAP_24_NS, LensRole::Wide, 24);

    // (к/с, ожидаемая отправленная выдержка, предел кадра нового потока)
    let steps = [
        (VideoFps::Fps60, CAP_60_NS, 60u64),
        (VideoFps::Fps30, CAP_30_NS, 30),
        (VideoFps::Fps24, CAP_24_NS, 24),
    ];
    for (fps, expected_ns, stream_fps) in steps {
        if screen.state.panel != PanelState::VideoFormatPopover {
            screen.step(ScreenAction::VideoFormatPillTapped);
        }
        let selected = screen.step(ScreenAction::VideoFpsSelected(fps));
        assert_eq!(
            shutter_commands(&selected.effects),
            [Control::Manual(shutter_ns(expected_ns))],
            "на {fps:?} выдержка человека 1/24 урезается или возвращается до {expected_ns} нс"
        );
        // Снимок настроек с новой частотой не должен слать ничего, кроме того же значения.
        let snapshot = screen.step(settings_facts(|settings| {
            settings.video.resolution = VideoResolution::Uhd4K;
            settings.video.fps = fps;
        }));
        for repeated in shutter_commands(&snapshot.effects) {
            assert_eq!(
                repeated,
                Control::Manual(shutter_ns(expected_ns)),
                "снимок настроек не должен слать иное значение"
            );
        }
        if refresh_facts {
            screen.step(camera_facts(
                LensRole::Wide,
                Control::Manual(shutter_ns(expected_ns)),
                stream_fps,
            ));
        }
    }
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped,
        "на 24 к/с желаемое вернулось целиком"
    );
}

#[test]
fn fps_chain_24_60_30_24_walks_the_limit_up_and_back_to_the_humans_value() {
    run_fps_chain(true);
}

#[test]
fn fps_chain_gives_the_same_result_when_camera_facts_lag_behind() {
    run_fps_chain(false);
}

#[test]
fn a_manual_edit_between_flips_makes_the_screen_forget_the_old_wish() {
    let mut screen = screen_with_human_shutter_on_front();
    flip(&mut screen, 1_000);
    screen.step(camera_facts(LensRole::Wide, Control::Manual(shutter_ns(CAP_60_NS)), 60));

    // Человек на задней камере сам ставит 1/100 (короче предела 1/60).
    human_drags_shutter(&mut screen, 10_000_000, LensRole::Wide, 60);
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );

    let to_front = flip(&mut screen, 2_000);
    assert!(
        shutter_commands(&to_front).is_empty(),
        "1/100 короче любого предела, прежнее 1/40 забыто: слать нечего, получено {:?}",
        shutter_commands(&to_front)
    );
}

#[test]
fn going_auto_forgets_the_wish_and_nothing_is_sent_on_the_way_back() {
    let mut screen = screen_with_human_shutter_on_front();
    flip(&mut screen, 1_000);
    screen.step(camera_facts(LensRole::Wide, Control::Manual(shutter_ns(CAP_60_NS)), 60));

    let auto = screen.step(ScreenAction::ManualShutterAutoTapped);
    assert_eq!(shutter_commands(&auto.effects), [Control::Auto]);
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
    screen.step(camera_facts(LensRole::Wide, Control::Auto, 60));

    let to_front = flip(&mut screen, 2_000);
    assert!(!has_any_exposure_command(&to_front), "в автомате возвращать нечего");
}

#[test]
fn long_press_reset_to_auto_forgets_the_wish() {
    let mut screen = screen_with_human_shutter_on_front();
    flip(&mut screen, 1_000);
    assert_ne!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
    screen.step(ScreenAction::ManualExposureButtonLongPressed);
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
}

#[test]
fn picking_a_180_chip_forgets_the_wish_and_the_180_rule_recalculates_both_ways_as_before() {
    let mut screen = screen_with_human_shutter_on_front();
    flip(&mut screen, 1_000);
    screen.step(camera_facts(LensRole::Wide, Control::Manual(shutter_ns(CAP_60_NS)), 60));

    // Чип 180° на 60 к/с (1/120).
    let chip_60 = shutter_presets_for_fps(VideoFps::Fps60)[1];
    assert!(chip_60.is_180_degree);
    screen.step(ScreenAction::ManualShutterPresetSelected(chip_60));
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped,
        "чип стёр память о 1/40"
    );
    // Пределы здесь широкие (`stream_fps = 1`): тест про правило 180°, а не про предел кадра прежнего потока.
    screen.step(camera_facts(LensRole::Wide, Control::Manual(chip_60.exposure), 1));

    // 60 -> 30: 180° пересчитывается в 1/60.
    let to_front = flip(&mut screen, 2_000);
    let chip_30 = shutter_presets_for_fps(VideoFps::Fps30)[1];
    assert_eq!(
        shutter_commands(&to_front),
        [Control::Manual(chip_30.exposure)],
        "правило 180° пересчитывает 1/120 -> 1/60"
    );
    screen.step(camera_facts(LensRole::Front, Control::Manual(chip_30.exposure), 1));

    // 30 -> 60: обратно в 1/120.
    let to_back = flip(&mut screen, 3_000);
    assert_eq!(
        shutter_commands(&to_back),
        [Control::Manual(chip_60.exposure)],
        "правило 180° пересчитывает 1/60 -> 1/120"
    );
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
}

#[test]
fn a_shutter_shorter_than_every_limit_sends_nothing_there_and_back() {
    let mut screen = screen_with_human_shutter_on_front();
    // Заменяем 1/40 на 1/100: короче и 1/60, и 1/30.
    human_drags_shutter(&mut screen, 10_000_000, LensRole::Front, 30);

    let to_back = flip(&mut screen, 1_000);
    assert!(
        !has_any_exposure_command(&to_back),
        "1/100 на 60 к/с укладывается в кадр"
    );
    screen.step(camera_facts(
        LensRole::Wide,
        Control::Manual(shutter_ns(10_000_000)),
        60,
    ));
    let to_front = flip(&mut screen, 2_000);
    assert!(!has_any_exposure_command(&to_front));
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
}

#[test]
fn photo_mode_sends_nothing_on_flip_and_leaves_no_wish() {
    let mut screen = Screen::ready();
    screen.step(camera_facts(
        LensRole::Wide,
        Control::Manual(shutter_ns(HUMAN_ONE_FORTIETH_NS)),
        60,
    ));
    set_settings_4k60(&mut screen);
    assert_eq!(screen.state.mode(), CaptureMode::Photo);

    let to_front = flip(&mut screen, 1_000);
    assert!(
        !has_any_exposure_command(&to_front),
        "в PHOTO пересчёта по частоте видео нет"
    );
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
    screen.step(camera_facts(
        LensRole::Front,
        Control::Manual(shutter_ns(HUMAN_ONE_FORTIETH_NS)),
        30,
    ));
    let to_back = flip(&mut screen, 2_000);
    assert!(!has_any_exposure_command(&to_back));
}

#[test]
fn leaving_video_for_photo_forgets_the_wish() {
    let mut screen = screen_with_human_shutter_on_front();
    flip(&mut screen, 1_000);
    assert_ne!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );

    screen.step(ScreenAction::ModeSelected(CaptureMode::Photo));
    assert_eq!(
        screen.state.video.clipped_shutter_wish(),
        ClippedShutterWish::NothingClipped
    );
    // Возврат в VIDEO и переворот не воскрешает 1/40.
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFactsChanged(ready_storage(false, SpaceStatus::Ok)));
    screen.step(camera_facts(LensRole::Wide, Control::Manual(shutter_ns(CAP_60_NS)), 60));
    let to_front = flip(&mut screen, 2_000);
    assert!(!has_any_exposure_command(&to_front));
}

/// Факты камеры говорят о ПРЕЖНЕЙ частоте: на 60 к/с верхний предел в них — кадр 1/60. Смена формата на 24 к/с обязана
/// дать ровно половину нового кадра (1/48), а не обрезать её старым пределом.
#[test]
fn the_180_rule_on_a_slower_rate_is_not_cut_by_the_stale_limit_of_the_previous_rate() {
    let facts = ManualExposureFacts {
        shutter_control: Control::Manual(shutter_ns(1_000_000_000 / 120)),
        iso_control: Control::Auto,
        live_shutter: None,
        live_iso: None,
        support: ManualExposureSupport::Supported(ManualExposureRanges {
            min_shutter: shutter_ns(100_000),
            max_shutter: shutter_ns(CAP_60_NS),
            min_iso: iso(100),
            max_iso: iso(6400),
        }),
    };
    let adjustment =
        adjust_manual_shutter_on_fps_change(&facts, VideoFps::Fps24, true, ClippedShutterWish::NothingClipped);
    let commanded = adjustment.command.expect("выдержка 180° меняется вместе с частотой");
    let half_frame = shutter_presets_for_fps(VideoFps::Fps24)
        .into_iter()
        .find(|preset| preset.is_180_degree)
        .expect("пресет 180° есть на каждой частоте")
        .exposure;
    assert_eq!(commanded, half_frame);
    assert!(
        commanded > shutter_ns(CAP_60_NS),
        "1/48 длиннее прежнего предела 1/60: {commanded:?}"
    );
}
