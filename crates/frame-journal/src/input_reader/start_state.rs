//! Состояние, с которым начался файл журнала и которое не вход.
//!
//! Повтору сцены оно нужно как начальное условие: записей-входов о нём нет, а в конфигурации сцены оно сохранено не
//! целиком. Читатель входов такие записи по-прежнему пропускает (E141); здесь разбирается ровно одна названная
//! запись, тела прочих не читаются.

use std::path::Path;
use std::time::Duration;

use super::{Envelope, InputReadError, journal_text};
use crate::record::{TransitionKind, WhiteStateCause, WhiteStateRecord};

/// С каким переходом была опубликована белая, когда начался файл журнала: из повтора `white_state` с причиной
/// `journal_file_start` (FR36). Ноль — «скачком». Наружу выходит только переход, а не вся запись движка.
///
/// `None` — журнал белую не повторял (слой 3A не писался) или она ещё не публиковалась.
pub fn read_white_transition_at_file_start(path: &Path) -> Result<Option<Duration>, InputReadError> {
    let io_error = |source| InputReadError::Io {
        path: path.display().to_string(),
        source,
    };
    let bytes = std::fs::read(path).map_err(io_error)?;
    let text = journal_text(&bytes).map_err(io_error)?;
    for (index, line) in text.lines().enumerate() {
        // Нечитаемые и оборванные строки считает читатель входов; здесь они просто не `white_state`.
        let Ok(envelope) = serde_json::from_str::<Envelope<'_>>(line) else {
            continue;
        };
        if envelope.k != "white_state" {
            continue;
        }
        let record: WhiteStateRecord = serde_json::from_str(line).map_err(|error| InputReadError::BadInputLine {
            line_number: index + 1,
            kind: envelope.k.to_string(),
            message: error.to_string(),
        })?;
        if record.cause == WhiteStateCause::JournalFileStart {
            return Ok(record.transition.map(|transition| match transition {
                TransitionKind::Immediate => Duration::ZERO,
                TransitionKind::Over { duration_ms } => Duration::from_millis(u64::from(duration_ms)),
            }));
        }
    }
    Ok(None)
}
