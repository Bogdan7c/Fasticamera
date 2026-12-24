//! Разбор командной строки `fasticamera-desktop`.
//!
//! Два вида вызова:
//! * запуск настольной сборки: окно (по умолчанию) или `--headless` (без окна, для агента);
//! * `ctl [--socket ПУТЬ] [--data-dir ПАПКА] КОМАНДА…` — клиент сокета агента запущенной сборки.
//!
//! Разбор — чистая функция без ввода-вывода: её проверяют тесты без процесса. Неверный вызов — [`CliError`],
//! а `main` превращает его в код [`EXIT_USAGE`] со справкой.

use std::path::PathBuf;

use camera_source::{EndOfMaterial, PlaybackPace};
use desktop_platform::agent::command::parse_pace;
use desktop_platform::storage::DataRoot;

use crate::reconcile::args::{ReconcileArgs, parse_reconcile};
use crate::stepped::args::{CompareArgs, PlayArgs, VerifyArgs, parse_compare, parse_play, parse_verify};

/// Код выхода при неверном вызове (`EX_USAGE` из sysexits, как у `scripts/ci-checks.sh`).
pub const EXIT_USAGE: i32 = 64;

/// Справка: печатается при `--help` и при неверном вызове.
pub const USAGE: &str = "\
Настольная сборка Fasticamera.

Запуск приложения:
  fasticamera-desktop [--headless] [--data-dir ПАПКА] [--config ФАЙЛ] [--screen-profile ФАЙЛ] [--recorder-config ФАЙЛ]
    --headless             без окна: экран рисуется в картинку, им управляет агент через сокет
    --data-dir ПАПКА       папка данных (по умолчанию ~/.local/share/fasticamera-desktop)
    --config ФАЙЛ          основа конфига запуска (по умолчанию crates/desktop-platform/config/desktop.json)
    --screen-profile ФАЙЛ  профиль экрана телефона (по умолчанию device-profiles/oneplus-cph2447/screen.json)
    --recorder-config ФАЙЛ настройки кодера записи, ffmpeg (по умолчанию crates/desktop-platform/config/recorder.json)

  Камера симулятора (без этих аргументов камеры нет):
    --scene КАТАЛОГ        открыть записанную сцену
    --device ФАЙЛ          открыть виртуальное устройство из virtual-device.json (вместо --scene)
    --scenes-root ПАПКА    папка сцен (по умолчанию из tools/desktop/config/tool.json)
    --repeat on|off        повторять сцену в конце (без флага — как выбрано в панели, сначала on)
    --speed X|max          темп сцены: X — во сколько раз быстрее жизни (0.25, 4), max — предельный (по умолчанию 1)

Команда запущенной сборке (сокет агента):
  fasticamera-desktop ctl [--socket ПУТЬ] [--data-dir ПАПКА] КОМАНДА…
    без --socket берётся последний запуск в папке данных (ссылка runs/latest)
    КОМАНДА: snapshot [ФАЙЛ.png] | tap X Y | press X Y МС | drag X1 Y1 X2 Y2 МС | wheel X Y СТРОК
             | key volume_up|volume_down МС | orientation portrait|landscape_left|landscape_right|upside_down
             | text-enter ТЕКСТ | text-cancel | permission granted|denied | journal | wait МС | quit
             | window-size Ш В | background | foreground (только в режиме окна)
             | scene list | scene open ИМЯ|ПУТЬ | notices | playback | restart | repeat on|off | scenario ИМЯ
             | pause | resume | step [N] | speed X|max | freeze | unfreeze | step-exact
    длительности press, drag, key и колеса — по часам приложения (на скорости 4× жест вчетверо короче по настоящему
    времени, на замороженных часах — отказ); wait МС — настоящая пауза
    pause — стоп-кадр (кадр сцены повторяется, приложение живёт), step — сдвинуть стоп-кадр; freeze — часы стоят
    совсем, step-exact подаёт ровно один кадр
    ответ — одна строка JSON; код выхода 0 при {\"ok\":true}, иначе 1

Пошаговый прогон сцены (без окна, повторяется побитово; ответ — JSON, папка прогона называется в нём):
  fasticamera-desktop play --scene ИМЯ|КАТАЛОГ | --device ФАЙЛ [ФЛАГИ]
    --mode video|photo     запись видео (по умолчанию) или фото-режим без записи
    --frames A..B          только кадры сцены с A по B включительно;  --time ОТ..ДО — секунды от начала сцены
    --pace max|life|X      предельный темп (по умолчанию), как в жизни или в X раз быстрее; на результат не влияет
    --set ПУТЬ=JSON        настройка поверх записанной (можно несколько раз): --set video.stabilization='\"off\"'
    --actions recorded|none|only=ВИД,…|without=ВИД,…   какие записанные действия человека повторять
    --record whole|scene   запись видео на весь отрезок (по умолчанию) или по записанным «старт» и «стоп»
    --layers all|none|СЛОЙ,…   слои журнала прогона (по умолчанию все)
    --run-dir ПАПКА        куда сложить прогон (новая папка)
    --read-delay МС        замедлить чтение сцены (помеха, на результат не влияет)
    --reference-frames like-scene
                           сложить в папку прогона готовые кадры на метках эталонов сцены (нужен --record scene)
    --export-frames СПИСОК выгрузить кадры видео без потерь в ПАПКА_ПРОГОНА/frames: номера кадров сцены 120, 10..20
                           через запятую или all (всё, что ушло в кодер)
    --export-time СПИСОК   то же по секундам сцены: T — ближайший кадр, ОТ..ДО — отрезок
    --export-format png|raw|both
                           PNG 16 бит (смотреть), сырые байты картинки кодера (считать) или оба (по умолчанию);
                           рядом frames.jsonl; не выгружен названный кадр — код выхода 1, причины в summary.json
  fasticamera-desktop steps [ФЛАГИ play]
    то же, но шагает и нажимает агент: ctl --socket ПАПКА_ПРОГОНА/control.sock КОМАНДА…
    КОМАНДА: play N | play to КАДР | play rest | tick [N] | set ПУТЬ=JSON | status | finish и команды приложения (tap, drag, snapshot…);
    между командами время сцены стоит
  fasticamera-desktop verify [ФЛАГИ play] [--interference all|cpu,shaders,disk] [--out ПАПКА]
    сыграть дважды и сравнить; помехи — во втором прогоне
  fasticamera-desktop compare ПЕРВАЯ ВТОРАЯ
    сравнить два прогона; код выхода 0 — совпали, 1 — разошлись, 2 — сравнить нельзя

Сверка порта с телефоном (таблица по системам в stderr, JSON в stdout):
  fasticamera-desktop reconcile --scene ИМЯ|КАТАЛОГ [ФЛАГИ play] [--out ОТЧЁТ.json] [--tolerances ФАЙЛ]
    играет сцену (запись видео — как в сцене) и сверяет её журнал телефона с журналом прогона
  fasticamera-desktop reconcile --scene ИМЯ|КАТАЛОГ --run ПАПКА_ПРОГОНА [--out ОТЧЁТ.json]
    сверить готовый прогон без проигрывания
    --tolerances ФАЙЛ      допуски (по умолчанию tools/desktop/config/reconcile-tolerances.json)
    --systems ИМЯ,ИМЯ      сверять только эти системы из required_systems файла допусков (tempo — всегда);
                           нужно, когда слой на телефоне не включали; сужение печатается в отчёте
    код выхода 0 — сверено всё обещанное и сошлось; 1 — разошлось (даже если сверено не всё);
    2 — «сверено частично» (расхождений нет, перечень пропусков в отчёте), «сверить нельзя» или ошибка

Окно: Ctrl+= крупнее, Ctrl+- мельче, Ctrl+0 по высоте монитора; колесо — щипок; Ctrl+перетаскивание — точный щипок;
PageUp/PageDown — кнопки громкости; Ctrl+стрелки — поворот телефона; Ctrl+B — приложение в фон / вернуть.
";

/// Режим запуска приложения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Два окна Wayland: экран телефона и панель.
    Window,
    /// Без окна: агент смотрит и нажимает через сокет.
    Headless,
}

/// Файлы, которые лежат в репозитории и берутся по умолчанию.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoDefaults {
    /// Основа конфига запуска.
    pub config_path: PathBuf,
    /// Профиль экрана телефона.
    pub screen_profile_path: PathBuf,
    /// Конфиг инструмента (папка сцен).
    pub tool_config_path: PathBuf,
    /// Настройки кодера записи.
    pub recorder_config_path: PathBuf,
}

impl RepoDefaults {
    /// Пути относительно корня репозитория (инструмент лежит в `tools/desktop`, корень — на два уровня выше).
    pub fn from_repo_root(repo_root: &std::path::Path) -> Self {
        Self {
            config_path: repo_root.join("crates/desktop-platform/config/desktop.json"),
            screen_profile_path: repo_root.join("device-profiles/oneplus-cph2447/screen.json"),
            tool_config_path: repo_root.join("tools/desktop/config/tool.json"),
            recorder_config_path: repo_root.join("crates/desktop-platform/config/recorder.json"),
        }
    }

    /// Корень репозитория определяется при сборке инструмента (`tools/desktop/../..`).
    pub fn from_build_location() -> Self {
        Self::from_repo_root(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
    }
}

/// Делает явную папку данных абсолютной относительно `current_dir`: библиотека настольной платформы относительные
/// пути отвергает (папка данных должна однозначно указывать место), а пользователю привычно писать `--data-dir d`.
pub fn absolutize_data_root(root: DataRoot, current_dir: &std::path::Path) -> DataRoot {
    match root {
        DataRoot::Explicit(path) => DataRoot::Explicit(current_dir.join(path)),
        DataRoot::Xdg => DataRoot::Xdg,
    }
}

/// Что открыть камерой симулятора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneSelection {
    /// Одна сцена: каждая камера, снимавшая в ней, играет себя.
    Scene(PathBuf),
    /// Виртуальное устройство из файла `virtual-device.json`.
    DeviceFile(PathBuf),
}

/// Параметры камеры симулятора.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SimulatorArgs {
    /// `None` — сцена не открывается: камеры нет, пока её не выберут в панели.
    pub selection: Option<SceneSelection>,
    /// Папка сцен; `None` — из конфига инструмента.
    pub scenes_root: Option<PathBuf>,
    /// Повтор в конце сцены; `None` — как запомнено.
    pub repeat: Option<EndOfMaterial>,
    /// Темп сцены; `None` — как записана.
    pub pace: Option<PlaybackPace>,
}

/// Параметры запуска приложения.
#[derive(Debug, Clone, PartialEq)]
pub struct RunArgs {
    /// Окно или без окна.
    pub mode: RunMode,
    /// Где лежат данные настольной сборки.
    pub data_root: DataRoot,
    /// Основа конфига запуска.
    pub config_path: PathBuf,
    /// Профиль экрана телефона.
    pub screen_profile_path: PathBuf,
    /// Конфиг инструмента.
    pub tool_config_path: PathBuf,
    /// Настройки кодера записи.
    pub recorder_config_path: PathBuf,
    /// Камера симулятора.
    pub simulator: SimulatorArgs,
}

/// Параметры клиента сокета.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlArgs {
    /// Сокет явно; `None` — найти последний запуск в папке данных.
    pub socket: Option<PathBuf>,
    /// Где искать последний запуск.
    pub data_root: DataRoot,
    /// Строка команды агента целиком (слова через пробел).
    pub command_line: String,
}

/// Что просит вызов.
#[derive(Debug, Clone, PartialEq)]
pub enum Invocation {
    /// Запустить приложение.
    Run(RunArgs),
    /// Передать команду запущенному приложению.
    Control(ControlArgs),
    /// Сыграть сцену пошагово, без окна.
    Play(Box<PlayArgs>),
    /// То же, но шагает и нажимает агент через сокет.
    Steps(Box<PlayArgs>),
    /// Сыграть дважды и сравнить.
    Verify(VerifyArgs),
    /// Сравнить два готовых прогона.
    Compare(CompareArgs),
    /// Сверить прогон с журналом телефона.
    Reconcile(Box<ReconcileArgs>),
    /// Показать справку.
    Help,
}

/// Почему вызов неверный.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CliError {
    /// Неизвестный флаг.
    #[error("неизвестный аргумент «{0}»")]
    UnknownArgument(String),
    /// У флага нет значения.
    #[error("у флага {0} нет значения")]
    MissingValue(String),
    /// Лишнее слово при запуске приложения (команды принимает только `ctl`).
    #[error("лишний аргумент «{0}»: команды агента отправляет подкоманда ctl")]
    UnexpectedPositional(String),
    /// После `ctl` нет команды.
    #[error("после ctl нужна команда агента, например: ctl snapshot")]
    MissingCommand,
    /// Значение флага не из списка.
    #[error("у флага {flag} значение «{value}», а ждём {expected}")]
    BadValue {
        /// Флаг.
        flag: String,
        /// Что пришло.
        value: String,
        /// Что годится.
        expected: &'static str,
    },
    /// Сцена и файл устройства заданы вместе.
    #[error("--scene и --device вместе не задаются: в файле устройства сцена уже названа")]
    SceneAndDevice,
    /// Пошаговому прогону нечего играть.
    #[error("нужна сцена: --scene КАТАЛОГ или --device ФАЙЛ")]
    NoScene,
    /// `compare` ждёт ровно две папки.
    #[error("compare ждёт две папки прогонов: compare ПЕРВАЯ ВТОРАЯ")]
    CompareNeedsTwoRuns,
    /// Флаг имеет смысл только в другом режиме.
    #[error("флаг {flag} не подходит к {context}")]
    FlagNotApplicable {
        /// Флаг.
        flag: String,
        /// К чему не подходит.
        context: &'static str,
    },
}

/// Разбирает аргументы (без имени программы).
pub fn parse_invocation(args: &[String], defaults: &RepoDefaults) -> Result<Invocation, CliError> {
    match args.first().map(String::as_str) {
        Some("ctl") => parse_control(&args[1..]),
        Some("play") => parse_play(&args[1..], defaults).map(|play| Invocation::Play(Box::new(play))),
        Some("steps") => parse_play(&args[1..], defaults).map(|play| Invocation::Steps(Box::new(play))),
        Some("verify") => parse_verify(&args[1..], defaults).map(Invocation::Verify),
        Some("compare") => parse_compare(&args[1..], defaults).map(Invocation::Compare),
        Some("reconcile") => {
            parse_reconcile(&args[1..], defaults).map(|reconcile| Invocation::Reconcile(Box::new(reconcile)))
        }
        Some("--help" | "-h") => Ok(Invocation::Help),
        _ => parse_run(args, defaults),
    }
}

/// Берёт значение флага из следующего слова.
pub(crate) fn take_value<'args>(
    flag: &str,
    rest: &mut std::slice::Iter<'args, String>,
) -> Result<&'args String, CliError> {
    rest.next().ok_or_else(|| CliError::MissingValue(flag.to_owned()))
}

fn parse_run(args: &[String], defaults: &RepoDefaults) -> Result<Invocation, CliError> {
    let mut run = RunArgs {
        mode: RunMode::Window,
        data_root: DataRoot::Xdg,
        config_path: defaults.config_path.clone(),
        screen_profile_path: defaults.screen_profile_path.clone(),
        tool_config_path: defaults.tool_config_path.clone(),
        recorder_config_path: defaults.recorder_config_path.clone(),
        simulator: SimulatorArgs::default(),
    };
    let mut rest = args.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--help" | "-h" => return Ok(Invocation::Help),
            "--headless" => run.mode = RunMode::Headless,
            "--data-dir" => run.data_root = DataRoot::Explicit(PathBuf::from(take_value(argument, &mut rest)?)),
            "--config" => run.config_path = PathBuf::from(take_value(argument, &mut rest)?),
            "--screen-profile" => run.screen_profile_path = PathBuf::from(take_value(argument, &mut rest)?),
            "--recorder-config" => run.recorder_config_path = PathBuf::from(take_value(argument, &mut rest)?),
            "--scene" | "--device" => {
                let path = PathBuf::from(take_value(argument, &mut rest)?);
                let selection = if argument == "--scene" {
                    SceneSelection::Scene(path)
                } else {
                    SceneSelection::DeviceFile(path)
                };
                if run.simulator.selection.replace(selection).is_some() {
                    return Err(CliError::SceneAndDevice);
                }
            }
            "--scenes-root" => run.simulator.scenes_root = Some(PathBuf::from(take_value(argument, &mut rest)?)),
            "--repeat" => {
                run.simulator.repeat = Some(match take_value(argument, &mut rest)?.as_str() {
                    "on" => EndOfMaterial::Repeat,
                    "off" => EndOfMaterial::HoldLastFrame,
                    other => {
                        return Err(CliError::BadValue {
                            flag: argument.clone(),
                            value: other.to_owned(),
                            expected: "on или off",
                        });
                    }
                });
            }
            "--speed" => {
                let value = take_value(argument, &mut rest)?;
                run.simulator.pace = Some(parse_pace(value).map_err(|_| CliError::BadValue {
                    flag: argument.clone(),
                    value: value.clone(),
                    expected: "число больше нуля или max",
                })?);
            }
            "--socket" => {
                return Err(CliError::FlagNotApplicable {
                    flag: argument.clone(),
                    context: "запуску приложения (он нужен подкоманде ctl)",
                });
            }
            flag if flag.starts_with('-') => return Err(CliError::UnknownArgument(flag.to_owned())),
            word => return Err(CliError::UnexpectedPositional(word.to_owned())),
        }
    }
    Ok(Invocation::Run(run))
}

fn parse_control(args: &[String]) -> Result<Invocation, CliError> {
    let mut socket = None;
    let mut data_root = DataRoot::Xdg;
    let mut index = 0;
    // Флаги ctl стоят до команды: первое слово без «--» начинает команду, и всё после него — её аргументы
    // (в том числе то, что похоже на флаг: текст для text-enter).
    while let Some(argument) = args.get(index) {
        let value_of = |flag: &str| {
            args.get(index + 1)
                .map(PathBuf::from)
                .ok_or_else(|| CliError::MissingValue(flag.to_owned()))
        };
        match argument.as_str() {
            "--socket" => socket = Some(value_of(argument)?),
            "--data-dir" => data_root = DataRoot::Explicit(value_of(argument)?),
            flag if flag.starts_with("--") => return Err(CliError::UnknownArgument(flag.to_owned())),
            _ => break,
        }
        // Флаг и его значение.
        index += 2;
    }
    let command_words = &args[index..];
    if command_words.is_empty() {
        return Err(CliError::MissingCommand);
    }
    Ok(Invocation::Control(ControlArgs {
        socket,
        data_root,
        command_line: command_words.join(" "),
    }))
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
