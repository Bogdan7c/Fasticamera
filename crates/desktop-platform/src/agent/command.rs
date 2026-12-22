//! Команды агента настольной сборки: одна строка — одна команда (FR52: «агент сам смотрит экран и нажимает»).
//!
//! Координаты — в пикселях экрана телефона (1080×2412 у профиля владельца), как на снимке экрана: агент берёт
//! точку прямо со снимка. Длительности — в миллисекундах. Разбор — чистая функция без ввода-вывода: строку
//! читает транспорт (сокет инструмента), исполняет [`super::session::AgentSession`].
//!
//! ```text
//! snapshot                      снимок экрана (транспорт пишет его PNG-файлом)
//! tap X Y                       короткое нажатие мышью
//! press X Y MS                  удержание MS миллисекунд
//! drag X1 Y1 X2 Y2 MS           перетаскивание за MS миллисекунд
//! wheel X Y LINES               колесо у точки (щипок: LINES > 0 — развести пальцы)
//! key volume_up|volume_down MS  кнопка громкости, удержание MS
//! orientation portrait|landscape_left|landscape_right|upside_down
//! text-enter ТЕКСТ              ответ на открытое окно ввода (остаток строки — текст как есть)
//! text-cancel                   отмена окна ввода
//! permission granted|denied     разрешение камеры для следующего запроса
//! journal                       счётчики обращений к заглушкам
//! notices                       пометки источника кадров
//! playback                      где воспроизведение материала
//! restart                       играть материал сначала
//! repeat on|off                 повторять ли материал в конце
//! pause                         стоп-кадр: кадр материала повторяется, камера и приложение живут
//! resume                        продолжить материал со следующего кадра
//! step [N]                      сдвинуть стоп-кадр на N кадров вперёд (по умолчанию 1)
//! speed X|max                   темп: X — во сколько раз быстрее жизни, max — предельный
//! freeze                        остановить часы приложения совсем: кадры не подаются, сроки не истекают
//! unfreeze                      пустить часы дальше
//! step-exact                    на стоящих часах подать ровно один кадр, перенеся часы к его сроку
//! scenario ИМЯ                  сценарий приложения: ответ — итог и стадии
//! wait MS                       настоящая пауза (часы приложения тут ни при чём)
//! quit                          закончить сеанс агента
//! ```

use std::num::NonZeroU32;
use std::time::Duration;

use camera_source::{EndOfMaterial, PlaybackPace, SpeedFactor};
use shell_contract::orientation::DeviceOrientation;
use shell_contract::touch::SurfacePoint;

use crate::input::keys::DesktopKey;
use crate::stubs::commands::PermissionPolicy;

/// Предел длительности одной команды: защита от опечатки «press 0 0 999999999».
const MAX_COMMAND_DURATION: Duration = Duration::from_secs(60);

/// Команда агента.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentCommand {
    /// Снимок экрана.
    Snapshot,
    /// Короткое нажатие.
    Tap(SurfacePoint),
    /// Удержание.
    Press {
        /// Где.
        at: SurfacePoint,
        /// Сколько держать.
        hold: Duration,
    },
    /// Перетаскивание.
    Drag {
        /// Откуда.
        from: SurfacePoint,
        /// Куда.
        to: SurfacePoint,
        /// За сколько.
        duration: Duration,
    },
    /// Колесо мыши у точки (щипок вокруг неё).
    Wheel {
        /// Где курсор.
        at: SurfacePoint,
        /// Строк колеса: больше нуля — развести пальцы.
        lines: f32,
    },
    /// Кнопка громкости.
    VolumeKey {
        /// Какая (клавиша ПК, которая её заменяет).
        key: DesktopKey,
        /// Сколько держать.
        hold: Duration,
    },
    /// Поворот телефона.
    Orientation(DeviceOrientation),
    /// Ответ на открытое окно ввода.
    TextEnter(String),
    /// Отмена окна ввода.
    TextCancel,
    /// Разрешение камеры.
    Permission(PermissionPolicy),
    /// Счётчики журнала заглушек.
    Journal,
    /// Пометки источника.
    Notices,
    /// Где воспроизведение.
    Playback,
    /// Играть материал сначала.
    Restart,
    /// Что делать в конце материала.
    Repeat(EndOfMaterial),
    /// Стоп-кадр.
    Pause,
    /// Продолжить после стоп-кадра.
    Resume,
    /// Сдвинуть стоп-кадр на столько кадров вперёд.
    StepStill(NonZeroU32),
    /// Темп воспроизведения.
    Speed(PlaybackPace),
    /// Остановить часы.
    FreezeTime,
    /// Пустить часы.
    UnfreezeTime,
    /// Точный шаг на стоящих часах.
    StepExact,
    /// Наблюдающий сценарий приложения по имени.
    Scenario(String),
    /// Настоящая пауза.
    Wait(Duration),
    /// Конец сеанса.
    Quit,
}

/// Строка не разобрана: причина называет, что именно не так.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandParseError {
    /// Пустая строка.
    #[error("пустая команда")]
    Empty,
    /// Неизвестное слово команды.
    #[error("неизвестная команда «{0}»")]
    Unknown(String),
    /// Не то число аргументов.
    #[error("команда «{command}» ждёт: {usage}")]
    Usage {
        /// Команда.
        command: &'static str,
        /// Как правильно.
        usage: &'static str,
    },
    /// Аргумент не разобран.
    #[error("аргумент «{value}» команды «{command}»: {reason}")]
    Argument {
        /// Команда.
        command: &'static str,
        /// Что пришло.
        value: String,
        /// Почему не годится.
        reason: &'static str,
    },
}

impl AgentCommand {
    /// Разбирает строку команды.
    pub fn parse(line: &str) -> Result<Self, CommandParseError> {
        let line = line.trim();
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let args: Vec<&str> = rest.split_whitespace().collect();
        match word {
            "" => Err(CommandParseError::Empty),
            "snapshot" => no_args("snapshot", &args).map(|()| Self::Snapshot),
            "tap" => {
                let [x, y] = exact::<2>("tap", "tap X Y", &args)?;
                Ok(Self::Tap(point("tap", x, y)?))
            }
            "press" => {
                let [x, y, hold] = exact::<3>("press", "press X Y MS", &args)?;
                Ok(Self::Press {
                    at: point("press", x, y)?,
                    hold: millis("press", hold)?,
                })
            }
            "drag" => {
                let [x1, y1, x2, y2, duration] = exact::<5>("drag", "drag X1 Y1 X2 Y2 MS", &args)?;
                Ok(Self::Drag {
                    from: point("drag", x1, y1)?,
                    to: point("drag", x2, y2)?,
                    duration: millis("drag", duration)?,
                })
            }
            "wheel" => {
                let [x, y, lines] = exact::<3>("wheel", "wheel X Y LINES", &args)?;
                let lines = number("wheel", lines)?;
                if lines.abs() < f32::EPSILON {
                    return Err(argument("wheel", "0", "ноль строк колеса — не жест"));
                }
                Ok(Self::Wheel {
                    at: point("wheel", x, y)?,
                    lines,
                })
            }
            "key" => {
                let [name, hold] = exact::<2>("key", "key volume_up|volume_down MS", &args)?;
                let key = match name {
                    "volume_up" => DesktopKey::PageUp,
                    "volume_down" => DesktopKey::PageDown,
                    other => return Err(argument("key", other, "ждём volume_up или volume_down")),
                };
                Ok(Self::VolumeKey {
                    key,
                    hold: millis("key", hold)?,
                })
            }
            "orientation" => {
                let [name] = exact::<1>(
                    "orientation",
                    "orientation portrait|landscape_left|landscape_right|upside_down",
                    &args,
                )?;
                let orientation = match name {
                    "portrait" => DeviceOrientation::Portrait,
                    "landscape_left" => DeviceOrientation::LandscapeLeft,
                    "landscape_right" => DeviceOrientation::LandscapeRight,
                    "upside_down" => DeviceOrientation::PortraitUpsideDown,
                    other => return Err(argument("orientation", other, "неизвестная ориентация")),
                };
                Ok(Self::Orientation(orientation))
            }
            // Текст — остаток строки как есть (с пробелами внутри): имя пресета может быть из нескольких слов.
            "text-enter" => Ok(Self::TextEnter(rest.trim().to_owned())),
            "text-cancel" => no_args("text-cancel", &args).map(|()| Self::TextCancel),
            "permission" => {
                let [name] = exact::<1>("permission", "permission granted|denied", &args)?;
                match name {
                    "granted" => Ok(Self::Permission(PermissionPolicy::Granted)),
                    "denied" => Ok(Self::Permission(PermissionPolicy::Denied)),
                    other => Err(argument("permission", other, "ждём granted или denied")),
                }
            }
            "journal" => no_args("journal", &args).map(|()| Self::Journal),
            "notices" => no_args("notices", &args).map(|()| Self::Notices),
            "playback" => no_args("playback", &args).map(|()| Self::Playback),
            "restart" => no_args("restart", &args).map(|()| Self::Restart),
            "repeat" => {
                let [mode] = exact::<1>("repeat", "repeat on|off", &args)?;
                match mode {
                    "on" => Ok(Self::Repeat(EndOfMaterial::Repeat)),
                    "off" => Ok(Self::Repeat(EndOfMaterial::HoldLastFrame)),
                    other => Err(argument("repeat", other, "ждём on или off")),
                }
            }
            "pause" => no_args("pause", &args).map(|()| Self::Pause),
            "resume" => no_args("resume", &args).map(|()| Self::Resume),
            "step" => Ok(Self::StepStill(step_count(&args)?)),
            "speed" => {
                let [pace] = exact::<1>("speed", "speed X|max", &args)?;
                parse_pace(pace).map(Self::Speed)
            }
            "freeze" => no_args("freeze", &args).map(|()| Self::FreezeTime),
            "unfreeze" => no_args("unfreeze", &args).map(|()| Self::UnfreezeTime),
            "step-exact" => no_args("step-exact", &args).map(|()| Self::StepExact),
            "scenario" => {
                let [name] = exact::<1>("scenario", "scenario ИМЯ", &args)?;
                Ok(Self::Scenario(name.to_owned()))
            }
            "wait" => {
                let [duration] = exact::<1>("wait", "wait MS", &args)?;
                Ok(Self::Wait(millis("wait", duration)?))
            }
            "quit" => no_args("quit", &args).map(|()| Self::Quit),
            other => Err(CommandParseError::Unknown(other.to_owned())),
        }
    }
}

/// Темп словами команды и флага запуска: множитель (`0.25`, `4`) или `max` — предельный. Пределы множителя
/// проверяет источник: у каждого они свои.
pub fn parse_pace(text: &str) -> Result<PlaybackPace, CommandParseError> {
    if text == "max" {
        return Ok(PlaybackPace::Unlimited);
    }
    text.parse::<f64>()
        .ok()
        .and_then(|factor| SpeedFactor::new(factor).ok())
        .map(PlaybackPace::Speed)
        .ok_or_else(|| argument("speed", text, "ждём число больше нуля или max"))
}

/// Число кадров шага: без аргумента — один.
fn step_count(args: &[&str]) -> Result<NonZeroU32, CommandParseError> {
    match args {
        [] => Ok(NonZeroU32::MIN),
        [frames] => frames
            .parse::<NonZeroU32>()
            .map_err(|_| argument("step", frames, "ждём целое число кадров от 1")),
        _ => Err(CommandParseError::Usage {
            command: "step",
            usage: "step [N]",
        }),
    }
}

fn no_args(command: &'static str, args: &[&str]) -> Result<(), CommandParseError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(CommandParseError::Usage {
            command,
            usage: "без аргументов",
        })
    }
}

fn exact<'line, const N: usize>(
    command: &'static str,
    usage: &'static str,
    args: &[&'line str],
) -> Result<[&'line str; N], CommandParseError> {
    <[&str; N]>::try_from(args).map_err(|_| CommandParseError::Usage { command, usage })
}

fn argument(command: &'static str, value: &str, reason: &'static str) -> CommandParseError {
    CommandParseError::Argument {
        command,
        value: value.to_owned(),
        reason,
    }
}

fn number(command: &'static str, text: &str) -> Result<f32, CommandParseError> {
    match text.parse::<f32>() {
        Ok(value) if value.is_finite() => Ok(value),
        _ => Err(argument(command, text, "не конечное число")),
    }
}

fn point(command: &'static str, x: &str, y: &str) -> Result<SurfacePoint, CommandParseError> {
    let x_px = number(command, x)?;
    let y_px = number(command, y)?;
    if x_px < 0.0 || y_px < 0.0 {
        return Err(argument(
            command,
            if x_px < 0.0 { x } else { y },
            "координата меньше нуля",
        ));
    }
    Ok(SurfacePoint { x_px, y_px })
}

fn millis(command: &'static str, text: &str) -> Result<Duration, CommandParseError> {
    let value: u64 = text
        .parse()
        .map_err(|_| argument(command, text, "ждём целое число миллисекунд"))?;
    let duration = Duration::from_millis(value);
    if duration > MAX_COMMAND_DURATION {
        return Err(argument(command, text, "длиннее минуты"));
    }
    Ok(duration)
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
