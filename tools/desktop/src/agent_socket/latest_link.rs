//! Ссылка `<папка прогонов>/latest` → папка последнего запуска: `ctl` без `--socket` находит по ней сокет.
//!
//! Ссылка заменяется атомарно: сначала рядом создаётся временная, затем `rename` ставит её на место
//! (читатель видит либо старую, либо новую, но не «ссылки нет»). Цель ссылки относительная — имя папки прогона:
//! она лежит рядом, поэтому ссылка переживает перенос всей папки данных.

use std::path::{Path, PathBuf};

/// Имя ссылки на последний запуск.
pub const LATEST_LINK_NAME: &str = "latest";

/// Почему ссылку не удалось поставить.
#[derive(Debug, thiserror::Error)]
pub enum LatestLinkError {
    /// У папки прогона нет имени (корень или `..`).
    #[error("у папки прогона {0} нет имени: ссылку на неё не поставить")]
    NoRunName(PathBuf),
    /// Файловая система отказала.
    #[error("ссылка {link} на {target}: {source}")]
    Io {
        /// Где ссылка.
        link: PathBuf,
        /// На что.
        target: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
}

/// Поставленная ссылка. Хозяин снимает её при остановке ([`Self::retire`]).
#[derive(Debug)]
pub struct LatestLink {
    link_path: PathBuf,
    target: PathBuf,
}

impl LatestLink {
    /// Ставит `<runs_root>/latest` на папку прогона `run_dir`.
    pub fn publish(runs_root: &Path, run_dir: &Path) -> Result<Self, LatestLinkError> {
        let target = run_dir
            .file_name()
            .map(PathBuf::from)
            .ok_or_else(|| LatestLinkError::NoRunName(run_dir.to_path_buf()))?;
        let link_path = runs_root.join(LATEST_LINK_NAME);
        // Временное имя с номером процесса: два запуска в одно время не топчут друг друга.
        let temp_path = runs_root.join(format!("{LATEST_LINK_NAME}.{}.tmp", std::process::id()));
        let io_error = |source| LatestLinkError::Io {
            link: link_path.clone(),
            target: target.clone(),
            source,
        };
        // Остаток прошлой неудачной попытки с тем же номером процесса мешает `symlink`; его отсутствие — норма.
        match std::fs::remove_file(&temp_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(error)),
        }
        std::os::unix::fs::symlink(&target, &temp_path).map_err(io_error)?;
        std::fs::rename(&temp_path, &link_path).map_err(io_error)?;
        Ok(Self { link_path, target })
    }

    /// Куда ведёт ссылка (имя папки прогона).
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Снимает ссылку, если она всё ещё ведёт на наш запуск (за это время мог стартовать более новый: его
    /// ссылку не трогаем). Возвращает, снята ли ссылка.
    pub fn retire(self) -> Result<LinkRetirement, std::io::Error> {
        match std::fs::read_link(&self.link_path) {
            Ok(current) if current == self.target => {
                std::fs::remove_file(&self.link_path)?;
                Ok(LinkRetirement::Removed)
            }
            Ok(_) => Ok(LinkRetirement::TakenOverByNewerRun),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LinkRetirement::AlreadyGone),
            Err(error) => Err(error),
        }
    }
}

/// Что стало со ссылкой при остановке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRetirement {
    /// Ссылка была нашей и снята.
    Removed,
    /// Ссылку уже перехватил более новый запуск: оставлена ему.
    TakenOverByNewerRun,
    /// Ссылки уже нет.
    AlreadyGone,
}

#[cfg(test)]
#[path = "latest_link_tests.rs"]
mod tests;
