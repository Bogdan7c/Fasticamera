//! Сцена в настоящем приложении целиком (RADV): то, что видно на экране и лежит в файлах после действий мышью.
//!
//! Живая сцена не успокаивается, поэтому снимки читаются узором ([`support::picture`]): цвет поля называет камеру,
//! полоса — номер кадра сцены, её длина — приближение.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use camera_contract::frame_passport::FrameSequence;
use desktop_platform::app::display::HeadlessWindow;
use fasticamera_desktop::png_io::DecodedPng;
use raw_series::manifest::InterruptionCause;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{
    NumberStrip, SyntheticAct, SyntheticAppearance, SyntheticColor, SyntheticPicture, SyntheticTint,
};
use support::picture::{Field, VIEWFINDER, count_field, field_of, read_picture, wait_moving, wait_picture};
use support::scene_app::{
    CALIBRATION_TAB, DUAL_CAM_BUTTON, PHOTO_TAB_FROM_VIDEO, RAW_TOGGLE, SHUTTER, SceneLaunch, VIDEO_TAB, notice,
    replay_journal, send, start_scene, start_scene_with, tap, wheel,
};
use support::scenes::{LAYOUT, SceneSpec, write_scene_from};
use support::{FIRST_FRAME_DEADLINE, InProcessApp, Region, gpu_turn, heic_as_jpeg, pixel, poll_until};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

/// Кадров в длинной сцене: хватает на любую проверку без повтора посередине.
const LONG: u32 = 1200;
/// Номер первого кадра основной камеры синтетической сцены.
const FIRST_SEQUENCE: u64 = 100;
/// Сколько пикселей одного цвета заведомо больше кнопок и подписей: видна картинка камеры.
const PICTURE_PIXELS: usize = 20_000;
/// Срок ухода поверхности.
const SURFACE_DEADLINE: Duration = Duration::from_secs(10);

fn viewfinder() -> Region {
    Region {
        x0: 0,
        x1: 1080,
        y0: VIEWFINDER.0,
        y1: VIEWFINDER.1,
    }
}

/// Файлы снимков приложения с расширением `extension` (регистр не важен).
fn photos(app: &InProcessApp, extension: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![app.data_dir().join("photos")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path
                .extension()
                .is_some_and(|found| found.eq_ignore_ascii_case(extension))
            {
                found.push(path);
            }
        }
    }
    found
}

fn wait_photo(app: &InProcessApp, extension: &str) -> Vec<u8> {
    let path = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        photos(app, extension).pop()
    })
    .unwrap_or_else(|| panic!("снимка .{extension} нет; пометки {}", app.command("notices")));
    std::fs::read(path).expect("снимок читается")
}

/// Снимок `.heic`, раскодированный в JPEG.
fn wait_heic(app: &InProcessApp) -> Vec<u8> {
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        heic_as_jpeg(&photos(app, "heic").pop()?)
    })
    .unwrap_or_else(|| panic!("снимка .heic нет; пометки {}", app.command("notices")))
}

/// Отсчёты сырого кадра DNG: простой TIFF, первая картинка — полосы по 16 бит.
fn dng_samples(file: &[u8]) -> Vec<u16> {
    assert_eq!(&file[..4], b"II*\0", "TIFF с младшего байта");
    let short = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
    let long = |at: usize| u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]) as usize;
    let directory = long(4);
    let values = |wanted: u16| -> Vec<usize> {
        let entry = (0..usize::from(short(directory)))
            .map(|index| directory + 2 + index * 12)
            .find(|&entry| short(entry) == wanted)
            .unwrap_or_else(|| panic!("в DNG нет тега {wanted}"));
        let (count, width) = (long(entry + 4), if short(entry + 2) == 3 { 2 } else { 4 });
        let start = if count * width <= 4 { entry + 8 } else { long(entry + 8) };
        (0..count)
            .map(|index| {
                let at = start + index * width;
                if width == 2 { usize::from(short(at)) } else { long(at) }
            })
            .collect()
    };
    values(273)
        .into_iter()
        .zip(values(279))
        .flat_map(|(offset, length)| file[offset..offset + length].chunks_exact(2))
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

/// Отсчёты кадра сцены: RAW10 — четыре старших байта и общий байт младших битов.
fn scene_samples(sequence: u64) -> Vec<u16> {
    SyntheticAppearance::RECOGNIZABLE
        .frame_bytes(LAYOUT, SceneStream::Main, "2", FrameSequence(sequence))
        .chunks_exact(5)
        .flat_map(|group| (0..4).map(move |i| (u16::from(group[i]) << 2) | u16::from((group[4] >> (2 * i)) & 3)))
        .collect()
}

/// Цвет поля и номер кадра на JPEG: пиксели сенсора или повёрнутые на 90° по часовой.
fn jpeg_picture(file: &[u8]) -> (Field, u8, (usize, usize)) {
    let mut decoder = JpegDecoder::new(ZCursor::new(file));
    let rgb = decoder.decode().expect("JPEG декодируется");
    let info = decoder.info().expect("размеры");
    let (width, height) = (usize::from(info.width), usize::from(info.height));
    // `across`, `down` — доли кадра сенсора.
    let at = |across: f32, down: f32| {
        let (x, y) = if width < height {
            (1.0 - down, across)
        } else {
            (across, down)
        };
        let offset = ((y * height as f32) as usize * width + (x * width as f32) as usize) * 3;
        [rgb[offset], rgb[offset + 1], rgb[offset + 2], 255]
    };
    let number = (0..NumberStrip::BITS).fold(0_u8, |number, bit| {
        let (across, down) = NumberStrip::cell_center(bit);
        (number << 1) | u8::from(at(across, down)[1] > 128)
    });
    (field_of(at(0.5, 0.15)), number, (width, height))
}

/// Нажатие на затвор даёт HEIC и DNG из кадра сцены: DNG — отсчёт в отсчёт один из её кадров, HEIC — тот же кадр.
#[test]
fn a_mouse_shutter_press_saves_the_scene_frame_as_heic_and_dng() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("photo", SceneSpec::plain(200)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    tap(&app, RAW_TOGGLE);
    tap(&app, SHUTTER);

    let dng = dng_samples(&wait_photo(&app, "dng"));
    let jpeg = wait_heic(&app);

    let sequence = (FIRST_SEQUENCE..FIRST_SEQUENCE + 200)
        .find(|&sequence| scene_samples(sequence) == dng)
        .expect("DNG не равен ни одному кадру сцены");
    let (field, number, size) = jpeg_picture(&jpeg);
    assert_eq!(field, Field::Red, "{size:?}");
    assert_eq!(
        u64::from(number),
        sequence & 0xFF,
        "HEIC и DNG из разных кадров: {size:?}"
    );
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Щипок колесом: намерение доходит до приложения, картинка приближается и подпись коэффициента меняется.
#[test]
fn a_wheel_pinch_magnifies_the_scene_and_the_factor_on_screen() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("zoom", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    let wide = read_picture(&app.snapshot("wide.png"));
    let label = |image: &DecodedPng| -> Vec<[u8; 4]> {
        (1788..1828)
            .flat_map(|y| (505..575).map(move |x| (x, y)))
            .map(|(x, y)| pixel(image, x, y))
            // Только яркие жёлтые буквы: кружок полупрозрачен, и сквозь него видна живая картинка.
            .map(|[r, g, b, a]| {
                if r > 200 && g > 150 && b < 80 {
                    [r, g, b, a]
                } else {
                    [0; 4]
                }
            })
            .collect()
    };
    let wide_label = label(&app.snapshot("wide.png"));

    wheel(&app, 3);

    let near = wait_picture(&app, "картинка приблизилась", |picture| {
        picture.field == Field::Red && picture.strip_rows * 10 > wide.strip_rows * 13
    });
    assert!(near.number.is_some(), "{near:?}");
    let near_label = label(&app.snapshot("near.png"));
    assert!(
        wide_label
            .iter()
            .zip(&near_label)
            .filter(|(a, b)| (a[3] == 0) != (b[3] == 0))
            .count()
            > 50,
        "подпись коэффициента не изменилась"
    );
    wait_moving(&app, "приближенная картинка живая", Field::Red);
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Смена объектива, записанная в сцене: тем же местом начинается новый поток, и на экране картинка другой камеры.
/// Камеру приложения сцена не меняет — об этом говорит пометка.
#[test]
fn a_recorded_lens_switch_shows_the_other_camera_in_the_middle_of_the_scene() {
    let _turn = gpu_turn();
    let spec = SceneSpec::acts(vec![
        SyntheticAct::Frames(150),
        SyntheticAct::SwitchCamera {
            camera: "3",
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        },
        SyntheticAct::Frames(150),
    ]);
    let Some(app) = start_scene("switch", spec) else {
        return;
    };
    let before = wait_moving(&app, "первая камера", Field::Red);
    let after = wait_moving(&app, "камера после смены", Field::Green);
    assert_ne!(before.number, after.number);
    assert!(
        replay_journal(&app)
            .iter()
            .any(|line| line["kind"] == "stream_began" && line["cause"] == "scene_segment"),
        "смена объектива не стала новым потоком"
    );
    let mark = notice(&app, "scene.camera").expect("нет пометки о чужой камере");
    assert!(mark.contains("камеру 3"), "{mark}");
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Камера без записи не открывается: колесо на неё откатывается, на экране та же картинка.
#[test]
fn a_camera_without_a_recording_rolls_back_to_the_picture_on_screen() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("rollback", SceneSpec::plain(LONG)) else {
        return;
    };
    let before = wait_moving(&app, "сцена идёт", Field::Red);

    wheel(&app, -6);

    assert!(
        poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || notice(
            &app, "camera.3"
        ))
        .is_some(),
        "нет пометки о камере без записи"
    );
    let after = wait_moving(&app, "картинка после отката", Field::Red);
    assert!(
        after.strip_rows.abs_diff(before.strip_rows) < before.strip_rows / 20,
        "зум не вернулся: {before:?} → {after:?}"
    );
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Камере без своей записи подложена чужая сцена: колесо переключает на неё, и видна её картинка.
#[test]
fn a_substituted_camera_shows_the_picture_of_its_scene() {
    let _turn = gpu_turn();
    let launch = SceneLaunch {
        device_file: Some(r#"{"scene":"main","cameras":{"3":{"scene":"other","camera":"2"}}}"#),
        ..SceneLaunch::default()
    };
    let other = |root: &Path| {
        let mut spec = SceneSpec::plain(LONG);
        spec.appearance.picture = SyntheticPicture::Numbered(SyntheticTint::Fixed(SyntheticColor::BLUE));
        write_scene_from(&root.join("other"), "other", spec);
    };
    let Some(app) = start_scene_with("substitute", SceneSpec::plain(LONG), launch, other) else {
        return;
    };
    wait_moving(&app, "основная сцена", Field::Red);

    wheel(&app, -6);
    wait_moving(&app, "подложенная сцена", Field::Blue);
    assert_eq!(notice(&app, "camera.3"), None);

    wheel(&app, 10);
    wait_moving(&app, "снова основная", Field::Red);
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Dual-Cam: на экране разом картинки обеих записанных камер.
#[test]
fn dual_cam_shows_both_recorded_cameras_at_once() {
    let _turn = gpu_turn();
    let spec = SceneSpec::acts(vec![SyntheticAct::OpenSecondary, SyntheticAct::Frames(LONG)]);
    let Some(app) = start_scene("dual", spec) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    tap(&app, VIDEO_TAB);
    wait_moving(&app, "видео", Field::Red);

    tap(&app, DUAL_CAM_BUTTON);

    let both = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
        let image = app.snapshot("dual.png");
        let red = count_field(&image, viewfinder(), Field::Red);
        let blue = count_field(&image, viewfinder(), Field::Blue);
        (red > PICTURE_PIXELS && blue > PICTURE_PIXELS).then_some(())
    });
    assert!(
        both.is_some(),
        "второй камеры на экране нет; пометки {}",
        app.command("notices")
    );
    assert_eq!(notice(&app, "camera.1"), None);
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// PHOTO → VIDEO → PHOTO → калибровка: картинка остаётся живой в каждом режиме.
#[test]
fn switching_modes_keeps_the_scene_live() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("modes", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "фото", Field::Red);
    let photo = wait_controls_at_rest(&app, "кнопки фото", |_| true);

    // Режим сменился, когда сменились и встали вкладки: сама картинка камеры в нём та же.
    tap(&app, VIDEO_TAB);
    wait_controls_at_rest(&app, "кнопки видео", |now| controls_differ(now, &photo));
    wait_moving(&app, "видео", Field::Red);

    // Калибровку жмём только по вставшим вкладкам: по едущим нажатие попадает мимо.
    tap(&app, PHOTO_TAB_FROM_VIDEO);
    wait_controls_at_rest(&app, "снова кнопки фото", |now| {
        !controls_differ(now, &photo)
    });
    wait_moving(&app, "снова фото", Field::Red);

    tap(&app, CALIBRATION_TAB);
    let calibration = wait_controls_at_rest(&app, "калибровка", calibration_is_open);
    // Полный номер под панелью не прочесть: сцена идёт, если в открытой части полосы клетки сменились дважды.
    // Одной смены мало: её даёт и само раскрытие видоискателя на весь экран.
    let mut cells = open_strip_cells(&calibration);
    let mut changes = 0;
    let moved = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        let now = app.snapshot("calibration-moving.png");
        let seen = open_strip_cells(&now);
        changes += usize::from(seen != cells);
        cells = seen;
        (changes >= 2 && calibration_is_open(&now)).then_some(())
    });
    assert!(moved.is_some(), "в калибровке картинка сцены стоит");
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Строки снимка с вкладками режимов. Выше них в калибровке живёт гистограмма: она меняется вместе со сценой.
const TAB_ROWS: std::ops::Range<u32> = 2150..2412;
/// Сколько пикселей в строках вкладок меняется при смене режима; меньше — те же кнопки.
const CONTROLS_CHANGED_PIXELS: usize = 1_000;
/// Место левой панели калибровки: в остальных режимах здесь чистое поле камеры.
const CALIBRATION_PANEL_POINT: (u32, u32) = (150, 900);
/// Поле камеры справа от панели калибровки: его не закрывает ни один режим.
const OPEN_FIELD_POINT: (u32, u32) = (900, 900);
/// Часть полосы номера правее панели калибровки и выше гистограммы: столбец и строки снимка.
const OPEN_STRIP: (u32, std::ops::Range<u32>) = (610, 560..1190);

/// Отличаются ли кнопки в строках вкладок.
fn controls_differ(one: &DecodedPng, other: &DecodedPng) -> bool {
    TAB_ROWS
        .flat_map(|y| (0..1080).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(one, x, y) != pixel(other, x, y))
        .count()
        > CONTROLS_CHANGED_PIXELS
}

/// Панель калибровки на экране, а рядом с ней видно поле камеры сцены.
fn calibration_is_open(image: &DecodedPng) -> bool {
    let field_at = |(x, y): (u32, u32)| field_of(pixel(image, x, y));
    field_at(OPEN_FIELD_POINT) == Field::Red && field_at(CALIBRATION_PANEL_POINT) != Field::Red
}

/// Светлые и тёмные клетки открытой части полосы номера, сверху вниз.
fn open_strip_cells(image: &DecodedPng) -> Vec<bool> {
    let (column, rows) = OPEN_STRIP;
    rows.step_by(90).map(|y| pixel(image, column, y)[1] > 127).collect()
}

/// Ждёт, пока кнопки в строках вкладок встанут (два снимка подряд одинаковы) и подойдут под `accept`.
fn wait_controls_at_rest(app: &InProcessApp, what: &str, accept: impl Fn(&DecodedPng) -> bool) -> DecodedPng {
    let mut previous = app.snapshot("controls.png");
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(150), || {
        let now = app.snapshot("controls.png");
        let at_rest = !controls_differ(&now, &previous);
        previous = now;
        (at_rest && accept(&previous)).then(|| previous.clone())
    })
    .unwrap_or_else(|| panic!("не дождались: {what}"))
}

/// Уход в фон и возврат во время игры: экран оживает той же сценой, кадры идут дальше.
#[test]
fn the_scene_comes_back_after_the_application_was_in_background() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("background", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);

    let control = std::sync::Arc::clone(&app.session().control);
    control.withdraw_screen(SURFACE_DEADLINE).expect("экран убран");
    let away = poll_until(SURFACE_DEADLINE, Duration::from_millis(100), || {
        let report = send(&app, "playback")["report"].clone();
        (report["state"] == "stopped_by_application").then(|| report["frame"].as_u64())
    })
    .expect("в фоне воспроизведение не остановилось");
    control
        .show_screen(Box::new(HeadlessWindow))
        .expect("экран показан снова");

    wait_moving(&app, "после возврата", Field::Red);
    let back = send(&app, "playback")["report"].clone();
    assert_eq!(back["state"], "playing");
    assert!(back["frame"].as_u64() > away, "сцена не продолжилась: {back}");
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Три витка: каждый играется с начала и без замирания, кадры каждого доходят все, поток не восстанавливается.
#[test]
fn three_laps_play_the_same_way_in_the_application() {
    let _turn = gpu_turn();
    const FRAMES: u32 = 120;
    let Some(app) = start_scene("laps", SceneSpec::plain(FRAMES)) else {
        return;
    };
    for lap in [2, 3] {
        // Первая половина витка: на экране кадр из первой половины сцены, а не застывший последний прошлого.
        let early = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(20), || {
            let report = send(&app, "playback")["report"].clone();
            if report["lap"].as_u64() != Some(lap) || !(20..60).contains(&report["frame"].as_u64().unwrap_or(0)) {
                return None;
            }
            read_picture(&app.snapshot("lap.png")).number
        })
        .expect("виток не начался");
        assert!(
            u64::from(early) < FIRST_SEQUENCE + u64::from(FRAMES) / 2,
            "виток {lap}: на экране кадр {early} из конца прошлого витка"
        );
    }
    // Журнал пишется с задержкой: третий виток дописан, когда в нём есть кадры четвёртого.
    let journal = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
        let journal = replay_journal(&app);
        journal
            .iter()
            .any(|line| line["kind"] == "frame" && line["lap"].as_u64() > Some(3))
            .then_some(journal)
    })
    .expect("третий виток не кончился");
    for lap in [2, 3] {
        let indexes: Vec<u64> = journal
            .iter()
            .filter(|line| line["kind"] == "frame" && line["lap"] == lap && line["outcome"] == "delivered")
            .filter_map(|line| line["index"].as_u64())
            .collect();
        assert_eq!(indexes, (0..u64::from(FRAMES)).collect::<Vec<_>>(), "виток {lap}");
    }
    assert!(
        journal
            .iter()
            .filter(|line| line["kind"] == "stream_began")
            .all(|line| line["cause"] == "configured" || line["cause"] == "restarted"),
        "поток восстанавливали"
    );
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Пометка разгона видна, пока память набирается, и уходит на записанной границе.
#[test]
fn the_warm_up_mark_leaves_at_the_recorded_boundary() {
    let _turn = gpu_turn();
    let spec = SceneSpec::acts(vec![
        SyntheticAct::Frames(360),
        SyntheticAct::EndWarmUp,
        SyntheticAct::Frames(LONG),
    ]);
    let Some(app) = start_scene("warmup", spec) else {
        return;
    };
    let warming = notice(&app, "warm_up").expect("в разгоне пометки нет");
    assert!(warming.contains("разгон"), "{warming}");

    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
        notice(&app, "warm_up").is_none().then_some(())
    })
    .expect("пометка разгона не ушла");

    let report = send(&app, "playback")["report"].clone();
    assert_eq!(report["warm_up"], "passed", "{report}");
    assert!(report["frame"].as_u64() >= Some(359), "{report}");
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Дымовой сценарий видоискателя на виртуальном устройстве: все требования продукта к потоку, кадрам и белой
/// выполнены; не выполнены ровно два физически телефонных — вспомогательный поток 3A и задержка «сенсор → экран».
/// Пороги сценария не ослаблены.
#[test]
fn the_viewfinder_scenario_fails_only_on_what_exists_on_a_phone_alone() {
    let _turn = gpu_turn();
    let launch = SceneLaunch {
        config: Some(serde_json::json!({"camera": {"scenarios": {"viewfinder": {"smoke": {"measure_ms": 8000}}}}})),
        ..SceneLaunch::default()
    };
    let Some(app) = start_scene_with("scenario", SceneSpec::plain(LONG), launch, |_| {}) else {
        return;
    };

    let result = send(&app, "scenario viewfinder")["report"]["result"].clone();

    let violations: Vec<&str> = result["error"]
        .as_str()
        .map_or_else(Vec::new, |error| error.split("; ").collect());
    let phone_only = ["вспомогательный поток 3A", "задержка «сенсор → экран»"];
    assert_eq!(violations.len(), phone_only.len(), "{result}");
    for (violation, expected) in violations.iter().zip(phone_only) {
        assert!(violation.starts_with(expected), "{violation}");
    }
    let report = &result["report"];
    assert!(report["frames_processed"].as_u64() > Some(400), "{report}");
    assert_eq!(report["white_balance"]["origin"], "phone", "{report}");
    assert_eq!(app.stop(), Vec::<String>::new());
}
