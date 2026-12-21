//! Журнал оборванной сцены: связи с ним в манифесте нет, поэтому он ищется в каталоге по правилу формата.
//!
//! Правило. Журнал сцены лежит в её каталоге (E85) и называется `<номер сцены>.journal.jsonl`, где номер сцены —
//! тот же `scene_id`, что стоит в начальном манифесте (приложение берёт оба из одного места). Поэтому:
//! 1. если есть файл с точным именем `<scene_id>.journal.jsonl`, это он: точное имя надёжнее маски, и случайный
//!    посторонний `*.journal.jsonl` рядом ничего не ломает;
//! 2. иначе подходит любой файл с хвостом `.journal.jsonl` (формат не запрещает приложению назвать журнал иначе);
//!    такой файл должен быть ровно один: ноль — журнала нет, больше одного — ошибка «неоднозначно», выбирать
//!    наугад из входов порта нельзя.

use std::path::{Path, PathBuf};

use super::SceneReadError;
use crate::scene::files::{JOURNAL_FILE_SUFFIX, ScenePlace};

/// Путь к журналу оборванной сцены; `None` — журнала в каталоге нет.
pub(super) fn find_unsealed_journal(directory: &Path, scene_id: &str) -> Result<Option<PathBuf>, SceneReadError> {
    let exact_name = format!("{scene_id}{JOURNAL_FILE_SUFFIX}");
    let whole_directory = |source| SceneReadError::io(ScenePlace::whole("."), source);
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(whole_directory)? {
        let file_name = entry.map_err(whole_directory)?.file_name();
        let Some(file) = file_name.to_str() else { continue };
        if file == exact_name {
            return Ok(Some(directory.join(file)));
        }
        if file.ends_with(JOURNAL_FILE_SUFFIX) {
            candidates.push(file.to_owned());
        }
    }
    // Порядок каталога не определён: имена в ошибке идут по алфавиту, чтобы сообщение не плавало.
    candidates.sort();
    match candidates.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(directory.join(only))),
        _ => Err(SceneReadError::JournalAmbiguous { files: candidates }),
    }
}
