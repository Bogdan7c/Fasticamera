//! Темп сцены в настоящем приложении без окна (RADV): на стоп-кадре приложение живёт, точный шаг подаёт ровно один
//! кадр, ни на какой скорости не срабатывают сроки и жест остаётся тем же жестом, что на настоящих часах.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;
use support::picture::{Field, read_picture, wait_moving, wait_picture};
use support::scene_app::{
    CONTROLS_MENU, SHUTTER, VIDEO_TAB, VIEWFINDER_CENTER, delivered_frames, replay_journal, send, start_scene,
    stop_quickly, tap, wheel,
};
use support::scenes::SceneSpec;
use support::{FIRST_FRAME_DEADLINE, InProcessApp, Region, count_different, gpu_turn, heic_as_jpeg, poll_until};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

/// Кадров в длинной сцене: хватает на проверку без повтора посередине даже на скорости 4×.
const LONG: u32 = 1800;
/// Дольше самых долгих сроков движка камеры (фокус 1,5 с, белое 3 с), которые стоп-кадр или темп могли бы сломать.
const LONGER_THAN_DEADLINES: Duration = Duration::from_secs(6);
/// Полоса под видоискателем: там появляется меню.
const BOTTOM_PANEL: (u32, u32) = (1900, 2412);

fn playback(app: &InProcessApp) -> Value {
    send(app, "playback")["report"].clone()
}

fn wait_playback(app: &InProcessApp, what: &str, accept: impl Fn(&Value) -> bool) -> Value {
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(50), || {
        Some(playback(app)).filter(|report| accept(report))
    })
    .unwrap_or_else(|| panic!("не дождались: {what}; {}", playback(app)))
}

/// Пометка «ПК не успевает за темпом сцены»: говорит о загрузке компьютера, а не о камере.
const PC_LAG_NOTICE: &str = "pace.lag";

/// Ключи пометок «сцена этого не исполнила / несравнимо» — по одному разу, без порядка появления. Отставание ПК не в
/// счёт: оно честно появляется под нагрузкой, и его проверяют тесты темпа в `replay-camera`.
fn notice_keys(app: &InProcessApp) -> BTreeSet<String> {
    app.command("notices")["report"]
        .as_array()
        .expect("список пометок")
        .iter()
        .map(|notice| notice["key"].as_str().expect("ключ пометки").to_owned())
        .filter(|key| key != PC_LAG_NOTICE)
        .collect()
}

/// Сколько раз журнал прогона записал начало потока камеры (новое начало — это перезапуск или смена камеры).
/// Журнал пишется пачками, поэтому сначала ждём, пока он допишется до того места, где сцена сейчас.
fn streams_begun(app: &InProcessApp) -> usize {
    let now = place(&playback(app));
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        let written = delivered_frames(app).iter().map(place).max()?;
        (written >= now).then_some(())
    })
    .unwrap_or_else(|| panic!("журнал прогона не дописался до {now:?}"));
    replay_journal(app)
        .iter()
        .filter(|line| line["kind"] == "stream_began")
        .count()
}

/// Место в сцене из состояния воспроизведения или строки кадра журнала: виток и номер кадра.
fn place(line: &Value) -> (u64, u64) {
    let number = |key: &str| line[key].as_u64().unwrap_or(0);
    let index = if line["index"].is_null() { "frame" } else { "index" };
    (number("lap"), number(index))
}

/// Число на снимке, сохранённом приложением: яркости клеток полосы.
fn saved_number(app: &InProcessApp) -> u8 {
    let path = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        heic_files(app.data_dir().join("photos")).pop()
    })
    .unwrap_or_else(|| panic!("снимок не сохранён; пометки {}", app.command("notices")));
    // Файл пишется не мгновенно: ждём, пока он разберётся целиком.
    let (rgb, width, height) = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        let file = heic_as_jpeg(&path)?;
        let mut decoder = JpegDecoder::new(ZCursor::new(&file));
        let rgb = decoder.decode().ok()?;
        let info = decoder.info()?;
        Some((rgb, usize::from(info.width), usize::from(info.height)))
    })
    .expect("снимок декодируется");
    use raw_series::scene::synthetic::NumberStrip;
    (0..NumberStrip::BITS).fold(0_u8, |number, bit| {
        let (across, down) = NumberStrip::cell_center(bit);
        // `across`, `down` — доли кадра сенсора; портретный снимок повёрнут на 90° по часовой.
        let (x, y) = if width < height {
            (1.0 - down, across)
        } else {
            (across, down)
        };
        let offset = ((y * height as f32) as usize * width + (x * width as f32) as usize) * 3;
        (number << 1) | u8::from(rgb[offset + 1] > 128)
    })
}

fn heic_files(root: PathBuf) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|found| found.eq_ignore_ascii_case("heic")) {
                found.push(path);
            }
        }
    }
    found
}

/// Стоп-кадр: кадр сцены один и тот же, а приложение живёт — зум, затвор и меню работают; «играть» продолжает со
/// следующего кадра, и за всё это время камера ни разу не перезапускалась.
#[test]
fn a_still_frame_keeps_the_application_alive_and_play_goes_on_with_the_next_frame() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("tempo-still", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    let streams = streams_begun(&app);

    send(&app, "pause");
    let still = wait_playback(&app, "стоп-кадр", |report| {
        report["state"] == "still_frame" && report["still_repeats"].as_u64() > Some(5)
    });
    let paused_at = Instant::now();
    let wide = wait_picture(&app, "стоп-кадр на экране", |picture| {
        picture.field == Field::Red && picture.number.is_some()
    });

    // Снимок — до зума: на приближенном снимке клетки номера лежат уже не на своих долях кадра.
    tap(&app, SHUTTER);
    assert_eq!(Some(saved_number(&app)), wide.number, "снят не стоп-кадр");

    wheel(&app, 3);
    let near = wait_picture(&app, "стоп-кадр приблизился", |picture| {
        picture.strip_rows * 10 > wide.strip_rows * 13
    });
    assert_eq!(near.number, wide.number, "зум сменил кадр сцены");

    let closed = app.snapshot("menu-closed.png");
    tap(&app, CONTROLS_MENU);
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        let opened = app.snapshot("menu-open.png");
        let panel = Region::band(&opened, BOTTOM_PANEL.0, BOTTOM_PANEL.1);
        (count_different(&closed, &opened, panel, 40) > 5_000).then_some(())
    })
    .expect("меню не открылось");

    std::thread::sleep(LONGER_THAN_DEADLINES.saturating_sub(paused_at.elapsed()));
    let later = playback(&app);
    assert_eq!(later["frame"], still["frame"], "стоп-кадр уехал: {later}");
    assert!(
        later["still_repeats"].as_u64() > still["still_repeats"].as_u64(),
        "{later}"
    );

    send(&app, "resume");
    let held = still["frame"].as_u64().expect("номер кадра");
    wait_playback(&app, "сцена пошла", |report| {
        report["state"] == "playing" && report["frame"].as_u64() > Some(held + 3)
    });
    let after_resume: Vec<u64> = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        let frames = delivered_frames(&app);
        let last_repeat = frames.iter().rposition(|line| !line["repeat"].is_null())?;
        let next: Vec<u64> = frames[last_repeat..]
            .iter()
            .take(3)
            .filter_map(|line| line["index"].as_u64())
            .collect();
        (next.len() == 3).then_some(next)
    })
    .expect("кадры после «играть»");
    assert_eq!(after_resume, [held, held + 1, held + 2]);
    assert_eq!(streams_begun(&app), streams, "камера перезапускалась");

    send(&app, "pause");
    stop_quickly(app);
}

/// Замороженные часы: до команды не обрабатывается ничего, `step-exact` проводит через всё приложение до приёмника
/// записи ровно один кадр, жест получает честный отказ, а не превращается в тап.
#[test]
fn an_exact_step_processes_one_frame_and_nothing_moves_between_steps() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("tempo-step", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    tap(&app, VIDEO_TAB);
    wait_moving(&app, "режим видео", Field::Red);
    tap(&app, SHUTTER);
    let received = || {
        app.session()
            .recordings
            .reports()
            .pop()
            .map_or(0, |report| report.frames.len())
    };
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(50), || {
        (received() >= 30).then_some(())
    })
    .expect("запись идёт");

    send(&app, "freeze");
    let settled = settled_count(&received);
    let frame = playback(&app)["frame"].clone();

    let (x, y) = SHUTTER;
    let refused = app.command(&format!("tap {x} {y}"));
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|text| text.contains("часы приложения стоят")),
        "{refused}"
    );
    assert_eq!(settled_count(&received), settled, "на стоящих часах прошли кадры");

    let shown = |name: &str| read_picture(&app.snapshot(name)).number.expect("номер кадра на экране");
    let mut before_number = shown("frozen.png");
    for step in 1..=3 {
        send(&app, "step-exact");
        poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(20), || {
            (received() >= settled + step).then_some(())
        })
        .unwrap_or_else(|| panic!("шаг {step} не дошёл до приёмника: {}", received()));
        assert_eq!(settled_count(&received), settled + step, "шаг {step} дал не один кадр");
        let after = playback(&app);
        assert_eq!(
            after["frame"].as_u64(),
            frame.as_u64().map(|held| held + step as u64),
            "{after}"
        );
        let number = shown("step.png");
        assert_eq!(number, before_number.wrapping_add(1), "на экране не следующий кадр");
        before_number = number;
    }
    stop_quickly(app);
}

/// Точный шаг со стоп-кадра в фото: видоискатель забирает кадры по такту, а такт на замороженных часах не двигает
/// время, — шаг всё равно доводит до экрана ровно следующий кадр, и сцена между шагами стоит.
#[test]
fn an_exact_step_from_a_still_photo_frame_shows_the_next_frame() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("tempo-photo-step", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    send(&app, "pause");
    let still = wait_playback(&app, "стоп-кадр", |report| {
        report["state"] == "still_frame" && report["still_repeats"].as_u64() > Some(5)
    });
    let held = still["frame"].as_u64().expect("номер кадра");
    let shown = |name: &str| read_picture(&app.snapshot(name)).number.expect("номер кадра на экране");
    let first = shown("photo-still.png");

    for step in 1..=3_u8 {
        send(&app, "step-exact");
        let due = held + u64::from(step);
        wait_playback(&app, "точный шаг", |report| {
            report["frame"].as_u64() == Some(due)
        });
        poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(20), || {
            (shown("photo-step.png") == first.wrapping_add(step)).then_some(())
        })
        .unwrap_or_else(|| panic!("шаг {step}: на экране не следующий кадр"));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(playback(&app)["frame"].as_u64(), Some(due), "сцена ушла без команды");
    }
    stop_quickly(app);
}

/// Число, переставшее меняться: кадры, бывшие в пути, дошли.
fn settled_count(count: &dyn Fn() -> usize) -> usize {
    const QUIET: Duration = Duration::from_millis(500);
    let mut last = count();
    let mut since = Instant::now();
    let started = Instant::now();
    while since.elapsed() < QUIET {
        assert!(
            started.elapsed() < FIRST_FRAME_DEADLINE,
            "счётчик не успокоился: {last}"
        );
        std::thread::sleep(Duration::from_millis(20));
        let now = count();
        if now != last {
            last = now;
            since = Instant::now();
        }
    }
    last
}

/// Темп меняется на ходу: жесты длятся по часам приложения (на 0,25× вчетверо дольше по настоящему времени, на 4×
/// вчетверо короче), тап остаётся тапом, и ни на медленном, ни на предельном темпе камера не перезапускается.
#[test]
fn tempo_changes_keep_gestures_and_fire_no_camera_deadlines() {
    let _turn = gpu_turn();
    let Some(app) = start_scene("tempo-speed", SceneSpec::plain(LONG)) else {
        return;
    };
    wait_moving(&app, "сцена идёт", Field::Red);
    let streams = streams_begun(&app);
    let (x, y) = VIEWFINDER_CENTER;
    let timed_press = |hold_ms: u32| {
        let started = Instant::now();
        send(&app, &format!("press {x} {y} {hold_ms}"));
        started.elapsed()
    };

    // Образец: какие пометки оставляет тот же жест в темпе жизни. Сработавший на другом темпе срок дал бы новую.
    timed_press(400);
    std::thread::sleep(LONGER_THAN_DEADLINES);
    let expected_notices = notice_keys(&app);

    send(&app, "speed 0.25");
    let slow = timed_press(400);
    assert!(
        slow >= Duration::from_millis(1_500),
        "на 0,25× удержание 400 мс заняло {slow:?}"
    );
    std::thread::sleep(LONGER_THAN_DEADLINES);
    wait_moving(&app, "медленная сцена жива", Field::Red);

    send(&app, "speed 4");
    let fast = timed_press(2_000);
    assert!(
        fast < Duration::from_millis(1_500),
        "на 4× удержание 2 с заняло {fast:?}"
    );

    send(&app, "speed max");
    let unlimited = wait_playback(&app, "предельный темп", |report| report["pace"] == "max");
    let lap_frame =
        |report: &Value| report["lap"].as_u64().unwrap_or(0) * u64::from(LONG) + report["frame"].as_u64().unwrap_or(0);
    let from = lap_frame(&unlimited);
    wait_playback(&app, "кадры идут на пределе", |report| {
        lap_frame(report) > from + 120
    });
    assert_eq!(streams_begun(&app), streams, "камера перезапускалась");
    assert_eq!(
        notice_keys(&app),
        expected_notices,
        "другой темп оставил другие пометки"
    );

    let refused = app.command("speed 100");
    assert_eq!(refused["ok"], false, "{refused}");

    // Тап на предельном темпе — всё ещё тап: открывается режим видео, а не случается долгое нажатие.
    tap(&app, VIDEO_TAB);
    tap(&app, SHUTTER);
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(50), || {
        app.session()
            .recordings
            .reports()
            .pop()
            .filter(|report| report.frames.len() > 60)
    })
    .unwrap_or_else(|| panic!("запись на пределе не пошла: {}", app.command("notices")));
    stop_quickly(app);
}
