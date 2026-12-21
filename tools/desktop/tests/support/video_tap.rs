//! Сценарий «нажатие на метку VIDEO переводит экран фото в режим видео» — общий для проверок без окна и в окне.
//!
//! Проверяется результат на картинке, а не вызов: после нажатия в поле у капсулы режимов появляются кнопки
//! видео, жёлтая подсветка встаёт на метку VIDEO, а маска жёлтых пикселей капсулы заметно меняется.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "помощники подключаются разными файлами проверок по частям; в проверках падение — способ сообщить о провале"
)]

use std::time::Duration;

use fasticamera_desktop::png_io::DecodedPng;

use super::{Region, count_brighter_than, count_different, count_yellow, count_yellow_mask_mismatch, poll_until};

/// Полоса капсулы режимов (VIDEO · PHOTO · CALIBRATION) на экране фото.
pub const MODE_CAPSULE_TOP: u32 = 2200;
pub const MODE_CAPSULE_BOTTOM: u32 = 2330;
/// Метка VIDEO в капсуле режимов фото-экрана: сюда нажимает проверка.
pub const VIDEO_LABEL: (u32, u32) = (339, 2268);
/// Поле, где у режима «видео» появляются кнопки «4K · 60» и PiP (на экране фото его нет: индикатор RAW начинается правее).
const VIDEO_ONLY_CONTROLS: Region = Region {
    x0: 20,
    x1: 440,
    y0: 270,
    y1: 370,
};
/// Допуск различия каналов при сравнении кадров (сглаживание текста может дрожать на единицы).
const CHANNEL_TOLERANCE: u8 = 16;
/// Сколько ждём, пока интерфейс доедет до нового состояния после нажатия.
const SETTLE_DEADLINE: Duration = Duration::from_secs(20);

/// До нажатия на экране фото в поле кнопок видео пусто.
pub fn assert_video_controls_absent(photo_screen: &DecodedPng) {
    assert_eq!(
        count_brighter_than(photo_screen, VIDEO_ONLY_CONTROLS, 60),
        0,
        "в поле кнопок видео уже что-то есть"
    );
}

/// После нажатия на VIDEO экран доезжает до режима видео (ждём со сроком: интерфейс едет несколько кадров), и
/// он отличается от экрана фото `before` там, где должен. `snapshot` снимает экран заново на каждый опрос.
pub fn assert_video_mode_reached(before: &DecodedPng, mut snapshot: impl FnMut() -> DecodedPng) {
    // Жёлтая подсветка режима встаёт на метку VIDEO в центре капсулы (она заняла место PHOTO).
    let center_label = Region {
        x0: 440,
        x1: 640,
        y0: MODE_CAPSULE_TOP,
        y1: MODE_CAPSULE_BOTTOM,
    };
    let after = poll_until(SETTLE_DEADLINE, Duration::from_millis(100), || {
        let image = snapshot();
        let controls_shown = count_brighter_than(&image, VIDEO_ONLY_CONTROLS, 120) > 200;
        let label_highlighted = count_yellow(&image, center_label) > 200;
        (controls_shown && label_highlighted).then_some(image)
    })
    .expect("после нажатия на VIDEO экран не перешёл в режим видео");
    let band = Region::band(&after, MODE_CAPSULE_TOP, MODE_CAPSULE_BOTTOM);
    // Капсула режимов изменилась (метки сдвинулись, подсветка перешла)…
    let changed = count_different(before, &after, band, CHANNEL_TOLERANCE);
    assert!(changed > 500, "полоса капсулы почти не изменилась: {changed} пикселей");
    // …а жёлтая подсветка теперь на метке VIDEO: буквы V-I-D-E-O вместо P-H-O-T-O, поэтому маска жёлтых пикселей
    // заметно другая, хотя место подсветки то же.
    let mismatch = count_yellow_mask_mismatch(before, &after, band);
    assert!(mismatch > 300, "маска жёлтых пикселей не изменилась: {mismatch}");
}
