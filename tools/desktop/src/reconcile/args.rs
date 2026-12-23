//! Разбор команды `reconcile`. Чистые функции: ни файлов, ни приложения.

use std::path::PathBuf;

use super::systems::SystemSelection;
use super::tolerances::TOLERANCES_FILE_NAME;
use crate::cli::{CliError, RepoDefaults, take_value};
use crate::stepped::args::{PlayArgs, ReferenceFrames, parse_play};

/// Откуда взять прогон порта.
#[derive(Debug, Clone, PartialEq)]
pub enum PortRun {
    /// Сыграть сцену и сверить получившуюся папку.
    Play(Box<PlayArgs>),
    /// Сверить готовую папку прогона.
    Ready {
        /// Сцена: имя или каталог.
        scene: PathBuf,
        /// Папка сцен; `None` — из конфига инструмента.
        scenes_root: Option<PathBuf>,
        /// Папка прогона.
        run_dir: PathBuf,
    },
}

/// Что сверить.
#[derive(Debug, Clone, PartialEq)]
pub struct ReconcileArgs {
    /// Прогон порта.
    pub port: PortRun,
    /// Куда записать JSON отчёта (он же всегда печатается в stdout).
    pub out: Option<PathBuf>,
    /// Какие системы сверять.
    pub systems: SystemSelection,
    /// Файл допусков.
    pub tolerances_path: PathBuf,
    /// Конфиг инструмента.
    pub tool_config_path: PathBuf,
}

/// Умолчания прогона сверки поверх умолчаний `play`: порт должен делать то же, что делал телефон.
///
/// Запись видео — по записанным «старт» и «стоп» (телефон без записи идёт другим маршрутом шага). Темп — «как на
/// телефоне» (E51): те же потери очереди и те же опоздания ответов; сцену без записей о темпе сверяют с
/// `--tempo even`.
const PHONE_DEFAULTS: [(&str, &str); 2] = [("--record", "scene"), ("--tempo", "phone")];

/// Значение `--systems`: имена через запятую. Существуют ли они, проверяется по файлу допусков при запуске.
fn named_systems(flag: &str, value: &str) -> Result<SystemSelection, CliError> {
    let names: Vec<String> = value.split(',').map(|name| name.trim().to_owned()).collect();
    if names.iter().any(String::is_empty) {
        return Err(CliError::BadValue {
            flag: flag.to_owned(),
            value: value.to_owned(),
            expected: "имена систем через запятую",
        });
    }
    Ok(SystemSelection::Only(names))
}

/// Разбирает аргументы `reconcile`: свои флаги забирает, остальные — флаги `play`.
pub fn parse_reconcile(args: &[String], defaults: &RepoDefaults) -> Result<ReconcileArgs, CliError> {
    let mut ready_run = None;
    let mut out = None;
    let mut tolerances_path = defaults.tool_config_path.with_file_name(TOLERANCES_FILE_NAME);
    let mut play_args = Vec::new();
    let mut systems = SystemSelection::All;
    let mut rest = args.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--run" => ready_run = Some(PathBuf::from(take_value(argument, &mut rest)?)),
            "--out" => out = Some(PathBuf::from(take_value(argument, &mut rest)?)),
            "--systems" => systems = named_systems(argument, take_value(argument, &mut rest)?)?,
            "--tolerances" => tolerances_path = PathBuf::from(take_value(argument, &mut rest)?),
            _ => play_args.push(argument.clone()),
        }
    }
    let port = match ready_run {
        Some(run_dir) => ready(&play_args, run_dir)?,
        None => {
            for (flag, value) in PHONE_DEFAULTS {
                if !play_args.iter().any(|argument| argument == flag) {
                    play_args.extend([flag.to_owned(), value.to_owned()]);
                }
            }
            let named_reference_frames = play_args.iter().any(|argument| argument == "--reference-frames");
            let mut play = parse_play(&play_args, defaults)?;
            // Картинки сверяются всегда, когда прогон может их снять: у сцены без эталонов это ничего не меняет.
            if !named_reference_frames && play.can_take_reference_frames() {
                play.reference_frames = ReferenceFrames::LikeScene;
            }
            if matches!(play.selection, crate::cli::SceneSelection::DeviceFile(_)) {
                return Err(CliError::FlagNotApplicable {
                    flag: "--device".to_owned(),
                    context: "reconcile: сверяется одна записанная сцена (--scene)",
                });
            }
            PortRun::Play(Box::new(play))
        }
    };
    Ok(ReconcileArgs {
        port,
        out,
        systems,
        tolerances_path,
        tool_config_path: defaults.tool_config_path.clone(),
    })
}

/// Готовый прогон: играть нечего, поэтому из флагов `play` годятся только сцена и папка сцен.
fn ready(args: &[String], run_dir: PathBuf) -> Result<PortRun, CliError> {
    let (mut scene, mut scenes_root) = (None, None);
    let mut rest = args.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--scene" => scene = Some(PathBuf::from(take_value(argument, &mut rest)?)),
            "--scenes-root" => scenes_root = Some(PathBuf::from(take_value(argument, &mut rest)?)),
            other => {
                return Err(CliError::FlagNotApplicable {
                    flag: other.to_owned(),
                    context: "reconcile --run: прогон уже сыгран",
                });
            }
        }
    }
    Ok(PortRun::Ready {
        scene: scene.ok_or(CliError::NoScene)?,
        scenes_root,
        run_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &str) -> Result<ReconcileArgs, CliError> {
        let args: Vec<String> = words.split(' ').map(str::to_owned).collect();
        parse_reconcile(&args, &RepoDefaults::from_repo_root(std::path::Path::new("/repo")))
    }

    #[test]
    fn playing_follows_the_phone_unless_told_otherwise() {
        use crate::stepped::args::{PhoneTempo, VideoRecord};
        let followed = |words: &str| match parse(words).expect("вызов верный").port {
            PortRun::Play(play) => (play.record, play.tempo),
            PortRun::Ready { .. } => unreachable!("прогон не готовый"),
        };
        assert_eq!(followed("--scene s"), (VideoRecord::AsInScene, PhoneTempo::Phone));
        assert_eq!(
            followed("--scene s --record whole --tempo even"),
            (VideoRecord::WholeRun, PhoneTempo::Even)
        );
    }

    #[test]
    fn a_ready_run_takes_no_play_flags() {
        let ready = parse("--scene s --run /r --out o.json").expect("вызов верный");
        assert_eq!(
            ready.port,
            PortRun::Ready {
                scene: "s".into(),
                scenes_root: None,
                run_dir: "/r".into()
            }
        );
        assert_eq!(ready.out, Some("o.json".into()));
        assert_eq!(
            ready.tolerances_path,
            PathBuf::from("/repo/tools/desktop/config/reconcile-tolerances.json")
        );
        assert!(matches!(
            parse("--scene s --run /r --layers none"),
            Err(CliError::FlagNotApplicable { .. })
        ));
        assert_eq!(parse("--run /r"), Err(CliError::NoScene));
    }
}
