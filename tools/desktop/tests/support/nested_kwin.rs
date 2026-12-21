//! Вложенный композитор Wayland для оконных проверок: `kwin_wayland --virtual` со своим сокетом (E153). Окна на
//! рабочем столе владельца проверки не открывают.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::poll_until;

/// Переменная осознанного пропуска оконных проверок (нет вложенного KWin).
pub const SKIP_WINDOW_ENV: &str = "FASTICAMERA_SKIP_WINDOW_TESTS";
/// Размер экрана вложенного KWin: как монитор владельца.
const NESTED_OUTPUT_SIZE: (u32, u32) = (1920, 1080);
/// Сколько ждём сокет Wayland вложенного KWin.
const KWIN_READY_DEADLINE: Duration = Duration::from_secs(30);

/// Вложенный композитор. Убирается по PID (`Child::kill` + `wait`), без `pkill -f`.
pub struct NestedKwin {
    child: Child,
    /// Имя сокета Wayland вложенного KWin: его получает проверяемый процесс в `WAYLAND_DISPLAY`.
    pub socket_name: String,
    runtime_dir: PathBuf,
}

impl NestedKwin {
    pub fn start(log_path: &Path, label: &str) -> Result<Self, String> {
        let runtime_dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR не задан")?);
        let socket_name = format!("fcd-kwin-{label}-{}", std::process::id());
        let log = File::create(log_path).map_err(|error| format!("журнал KWin {}: {error}", log_path.display()))?;
        let log_for_stderr = log.try_clone().map_err(|error| format!("журнал KWin: {error}"))?;
        // `kwin_wayland` берётся из PATH: там лежит обёртка, которая изолирует `--virtual` от рабочей сессии
        // (своя шина D-Bus и временные каталоги). Без неё запуск зацепил бы сочетания клавиш настоящего KWin.
        let child = Command::new("kwin_wayland")
            .args(["--virtual", "--socket", &socket_name])
            .args(["--width", &NESTED_OUTPUT_SIZE.0.to_string()])
            .args(["--height", &NESTED_OUTPUT_SIZE.1.to_string()])
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log_for_stderr)
            .spawn()
            .map_err(|error| format!("kwin_wayland не запускается: {error} (нет в PATH?)"))?;
        let kwin = Self {
            child,
            socket_name,
            runtime_dir,
        };
        let ready = poll_until(KWIN_READY_DEADLINE, Duration::from_millis(100), || {
            kwin.socket_path().exists().then_some(())
        });
        if ready.is_none() {
            return Err(format!(
                "вложенный KWin не создал сокет {} за {KWIN_READY_DEADLINE:?}: {}",
                kwin.socket_path().display(),
                tail_of(log_path)
            ));
        }
        Ok(kwin)
    }

    fn socket_path(&self) -> PathBuf {
        self.runtime_dir.join(&self.socket_name)
    }
}

impl Drop for NestedKwin {
    fn drop(&mut self) {
        // По PID: убиваем ровно тот процесс, который запустили.
        if let Err(error) = self.child.kill() {
            eprintln!("вложенный KWin не убит (уже вышел?): {error}");
        }
        if let Err(error) = self.child.wait() {
            eprintln!("вложенный KWin не дождались: {error}");
        }
        for leftover in [
            self.socket_path(),
            self.runtime_dir.join(format!("{}.lock", self.socket_name)),
        ] {
            match std::fs::remove_file(&leftover) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => eprintln!("остаток KWin {} не удалён: {error}", leftover.display()),
            }
        }
    }
}

/// Последние строки журнала для сообщения об ошибке.
pub fn tail_of(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_else(|error| format!("(журнал не прочитан: {error})"));
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(25)..].join("\n")
}
