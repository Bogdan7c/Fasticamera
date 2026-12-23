//! Сверка «журнал телефона ↔ прогон порта» (`sim-11`): порт ведёт себя как телефон?
//!
//! # Что делает
//! Берёт сцену (её журнал — решения телефона) и готовую папку прогона, сопоставляет кадры по `replay.jsonl`
//! (`sensor_ns` сцены ↔ `pc_ns` прогона; сдвиг меняется между отрезками) и по каждой системе говорит: сошлась,
//! разошлась, нечем сверять, несравнимо или объяснена пределом ПК.
//!
//! # Инварианты
//! * решения телефона порту не передаются никогда (E92): читатель журнала (`journal`) закрыт в этом модуле, а
//!   зовётся он только для готовой папки прогона — после того как прогон кончился;
//! * вердикт — с границы разгона; расхождения внутри разгона считаются отдельно (FR85);
//! * кадры после дыры рекордера несравнимы; кадр, потерянный камерой, сравнимости не портит;
//! * «не смогли прочитать» — отказ с кодом 2, а не «сошлось».
//!
//! Модули: [`args`] — командная строка; [`command`] — прогон и сверка; `journal`, `material` — ввод;
//! `systems`, `timeline`, `fields`, `compare`, `versions`, `references` (картинки) — сравнение;
//! `aggregate` — допуски на целое, `model_rule` — правило выбора модели шумодава; [`report`] и `text` — итог и таблица;
//! [`tolerances`] — файл допусков.

mod aggregate;
pub mod args;
pub mod command;
mod compare;
mod completeness;
mod fields;
mod journal;
mod material;
mod model_rule;
mod references;
pub mod report;
mod stages;
mod systems;
mod tail;
mod text;
mod timeline;
pub mod tolerances;
mod versions;

use std::path::Path;

use scene_inputs::{ConfigPart, SceneCompletion, SceneEnding, SceneInputs};

pub use aggregate::SceneReference;
pub use model_rule::{ModelRuleReport, Threshold};
pub use references::{ReferencesReport, ReferencesVerdict};
pub use report::{Gap, Outcome, ReconcileReport, Side, SystemReport, SystemVerdict};
pub use systems::SystemSelection;
pub use text::text_table;
pub use tolerances::Tolerances;

use crate::host::REPLAY_JOURNAL_NAME;
use crate::stepped::preparation::RUN_JOURNAL_FILE_NAME;

/// Хвост имени журнала в каталоге сцены.
const SCENE_JOURNAL_SUFFIX: &str = ".journal.jsonl";

/// Сверяет готовую папку прогона с журналом сцены.
///
/// # Errors
/// Текст причины: сцена, журнал или прогон не читаются либо прогон играл другую сцену.
pub fn reconcile_run(
    scene_dir: &Path,
    run_dir: &Path,
    tolerances: &Tolerances,
    selection: &SystemSelection,
) -> Result<ReconcileReport, String> {
    check_selection(selection, tolerances)?;
    let scene = SceneInputs::open(scene_dir).map_err(|error| format!("сцена не открывается: {error}"))?;
    let frames = material::SceneFrames::of(&scene)?;
    let replay = material::Replay::read(&run_dir.join(REPLAY_JOURNAL_NAME))?;
    let scene_id = &scene.brief().scene_id;
    if !replay.scenes.iter().any(|played| played == scene_id) {
        return Err(format!(
            "прогон {} играл не эту сцену ({:?}, а нужна {scene_id})",
            run_dir.display(),
            replay.scenes
        ));
    }
    let phone = journal::read(&scene_journal(scene_dir)?)?;
    let port = journal::read(&run_dir.join(RUN_JOURNAL_FILE_NAME))?;
    let scene_versions = versions_of(&scene)?;
    let build_versions = versions::of_this_build()?;
    let comparison = compare::compare(
        &compare::CompareInput {
            scene: &frames,
            replay: &replay,
            phone: &phone,
            port: &port,
            scene_versions: &scene_versions,
            build_versions: &build_versions,
            selection,
        },
        tolerances,
    );
    let mut notes = Vec::new();
    for (side, log) in [("телефон", &phone), ("порт", &port)] {
        notes.extend(log.warnings.iter().map(|warning| format!("{side}: {warning}")));
    }
    if phone.schema != port.schema {
        notes.push(format!(
            "схемы журналов разные (телефон {:?}, порт {:?}): сцена снята другой сборкой, часть полей может \
             отличаться из-за этого",
            phone.schema, port.schema
        ));
    }
    if let SceneCompletion::Ended {
        ending: SceneEnding::RecorderLost { reason, .. },
        ..
    } = scene.completion()
    {
        notes.push(format!("сцена кончилась потерей кадра рекордером ({reason:?})"));
    }
    // Картинки телефона порту не видны: сверяются после прогона, как и журнал.
    let reference_frames = references::compare_reference_frames(
        scene_dir,
        run_dir,
        &references::ComparableFrames {
            sensor_ns: &frames.sensor_ns,
            first_useful: comparison.warm_up_boundary,
            hole_from: comparison.recorder_hole_from,
            model_consequences: &comparison.model_rule.consequences,
        },
        &tolerances.reference_frames,
    );
    let gaps = completeness::gaps(&comparison, &tolerances.required_systems, &reference_frames);
    Ok(ReconcileReport {
        scene: scene_dir.to_owned(),
        run_dir: run_dir.to_owned(),
        outcome: Outcome::of(&comparison.systems, &reference_frames.verdict, &gaps),
        scene_frames: frames.sensor_ns.len(),
        paired_frames: comparison.paired_frames,
        warm_up_boundary: comparison.warm_up_boundary,
        recorder_hole_from: comparison.recorder_hole_from,
        notes,
        systems: comparison.systems,
        reference_frames,
        gaps,
        scene_tail: comparison.scene_tail,
        phone_tail: comparison.phone_tail,
        model_rule: comparison.model_rule,
        excluded_systems: selection.excluded(&tolerances.required_systems),
    })
}

/// Незнакомое имя в `--systems` — ошибка вызова: опечатка молча сузила бы сверку.
///
/// # Errors
/// Текст с названным именем и списком известных.
pub fn check_selection(selection: &SystemSelection, tolerances: &Tolerances) -> Result<(), String> {
    match selection.unknown_name(&tolerances.required_systems) {
        None => Ok(()),
        Some(name) => Err(format!(
            "--systems: системы «{name}» нет; известны: {}",
            tolerances.required_systems.join(", ")
        )),
    }
}

/// Единственный журнал в каталоге сцены.
fn scene_journal(scene_dir: &Path) -> Result<std::path::PathBuf, String> {
    let failed = |error: std::io::Error| format!("каталог сцены {} не читается: {error}", scene_dir.display());
    let mut journals = Vec::new();
    for entry in std::fs::read_dir(scene_dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if entry.file_name().to_string_lossy().ends_with(SCENE_JOURNAL_SUFFIX) {
            journals.push(entry.path());
        }
    }
    match journals.as_slice() {
        [journal] => Ok(journal.clone()),
        [] => Err(format!(
            "в сцене {} нет журнала телефона: сверять не с чем",
            scene_dir.display()
        )),
        _ => Err(format!("в сцене {} несколько журналов", scene_dir.display())),
    }
}

/// Номера версий из сцены; у старой сцены части `versions` нет — номеров тоже.
fn versions_of(scene: &SceneInputs) -> Result<versions::Numbers, String> {
    let Some(part) = scene
        .config_text(&ConfigPart::Versions)
        .map_err(|error| format!("часть versions сцены: {error}"))?
    else {
        return Ok(versions::Numbers::new());
    };
    let text = std::str::from_utf8(&part.bytes).map_err(|error| format!("часть versions сцены: {error}"))?;
    versions::of_scene(text)
}

#[cfg(test)]
mod boundary_tests {
    use std::path::Path;

    /// Кто вне модуля вправе о нём знать: только разбор командной строки и точка входа.
    const ENTRY_POINTS: [&str; 3] = ["cli.rs", "main.rs", "lib.rs"];

    fn sources_naming_reconcile(directory: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).expect("папка исходников") {
            let path = entry.expect("запись папки").path();
            let name = path.file_name().expect("имя").to_string_lossy().into_owned();
            if path.is_dir() && name != "reconcile" {
                sources_naming_reconcile(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && !ENTRY_POINTS.contains(&name.as_str())
                && std::fs::read_to_string(&path)
                    .expect("исходник")
                    .contains("reconcile::")
            {
                found.push(name);
            }
        }
    }

    /// Решения телефона порту не передаются (E92): ни прогон, ни симулятор, ни окно не видят модуль сверки.
    #[test]
    fn nothing_that_drives_the_port_can_reach_the_phone_journal_reader() {
        let mut found = Vec::new();
        sources_naming_reconcile(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert_eq!(found, Vec::<String>::new());
    }
}
