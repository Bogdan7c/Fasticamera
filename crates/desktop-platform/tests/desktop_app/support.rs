//! Запуск настольной сборки без окна для тестов: временная папка данных, конфиг и профиль экрана из репозитория.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use camera_source::CameraSource;

use desktop_platform::app::control::DesktopControl;
use desktop_platform::app::display::{DesktopSurfaceKind, HeadlessWindow};
use desktop_platform::app::launch::{DesktopApp, DesktopLaunchOptions, launch_desktop_app};
use desktop_platform::input::pointer::{ButtonState, PointerInput};
use desktop_platform::recorder::FreeSpace;
use desktop_platform::storage::DataRoot;
use desktop_platform::vsync::RefreshRate;
use desktop_platform::window_fit::{CursorMapping, CursorPlacement};
use gpu_vulkan::swapchain::ScreenImage;
use shell_contract::touch::SurfacePoint;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
/// Куда класть PPM снимков для глаз (вне репозитория), если переменная задана.
const PREVIEW_ENV: &str = "FASTICAMERA_DESKTOP_PREVIEW_DIR";
/// Монитор владельца — 60 Гц.
const MONITOR_MILLIHERTZ: u32 = 60_000;
/// Срок снимка: первый кадр нового приложения ждёт компиляции пайплайнов на общей видеокарте ПК.
pub const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(60);
/// Срок остановки приложения.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
/// Срок ухода поверхности.
pub const WITHDRAW_TIMEOUT: Duration = Duration::from_secs(10);

/// Приложения теста идут по одному: каждое держит рендер и контексты GPU, а видеокарта общая.
static GPU_TURN: Mutex<()> = Mutex::new(());

/// Временная папка данных настольной сборки (удаляется вместе со значением).
pub struct DataDir {
    path: PathBuf,
}

impl DataDir {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "fasticamera-desktop-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("временная папка данных");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        // Уборка за тестом; не удалась — не повод ронять тест, но и не молчим.
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            eprintln!("папка теста {} не удалена: {error}", self.path.display());
        }
    }
}

fn repo_file(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(relative)
}

/// Очередь к видеокарте на время теста.
pub fn gpu_turn() -> MutexGuard<'static, ()> {
    GPU_TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Запускает настольную сборку без окна над папкой данных `data`, без источника кадров.
pub fn launch_headless(data: &DataDir) -> DesktopApp {
    launch_headless_with(data, None)
}

/// Запускает настольную сборку без окна с источником кадров (подставным или проигрывателем сцены).
pub fn launch_headless_with(data: &DataDir, source: Option<Arc<dyn CameraSource>>) -> DesktopApp {
    launch_desktop_app(&headless_options(data, source)).expect("настольная сборка запускается")
}

/// С чем запускается настольная сборка тестов: без окна, конфиг и профиль экрана из репозитория.
pub fn headless_options(data: &DataDir, source: Option<Arc<dyn CameraSource>>) -> DesktopLaunchOptions {
    DesktopLaunchOptions {
        data_root: DataRoot::Explicit(data.path().to_path_buf()),
        config_path: repo_file("crates/desktop-platform/config/desktop.json"),
        screen_profile_path: repo_file("device-profiles/oneplus-cph2447/screen.json"),
        surface: DesktopSurfaceKind::Headless,
        refresh_rate: RefreshRate::from_millihertz(MONITOR_MILLIHERTZ).expect("частота монитора"),
        source,
        frame_sums: None,
        phone_tempo: None,
        color_report: Default::default(),
        free_space: FreeSpace::OfTheDisk,
        recorder: desktop_platform::recorder::DesktopRecorderConfig::from_json(include_str!(
            "../../config/recorder.json"
        ))
        .expect("настройки кодера из репозитория"),
    }
}

/// Запускает и показывает экран без окна; `None` — GPU нет и пропуск разрешён осознанно.
pub fn launch_and_show(data: &DataDir) -> Option<DesktopApp> {
    show(launch_headless(data))
}

/// [`launch_and_show`] с источником кадров.
pub fn launch_and_show_with(data: &DataDir, source: Arc<dyn CameraSource>) -> Option<DesktopApp> {
    show(launch_headless_with(data, Some(source)))
}

/// Показывает экран запущенного приложения и ждёт первый снимок.
fn show(app: DesktopApp) -> Option<DesktopApp> {
    app.control
        .show_screen(Box::new(HeadlessWindow))
        .expect("экран показан");
    // Первый снимок доказывает, что рендер поднялся и кадры идут; без GPU — честный пропуск или провал.
    match app.control.snapshot(SNAPSHOT_TIMEOUT) {
        Ok(_) => Some(app),
        Err(error) => {
            let failure = app.gpu_failure();
            if failure.is_some() && std::env::var(SKIP_ENV).as_deref() == Ok("1") {
                eprintln!("ПРОПУСК: GPU недоступен: {failure:?} ({SKIP_ENV}=1)");
                return None;
            }
            panic!("первый снимок не получен: {error}; GPU: {failure:?}");
        }
    }
}

/// Убирает экран и останавливает приложение; любой сбой — провал теста.
pub fn stop(app: DesktopApp) {
    if app.control.is_screen_shown() {
        app.control.withdraw_screen(WITHDRAW_TIMEOUT).expect("экран убран");
    }
    app.shut_down(SHUTDOWN_TIMEOUT).expect("приложение остановлено");
}

/// Пишет снимок PPM для глаз, если задан `FASTICAMERA_DESKTOP_PREVIEW_DIR`.
pub fn save_preview(name: &str, image: &ScreenImage) {
    let Ok(directory) = std::env::var(PREVIEW_ENV) else {
        return;
    };
    std::fs::create_dir_all(&directory).expect("папка превью");
    let mut bytes = format!("P6\n{} {}\n255\n", image.width, image.height).into_bytes();
    for pixel in image.rgba8.chunks_exact(4) {
        bytes.extend_from_slice(&pixel[..3]);
    }
    std::fs::write(Path::new(&directory).join(format!("{name}.ppm")), bytes).expect("запись превью");
}

/// RGB пикселя `(x, y)` снимка.
pub fn pixel(image: &ScreenImage, x: u32, y: u32) -> [u8; 3] {
    let offset = ((y * image.width + x) * 4) as usize;
    [image.rgba8[offset], image.rgba8[offset + 1], image.rgba8[offset + 2]]
}

/// Точки экрана телефона 1080×2412 (профиль владельца), снятые со снимков настольной сборки в состоянии
/// «Camera unavailable». Раскладка привязана к низу экрана (`camera-screen/src/layout.rs`).
pub mod points {
    /// Метка «VIDEO» в капсуле режимов фото-экрана.
    pub const MODE_VIDEO: (f32, f32) = (339.0, 2268.0);
    /// Кнопка меню (три точки) справа от затвора.
    pub const CONTROLS_MENU: (f32, f32) = (939.0, 2031.0);
    /// Пункт SETTINGS в меню фото-режима.
    pub const MENU_SETTINGS: (f32, f32) = (540.0, 2065.0);
    /// Переключатель «Mirror front camera» на главной странице настроек.
    pub const MIRROR_FRONT_TOGGLE: (f32, f32) = (937.0, 652.0);
    /// Центр видоискателя (щипок).
    pub const VIEWFINDER_CENTER: (f32, f32) = (540.0, 1200.0);
}

/// Пружины и появления экрана доезжают до покоя меньше чем за секунду (`SETTLE_MS` эталонов — 1,2 с).
pub const SETTLE: Duration = Duration::from_millis(1300);
/// Пауза между двумя снимками проверки покоя: больше нескольких кадров экрана, чтобы идущая анимация успела сдвинуться.
const REST_PROBE_GAP: Duration = Duration::from_millis(120);
/// Сколько ждать покоя экрана: анимации доезжают за секунду, но под нагрузкой (CI грузит видеокарту соседями) кадры
/// идут реже, и время экрана течёт по кадрам, а не по часам теста.
const REST_DEADLINE: Duration = Duration::from_secs(30);

/// Снимок экрана в покое: снимает, пока два снимка подряд не совпадут в каждом пикселе.
///
/// Анимации экрана (пружины, появления) идут по времени кадров. Снимок «через фиксированный срок» под нагрузкой
/// ловит анимацию в разной фазе, и сравнение двух прогонов становится лотереей. Покой, увиденный на снимках, от
/// нагрузки не зависит. Не успокоился за [`REST_DEADLINE`] — это провал теста (вечная анимация — дефект экрана).
pub fn snapshot_at_rest(control: &DesktopControl) -> std::sync::Arc<ScreenImage> {
    let started = std::time::Instant::now();
    let mut previous = control.snapshot(SNAPSHOT_TIMEOUT).expect("снимок экрана");
    loop {
        std::thread::sleep(REST_PROBE_GAP);
        let current = control.snapshot(SNAPSHOT_TIMEOUT).expect("снимок экрана");
        let whole = (0, 0, current.width, current.height);
        if max_channel_difference(&previous, &current, whole) == 0 {
            return current;
        }
        assert!(
            started.elapsed() < REST_DEADLINE,
            "экран не успокоился за {REST_DEADLINE:?}: анимация не кончается"
        );
        previous = current;
    }
}

/// Короткое нажатие мышью: много меньше порога удержания 500 мс.
const CLICK_HOLD: Duration = Duration::from_millis(40);

/// Клик мышью в точку экрана телефона тем же путём, что у окна: курсор, нажатие, отпускание; затем покой.
pub fn click(control: &DesktopControl, (x_px, y_px): (f32, f32)) {
    let mapping = CursorMapping {
        point: SurfacePoint { x_px, y_px },
        placement: CursorPlacement::Inside,
    };
    control.pointer(PointerInput::Moved(mapping)).expect("курсор");
    control
        .pointer(PointerInput::LeftButton(ButtonState::Pressed))
        .expect("нажатие");
    std::thread::sleep(CLICK_HOLD);
    control
        .pointer(PointerInput::LeftButton(ButtonState::Released))
        .expect("отпускание");
    std::thread::sleep(SETTLE);
}

/// Строки журнала прогона (JSON Lines) как значения.
pub fn journal_lines(app: &DesktopApp) -> Vec<serde_json::Value> {
    std::fs::read_to_string(app.run_dir.join("platform-calls.jsonl"))
        .expect("журнал прогона читается")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
        .collect()
}

/// Сколько пикселей прямоугольника `[x0, x1) × [y0, y1)` отличаются хоть в одном канале.
pub fn changed_pixels(before: &ScreenImage, after: &ScreenImage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> usize {
    let mut changed = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            if pixel(before, x, y) != pixel(after, x, y) {
                changed += 1;
            }
        }
    }
    changed
}

/// Сколько «жёлтых» пикселей (цвет выделения интерфейса) в прямоугольнике.
pub fn yellow_pixels(image: &ScreenImage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> usize {
    let mut yellow = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let [red, green, blue] = pixel(image, x, y);
            if red > 200 && green > 150 && blue < 80 {
                yellow += 1;
            }
        }
    }
    yellow
}

/// Наибольшая разница канала между двумя снимками в прямоугольнике (0..255).
pub fn max_channel_difference(first: &ScreenImage, second: &ScreenImage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> u8 {
    let mut worst = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            for (a, b) in pixel(first, x, y).iter().zip(pixel(second, x, y)) {
                worst = worst.max(a.abs_diff(b));
            }
        }
    }
    worst
}
