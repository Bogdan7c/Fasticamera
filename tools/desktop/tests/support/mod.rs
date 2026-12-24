//! Общие помощники проверок инструмента: очередь к видеокарте, пропуск без GPU, опрос с потолком срока,
//! работа с пикселями снимков, запуск приложения без окна в процессе проверки.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "помощники подключаются разными файлами проверок по частям; в проверках падение — способ сообщить о провале"
)]

pub mod nested_kwin;
pub mod picture;
pub mod scene_app;
pub mod scenes;
pub mod stepped;
pub mod video_tap;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use desktop_platform::app::display::HeadlessWindow;
use desktop_platform::storage::DataRoot;
use fasticamera_desktop::agent_socket::client::send_command;
use fasticamera_desktop::agent_socket::executor::NoWindow;
use fasticamera_desktop::cli::{RepoDefaults, RunArgs, RunMode, SimulatorArgs};
use fasticamera_desktop::png_io::{DecodedPng, read_png};
use fasticamera_desktop::runtime::{RuntimeSettings, ToolRuntime};
use fasticamera_desktop::test_dirs::ScratchDir;

/// Переменная, которая разрешает пропустить проверки при отсутствии видеокарты (она же — у остальных проверок продукта).
pub const SKIP_GPU_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
/// Фраза, по которой видно «видеокарта не поднялась» в отказе команды (её дописывает исполнитель сокета).
pub const GPU_FAILURE_MARK: &str = "видеокарта не поднялась";
/// Монитор владельца — 60 Гц.
pub const TEST_REFRESH_MILLIHERTZ: u32 = 60_000;
/// Сколько ждём первый кадр нового приложения: пайплайны компилируются на общей видеокарте.
pub const FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(120);

/// Приложения проверок идут по одному: каждое держит рендер и контекст GPU, а видеокарта общая.
static GPU_TURN: Mutex<()> = Mutex::new(());

/// Очередь к видеокарте на время проверки.
pub fn gpu_turn() -> MutexGuard<'static, ()> {
    GPU_TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Разрешён ли осознанный пропуск без GPU.
pub fn gpu_skip_allowed() -> bool {
    std::env::var(SKIP_GPU_ENV).as_deref() == Ok("1")
}

/// Опрашивает `probe`, пока она не вернёт `Some` или не истечёт `deadline`.
pub fn poll_until<T>(deadline: Duration, interval: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let started = Instant::now();
    loop {
        if let Some(found) = probe() {
            return Some(found);
        }
        if started.elapsed() >= deadline {
            return None;
        }
        std::thread::sleep(interval);
    }
}

/// Приложение без окна, запущенное в процессе проверки (с сокетом агента).
pub struct InProcessApp {
    runtime: Option<ToolRuntime>,
    scratch: ScratchDir,
}

impl InProcessApp {
    /// Путь сокета агента.
    pub fn socket(&self) -> PathBuf {
        self.runtime
            .as_ref()
            .expect("приложение запущено")
            .socket_path()
            .to_path_buf()
    }

    /// Корень данных проверки.
    pub fn data_dir(&self) -> &Path {
        self.scratch.path()
    }

    /// Общие части текущего запуска приложения.
    pub fn session(&self) -> std::sync::Arc<fasticamera_desktop::host::Session> {
        let runtime = self.runtime.as_ref().expect("приложение запущено");
        runtime.host.session().expect("приложение не в смене сцены")
    }

    /// Сигнал выхода приложения.
    pub fn quit_requested(&self) -> bool {
        self.runtime.as_ref().is_some_and(|runtime| runtime.quit.is_requested())
    }

    /// Отправляет строку команды и возвращает ответ как JSON.
    pub fn command(&self, line: &str) -> serde_json::Value {
        let reply = send_command(&self.socket(), line).expect("обмен с сокетом агента");
        serde_json::from_str(&reply).unwrap_or_else(|error| panic!("ответ {reply:?} не JSON: {error}"))
    }

    /// Снимок экрана в файл `name` во временной папке проверки; возвращает прочитанный PNG.
    pub fn snapshot(&self, name: &str) -> DecodedPng {
        let path = self.scratch.path().join(name);
        let reply = self.command(&format!("snapshot {}", path.display()));
        assert_eq!(reply["ok"], true, "снимок не получен: {reply}");
        read_png(&path).expect("PNG снимка читается")
    }

    /// Останавливает приложение и возвращает сбои остановки.
    pub fn stop(mut self) -> Vec<String> {
        self.runtime.take().map(ToolRuntime::stop).unwrap_or_default()
    }
}

impl Drop for InProcessApp {
    fn drop(&mut self) {
        // Проверка упала раньше `stop`: приложение всё равно нужно остановить, иначе рендер останется висеть.
        if let Some(runtime) = self.runtime.take() {
            for problem in runtime.stop() {
                eprintln!("сбой остановки при уборке проверки: {problem}");
            }
        }
    }
}

/// Запускает приложение без окна и показывает экран. `None` — видеокарты нет и пропуск разрешён осознанно
/// (иначе это провал с причиной).
pub fn start_headless_app(label: &str) -> Option<InProcessApp> {
    let scratch = ScratchDir::new(label).expect("временная папка");
    start_headless_with(scratch, SimulatorArgs::default())
}

/// То же с камерой симулятора; `scratch` — папка данных (в ней проверка заранее кладёт сцены).
pub fn start_headless_with(scratch: ScratchDir, simulator: SimulatorArgs) -> Option<InProcessApp> {
    let config_path = RepoDefaults::from_build_location().config_path;
    start_headless_configured(scratch, simulator, config_path)
}

/// То же со своим конфигом запуска (например, с включённым «чёрным ящиком»).
pub fn start_headless_configured(
    scratch: ScratchDir,
    simulator: SimulatorArgs,
    config_path: PathBuf,
) -> Option<InProcessApp> {
    let defaults = RepoDefaults::from_build_location();
    let runtime = ToolRuntime::start(RuntimeSettings {
        args: RunArgs {
            mode: RunMode::Headless,
            data_root: DataRoot::Explicit(scratch.path().to_path_buf()),
            config_path,
            screen_profile_path: defaults.screen_profile_path,
            tool_config_path: defaults.tool_config_path,
            recorder_config_path: defaults.recorder_config_path,
            simulator,
        },
        surface: desktop_platform::app::display::DesktopSurfaceKind::Headless,
        refresh_rate: desktop_platform::vsync::RefreshRate::from_millihertz(TEST_REFRESH_MILLIHERTZ)
            .expect("частота монитора"),
        windowing: std::sync::Arc::new(NoWindow),
    })
    .expect("приложение запускается");
    runtime
        .host
        .show_screen(Box::new(HeadlessWindow))
        .expect("экран показан");
    let app = InProcessApp {
        runtime: Some(runtime),
        scratch,
    };
    wait_for_first_frame(&app).then_some(app)
}

/// Ждёт первый снимок: он доказывает, что рендер поднялся и кадры идут. `false` — GPU нет и пропуск разрешён.
fn wait_for_first_frame(app: &InProcessApp) -> bool {
    let probe_path = app.data_dir().join("first-frame.png");
    let mut last_error = String::new();
    let got_frame = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(250), || {
        let reply = app.command(&format!("snapshot {}", probe_path.display()));
        if reply["ok"] == true {
            return Some(());
        }
        last_error = reply["error"].as_str().unwrap_or("").to_owned();
        // Видеокарта не поднялась — ждать нечего: решаем сразу (пропуск или провал).
        last_error.contains(GPU_FAILURE_MARK).then_some(())
    });
    if got_frame.is_some() && !last_error.contains(GPU_FAILURE_MARK) {
        return true;
    }
    if last_error.contains(GPU_FAILURE_MARK) && gpu_skip_allowed() {
        eprintln!("ПРОПУСК: GPU недоступен: {last_error} ({SKIP_GPU_ENV}=1)");
        return false;
    }
    panic!("первый снимок не получен за {FIRST_FRAME_DEADLINE:?}: {last_error}");
}

/// Пиксель снимка.
pub fn pixel(image: &DecodedPng, x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * image.width + x) * 4) as usize;
    [
        image.rgba8[offset],
        image.rgba8[offset + 1],
        image.rgba8[offset + 2],
        image.rgba8[offset + 3],
    ]
}

/// Прямоугольник снимка: `[x0, x1) × [y0, y1)`.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub x0: u32,
    pub x1: u32,
    pub y0: u32,
    pub y1: u32,
}

impl Region {
    /// Вся ширина снимка, полоса по высоте.
    pub fn band(image: &DecodedPng, y0: u32, y1: u32) -> Self {
        Self {
            x0: 0,
            x1: image.width,
            y0,
            y1,
        }
    }

    fn points(self) -> impl Iterator<Item = (u32, u32)> {
        (self.y0..self.y1).flat_map(move |y| (self.x0..self.x1).map(move |x| (x, y)))
    }
}

/// «Жёлтый» пиксель акцента интерфейса (R > 200, G > 150, B < 80).
pub fn is_yellow(rgba: [u8; 4]) -> bool {
    rgba[0] > 200 && rgba[1] > 150 && rgba[2] < 80
}

/// Сколько пикселей области жёлтые.
pub fn count_yellow(image: &DecodedPng, region: Region) -> usize {
    region.points().filter(|&(x, y)| is_yellow(pixel(image, x, y))).count()
}

/// Сколько пикселей области ярче порога по любому каналу.
pub fn count_brighter_than(image: &DecodedPng, region: Region, threshold: u8) -> usize {
    region
        .points()
        .filter(|&(x, y)| pixel(image, x, y)[..3].iter().any(|&channel| channel > threshold))
        .count()
}

/// Сколько пикселей области различаются больше чем на `tolerance` хотя бы по одному каналу.
pub fn count_different(left: &DecodedPng, right: &DecodedPng, region: Region, tolerance: u8) -> usize {
    assert_eq!(
        (left.width, left.height),
        (right.width, right.height),
        "снимки разного размера"
    );
    region
        .points()
        .filter(|&(x, y)| {
            let (a, b) = (pixel(left, x, y), pixel(right, x, y));
            (0..4).any(|channel| a[channel].abs_diff(b[channel]) > tolerance)
        })
        .count()
}

/// Сколько пикселей области «жёлтые» в одном снимке и не жёлтые в другом (расстояние между масками текста).
pub fn count_yellow_mask_mismatch(left: &DecodedPng, right: &DecodedPng, region: Region) -> usize {
    region
        .points()
        .filter(|&(x, y)| is_yellow(pixel(left, x, y)) != is_yellow(pixel(right, x, y)))
        .count()
}

/// Пауза между двумя снимками проверки покоя: больше нескольких кадров, чтобы идущая анимация успела сдвинуться.
const REST_PROBE_GAP: Duration = Duration::from_millis(120);
/// Сколько ждать покоя экрана. В CI тесты окна идут в хвостовой волне рядом со сборкой APK и `isp-lab`, кадры
/// реже, а анимации экрана идут по кадрам, а не по часам теста.
const REST_DEADLINE: Duration = Duration::from_secs(30);

/// Снимок экрана в покое: снимает (`take(номер)`), пока два снимка подряд не совпадут в каждом пикселе.
///
/// Точные сравнения снимков (окно против режима без окна, после смены размера, до и после фона) иначе ловили бы
/// анимацию в разной фазе. Не успокоился за [`REST_DEADLINE`] — провал теста: вечная анимация — дефект экрана.
pub fn snapshot_at_rest(mut take: impl FnMut(usize) -> DecodedPng) -> DecodedPng {
    let started = Instant::now();
    let mut previous = take(0);
    for attempt in 1.. {
        std::thread::sleep(REST_PROBE_GAP);
        let current = take(attempt);
        if max_channel_difference(&previous, &current) == 0 {
            return current;
        }
        assert!(
            started.elapsed() < REST_DEADLINE,
            "экран не успокоился за {REST_DEADLINE:?}: анимация не кончается"
        );
        previous = current;
    }
    unreachable!("цикл попыток бесконечен")
}

/// Наибольшая разница между одноимёнными каналами двух снимков по всей картинке.
pub fn max_channel_difference(left: &DecodedPng, right: &DecodedPng) -> u8 {
    assert_eq!(
        (left.width, left.height),
        (right.width, right.height),
        "снимки разного размера"
    );
    left.rgba8
        .iter()
        .zip(&right.rgba8)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

/// Снимок `.heic`, переведённый в JPEG чужим декодером (`heif-dec`), — тем же, которым файл откроет владелец. Поворот из
/// файла декодер применяет сам. `None` — файл ещё не дописан.
pub fn heic_as_jpeg(heic: &Path) -> Option<Vec<u8>> {
    let jpeg = heic.with_extension("decoded.jpeg");
    let decoded = std::process::Command::new("heif-dec")
        .args(["--quality", "95"])
        .arg(heic)
        .arg(&jpeg)
        .output()
        .expect("heif-dec запускается (пакет libheif)");
    if !decoded.status.success() {
        return None;
    }
    let bytes = std::fs::read(&jpeg).ok();
    std::fs::remove_file(&jpeg).expect("временный JPEG убран");
    bytes
}
