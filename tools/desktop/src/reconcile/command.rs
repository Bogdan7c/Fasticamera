//! Команда `reconcile` целиком: прогон (если он не готов) → сверка → таблица и JSON.

use std::path::{Path, PathBuf};

use super::args::{PortRun, ReconcileArgs};
use super::{Tolerances, check_selection, reconcile_run, text_table};
use crate::cli::SceneSelection;
use crate::simulator::plan::resolve_scene;
use crate::simulator::settings::ToolConfig;
use crate::stepped::commands::CommandAnswer;
use crate::stepped::play::play;

/// `reconcile`: код 0 — сверено всё и сошлось, 1 — разошлось, 2 — сверено частично, сверить нельзя или ошибка.
pub fn run_reconcile(args: &ReconcileArgs) -> CommandAnswer {
    // Допуски проверяются до прогона: опечатка в них не должна стоить минуты проигрывания.
    let tolerances = Tolerances::load(&args.tolerances_path)?;
    check_selection(&args.systems, &tolerances)?;
    let config = ToolConfig::load(&args.tool_config_path)?;
    let (scene_dir, run_dir) = match &args.port {
        PortRun::Ready {
            scene,
            scenes_root,
            run_dir,
        } => (
            scene_directory(scene, scenes_root.as_deref(), &config)?,
            run_dir.clone(),
        ),
        PortRun::Play(play_args) => {
            let SceneSelection::Scene(scene) = &play_args.selection else {
                return Err("reconcile играет только записанную сцену (--scene)".into());
            };
            let scene_dir = scene_directory(scene, play_args.scenes_root.as_deref(), &config)?;
            crate::logging::install_from_config(&play_args.config_path)?;
            let summary = play(play_args)?;
            if !summary.stop_problems.is_empty() {
                return Err(format!("прогон остановился не штатно: {:?}", summary.stop_problems).into());
            }
            (scene_dir, summary.run_dir)
        }
    };
    // Журнал телефона открывается только здесь, когда прогон порта уже записан и закрыт (E92).
    let report = reconcile_run(&scene_dir, &run_dir, &tolerances, &args.systems)?;
    eprint!("{}", text_table(&report));
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(out) = &args.out {
        std::fs::write(out, &json).map_err(|error| format!("отчёт {} не записан: {error}", out.display()))?;
    }
    Ok((json, report.outcome.exit_code()))
}

/// Каталог сцены по имени или пути, как у `play`.
fn scene_directory(
    scene: &Path,
    scenes_root: Option<&Path>,
    config: &ToolConfig,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let root = match scenes_root {
        Some(root) => root.to_owned(),
        None => config.scenes_root(home.as_deref())?,
    };
    Ok(resolve_scene(
        &scene.to_string_lossy(),
        &root,
        &std::env::current_dir()?,
    ))
}
