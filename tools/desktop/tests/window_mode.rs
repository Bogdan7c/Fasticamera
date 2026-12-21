//! Режим окна — ТОЛЬКО во вложенном композиторе (FR113, E153): `kwin_wayland --virtual` со своим сокетом Wayland.
//! Окна на рабочем столе владельца эти проверки не открывают никогда: у инструмента явно задан `WAYLAND_DISPLAY`
//! вложенного KWin, `DISPLAY` убран, а запуск без вложенного KWin невозможен (нет KWin — провал или явный пропуск).
//!
//! Что проверяется (результат, а не вызов):
//! * экран в окне — тот же, что без окна: снимок режима окна совпадает со снимком режима без окна того же
//!   состояния (свежий запуск, «Camera unavailable») с допуском 2/255 на канал;
//! * смена размера окна не роняет рендер: окно принимает размер с пропорциями телефона, а снимок после этого —
//!   того же размера 1080×2412 и того же содержания;
//! * команда `quit` по сокету завершает процесс с кодом 0, убирает сокет и ссылку `latest`;
//! * уход в фон и возврат на НАСТОЯЩЕЙ поверхности окна (winit на Wayland о сворачивании не сообщает, поэтому
//!   командами `background` / `foreground`): в фоне снимка нет, процесс жив, повтор — «уже так», после возврата
//!   экран тот же и живой (нажатие на VIDEO его меняет).
//!
//! Пропуск: `FASTICAMERA_SKIP_WINDOW_TESTS=1` (нет KWin) и `FASTICAMERA_SKIP_GPU_TESTS=1` (нет видеокарты) — оба
//! печатают причину. Без этих переменных отсутствие KWin или видеокарты — провал, а не тихий проход.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use desktop_platform::storage::DataRoot;
use fasticamera_desktop::agent_socket::client::{resolve_socket, send_command};
use fasticamera_desktop::png_io::{DecodedPng, read_png};
use fasticamera_desktop::test_dirs::ScratchDir;
use support::nested_kwin::{NestedKwin, SKIP_WINDOW_ENV, tail_of};
use support::scenes::write_scene;
use support::video_tap::{VIDEO_LABEL, assert_video_controls_absent, assert_video_mode_reached};
use support::{
    FIRST_FRAME_DEADLINE, GPU_FAILURE_MARK, SKIP_GPU_ENV, gpu_skip_allowed, gpu_turn, max_channel_difference,
    poll_until, snapshot_at_rest, start_headless_app,
};

/// Сколько ждём штатного выхода инструмента после `quit`.
const EXIT_DEADLINE: Duration = Duration::from_secs(60);
/// Допуск различия каналов «окно против без окна»: оба кадра рисует один рендер в одном формате, но порядок
/// первых кадров и сглаживание могут сдвинуть младший бит; 2/255 — это невидимые глазу единицы, а не другое
/// содержание (другое содержание даёт различия в десятки единиц на тысячах пикселей, ловится проверкой метки).
const CHANNEL_TOLERANCE: u8 = 2;
/// Пропорции экрана телефона.
const PHONE_ASPECT: f64 = 1080.0 / 2412.0;
/// Допуск пропорций окна после подгонки: округление до пикселя.
const ASPECT_TOLERANCE: f64 = 0.01;
const PHONE_SIZE: (u32, u32) = (1080, 2412);

/// Инструмент в режиме окна внутри вложенного KWin.
struct WindowSession {
    // Порядок полей = порядок уборки: сначала инструмент, потом KWin, потом папки.
    tool: Option<Child>,
    _kwin: NestedKwin,
    data: ScratchDir,
    tool_log: PathBuf,
}

impl WindowSession {
    /// Запускает вложенный KWin и инструмент в режиме окна. `None` — осознанный пропуск (причина напечатана).
    fn start(label: &str) -> Option<Self> {
        Self::start_with(label, |_data| Vec::new())
    }

    /// То же с дополнительными аргументами: `prepare` получает временную папку и кладёт в неё нужное.
    fn start_with(label: &str, prepare: impl FnOnce(&Path) -> Vec<String>) -> Option<Self> {
        if std::env::var(SKIP_WINDOW_ENV).as_deref() == Ok("1") {
            eprintln!("ПРОПУСК: оконные проверки отключены ({SKIP_WINDOW_ENV}=1): нужен вложенный kwin_wayland");
            return None;
        }
        let data = ScratchDir::new(label).expect("временная папка");
        let kwin = NestedKwin::start(&data.path().join("kwin.log"), label).unwrap_or_else(|error| {
            panic!("{error}; без KWin оконные проверки не идут (пропуск — {SKIP_WINDOW_ENV}=1)")
        });
        let tool_log = data.path().join("tool.log");
        let tool_out = File::create(&tool_log).expect("журнал инструмента");
        let tool_err = tool_out.try_clone().expect("журнал инструмента");
        let tool = Command::new(env!("CARGO_BIN_EXE_fasticamera-desktop"))
            .arg("--data-dir")
            .arg(data.path().join("data"))
            .args(prepare(data.path()))
            // Только вложенный композитор: ни DISPLAY (X11), ни сокет рабочего стола инструмент не увидит.
            .env("WAYLAND_DISPLAY", &kwin.socket_name)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(tool_out)
            .stderr(tool_err)
            .spawn()
            .expect("инструмент запускается");
        let mut session = Self {
            tool: Some(tool),
            _kwin: kwin,
            data,
            tool_log,
        };
        session.wait_until_commands_work();
        session.first_frame_or_skip().then_some(session)
    }

    fn data_root(&self) -> DataRoot {
        DataRoot::Explicit(self.data.path().join("data"))
    }

    /// Ждёт, пока сокет агента отвечает (приложение и окно подняты).
    fn wait_until_commands_work(&mut self) {
        let ready = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
            if let Some(status) = self.tool.as_mut().and_then(|tool| tool.try_wait().ok().flatten()) {
                panic!("инструмент вышел до готовности ({status}): {}", tail_of(&self.tool_log));
            }
            let socket = resolve_socket(None, &self.data_root()).ok()?;
            send_command(&socket, "journal")
                .ok()
                .filter(|reply| reply.contains("\"ok\":true"))
                .map(|_| ())
        });
        assert!(
            ready.is_some(),
            "сокет инструмента не ответил за {FIRST_FRAME_DEADLINE:?}: {}",
            tail_of(&self.tool_log)
        );
    }

    /// Первый снимок: доказывает, что окно показано и кадры идут. `false` — видеокарты нет, пропуск разрешён.
    fn first_frame_or_skip(&self) -> bool {
        let mut last_error = String::new();
        let got = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(250), || {
            let reply = self.command(&format!("snapshot {}", self.data.path().join("first.png").display()));
            if reply["ok"] == true {
                return Some(true);
            }
            last_error = reply["error"].as_str().unwrap_or("").to_owned();
            last_error.contains(GPU_FAILURE_MARK).then_some(false)
        });
        match got {
            Some(true) => true,
            Some(false) if gpu_skip_allowed() => {
                eprintln!("ПРОПУСК: GPU недоступен: {last_error} ({SKIP_GPU_ENV}=1)");
                false
            }
            _ => panic!(
                "первый снимок окна не получен: {last_error}; журнал: {}",
                tail_of(&self.tool_log)
            ),
        }
    }

    fn command(&self, line: &str) -> serde_json::Value {
        let socket = resolve_socket(None, &self.data_root()).expect("последний запуск найден");
        let reply = send_command(&socket, line).expect("обмен с сокетом инструмента");
        serde_json::from_str(&reply).unwrap_or_else(|error| panic!("ответ {reply:?} не JSON: {error}"))
    }

    /// Снимок как есть: ответ сокета без проверки, удался ли он (в фоне он не удаётся).
    fn snapshot_reply(&self, name: &str) -> serde_json::Value {
        let path = self.data.path().join(name);
        self.command(&format!("snapshot {}", path.display()))
    }

    /// Жив ли процесс инструмента.
    fn is_running(&mut self) -> bool {
        match self.tool.as_mut().map(Child::try_wait) {
            Some(Ok(None)) => true,
            Some(Ok(Some(_))) | None => false,
            Some(Err(error)) => panic!("состояние процесса инструмента не получено: {error}"),
        }
    }

    fn snapshot(&self, name: &str) -> DecodedPng {
        let path = self.data.path().join(name);
        let reply = self.command(&format!("snapshot {}", path.display()));
        assert_eq!(
            reply["ok"],
            true,
            "снимок окна не получен: {reply}; журнал: {}",
            tail_of(&self.tool_log)
        );
        read_png(&path).expect("PNG читается")
    }

    /// Просит `quit` и ждёт штатного выхода инструмента.
    fn quit_and_wait(&mut self) -> ExitStatus {
        let reply = self.command("quit");
        assert_eq!(reply["ok"], true, "{reply}");
        let mut tool = self.tool.take().expect("инструмент запущен");
        let status = poll_until(EXIT_DEADLINE, Duration::from_millis(100), || {
            tool.try_wait().expect("состояние процесса")
        });
        match status {
            Some(status) => status,
            None => {
                // Не вышел сам: убираем по PID, чтобы не оставить окно во вложенном композиторе, и валим проверку.
                if let Err(error) = tool.kill().and_then(|()| tool.wait().map(|_| ())) {
                    eprintln!("инструмент не убит: {error}");
                }
                panic!(
                    "инструмент не вышел за {EXIT_DEADLINE:?} после quit: {}",
                    tail_of(&self.tool_log)
                );
            }
        }
    }
}

impl Drop for WindowSession {
    fn drop(&mut self) {
        if let Some(mut tool) = self.tool.take() {
            // Проверка упала раньше `quit`: убираем процесс по PID.
            let started = Instant::now();
            if let Err(error) = tool.kill() {
                eprintln!("инструмент не убит (уже вышел?): {error}");
            }
            if let Err(error) = tool.wait() {
                eprintln!("инструмент не дождались: {error} ({:?})", started.elapsed());
            }
        }
    }
}

/// Снимок режима без окна свежего запуска.
fn headless_reference() -> Option<DecodedPng> {
    let app = start_headless_app("winref")?;
    let image = snapshot_at_rest(|attempt| app.snapshot(&format!("reference-{attempt}.png")));
    assert!(app.stop().is_empty());
    Some(image)
}

fn assert_phone_proportions(applied: &serde_json::Value, bounds: (u32, u32)) {
    let width = applied["window"]["width"].as_u64().expect("ширина окна") as f64;
    let height = applied["window"]["height"].as_u64().expect("высота окна") as f64;
    assert!(
        (width / height - PHONE_ASPECT).abs() < ASPECT_TOLERANCE,
        "окно {width}x{height} не с пропорциями телефона"
    );
    assert!(
        width <= f64::from(bounds.0) + 1.0 && height <= f64::from(bounds.1) + 1.0,
        "окно {width}x{height} больше {bounds:?}"
    );
}

#[test]
fn window_shows_the_same_screen_as_headless_and_survives_resizes() {
    let _turn = gpu_turn();
    // Эталон без окна первым: оба приложения не держат видеокарту одновременно.
    let Some(reference) = headless_reference() else { return };
    let Some(mut session) = WindowSession::start("win") else {
        return;
    };

    let window_image = snapshot_at_rest(|attempt| session.snapshot(&format!("window-{attempt}.png")));
    assert_eq!((window_image.width, window_image.height), PHONE_SIZE);
    // Окно показывает тот же экран, что режим без окна.
    let difference = max_channel_difference(&window_image, &reference);
    assert!(
        difference <= CHANNEL_TOLERANCE,
        "кадр окна отличается от кадра без окна на {difference}/255"
    );

    // Смена размера: окно принимает размер с пропорциями телефона, рендер не падает, кадр прежний 1080×2412.
    for requested in [(300, 700), (600, 700), (200, 500), (900, 2000)] {
        let applied = session.command(&format!("window-size {} {}", requested.0, requested.1));
        assert_eq!(applied["ok"], true, "{applied}; журнал: {}", tail_of(&session.tool_log));
        eprintln!("window-size {requested:?} -> {}", applied["window"]);
        assert_phone_proportions(&applied, requested);
        let resized = snapshot_at_rest(|attempt| session.snapshot(&format!("resized-{attempt}.png")));
        assert_eq!((resized.width, resized.height), PHONE_SIZE, "после {requested:?}");
        let drift = max_channel_difference(&resized, &reference);
        assert!(
            drift <= CHANNEL_TOLERANCE,
            "после {requested:?} кадр отличается от прежнего на {drift}/255"
        );
    }
    // Окно с неверной командой размера остаётся живым и отвечает отказом.
    let refused = session.command("window-size 0 700");
    assert_eq!(refused["ok"], false);
    assert_eq!(session.command("journal")["ok"], true);

    let status = session.quit_and_wait();
    assert!(
        status.success(),
        "инструмент вышел с {status}: {}",
        tail_of(&session.tool_log)
    );
    let log = std::fs::read_to_string(&session.tool_log).unwrap();
    assert!(
        log.contains("Итог: папка прогона"),
        "итог прогона не напечатан: {}",
        tail_of(&session.tool_log)
    );
    // После выхода сокета и ссылки на последний запуск нет.
    let runs = session.data.path().join("data/runs");
    assert!(
        std::fs::symlink_metadata(runs.join("latest")).is_err(),
        "ссылка latest осталась после выхода"
    );
}

/// Ответ на `background` / `foreground`: куда ушёл экран и менялось ли что-то.
fn assert_screen_reply(reply: &serde_json::Value, side: &str, changed: bool) {
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["screen"], side, "{reply}");
    assert_eq!(reply["changed"], changed, "{reply}");
}

#[test]
fn background_removes_the_screen_and_foreground_brings_back_a_live_one() {
    let _turn = gpu_turn();
    let Some(mut session) = WindowSession::start("bg") else {
        return;
    };
    let before = snapshot_at_rest(|attempt| session.snapshot(&format!("before-background-{attempt}.png")));
    assert_video_controls_absent(&before);

    // В фоне поверхности нет: снимка нет (ответ — отказ, а не зависание), процесс и сокет живы.
    assert_screen_reply(&session.command("background"), "background", true);
    let refused = session.snapshot_reply("in-background.png");
    assert_eq!(refused["ok"], false, "в фоне снимок получен: {refused}");
    eprintln!("снимок в фоне отклонён: {}", refused["error"]);
    assert!(
        session.is_running(),
        "процесс умер при уходе в фон: {}",
        tail_of(&session.tool_log)
    );
    // Повторный уход — не ошибка, а явный ответ «уже так».
    assert_screen_reply(&session.command("background"), "background", false);

    // Возврат: новая поверхность на том же окне, экран прежний.
    assert_screen_reply(&session.command("foreground"), "foreground", true);
    let restored = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(250), || {
        let reply = session.snapshot_reply("after-foreground.png");
        if reply["ok"] != true {
            return None;
        }
        let image = read_png(&session.data.path().join("after-foreground.png")).expect("PNG читается");
        (max_channel_difference(&image, &before) <= CHANNEL_TOLERANCE).then_some(image)
    })
    .unwrap_or_else(|| {
        panic!(
            "после возврата экран не вернулся к прежнему: {}",
            tail_of(&session.tool_log)
        )
    });
    assert_eq!((restored.width, restored.height), PHONE_SIZE);
    eprintln!(
        "после возврата кадр отличается от прежнего на {}/255",
        max_channel_difference(&restored, &before)
    );
    // Повторный возврат при показанном экране — тоже «уже так».
    assert_screen_reply(&session.command("foreground"), "foreground", false);

    // Возврат живой, а не замороженная картинка: нажатие на VIDEO меняет экран.
    let reply = session.command(&format!("tap {} {}", VIDEO_LABEL.0, VIDEO_LABEL.1));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_video_mode_reached(&restored, || session.snapshot("after-tap.png"));

    // Ещё один круг: фон → возврат работает и после нажатий (поверхность поднимается не один раз).
    assert_screen_reply(&session.command("background"), "background", true);
    assert_screen_reply(&session.command("foreground"), "foreground", true);
    let again = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(250), || {
        (session.snapshot_reply("second-round.png")["ok"] == true).then_some(())
    });
    assert!(
        again.is_some(),
        "второй возврат не дал кадров: {}",
        tail_of(&session.tool_log)
    );

    let status = session.quit_and_wait();
    assert!(
        status.success(),
        "инструмент вышел с {status}: {}",
        tail_of(&session.tool_log)
    );
}

/// Выбор сцены в режиме окна перезапускает приложение: окно и процесс живут, новое приложение получает экран.
#[test]
fn opening_another_scene_restarts_the_application_inside_the_same_window() {
    let _turn = gpu_turn();
    let Some(mut session) = WindowSession::start_with("scene", |scratch| {
        let scenes = scratch.join("scenes");
        write_scene(&scenes.join("first"), "first", 300);
        write_scene(&scenes.join("second"), "second", 200);
        vec![
            "--scenes-root".to_owned(),
            scenes.display().to_string(),
            "--scene".to_owned(),
            scenes.join("first").display().to_string(),
        ]
    }) else {
        return;
    };
    assert_eq!(session.command("playback")["report"]["frames_total"], 300);

    let opened = session.command("scene open second");
    assert_eq!(opened["ok"], true, "{opened}; журнал: {}", tail_of(&session.tool_log));

    // Экран нового приложения показывает окно само; сцена идёт, снимок получается.
    let playing = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
        let report = session.command("playback")["report"].clone();
        (report["state"] == "playing" && session.snapshot_reply("second.png")["ok"] == true).then_some(report)
    })
    .unwrap_or_else(|| panic!("вторая сцена не заиграла: {}", tail_of(&session.tool_log)));
    assert_eq!(playing["frames_total"], 200, "{playing}");
    assert!(session.is_running());

    let status = session.quit_and_wait();
    assert!(status.success(), "{status}: {}", tail_of(&session.tool_log));
}
