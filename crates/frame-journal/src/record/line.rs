//! Превращение записи очереди в строку файла: `{"t":...,"k":...,...}` + `\n`.

use serde::Serialize;

use super::{QueuedRecord, StampedRecord};

/// Строка файла: метка `t` и поля записи на одном уровне (`flatten`), без лишней вложенности.
#[derive(Serialize)]
struct JsonLine<'a> {
    t: u64,
    #[serde(flatten)]
    record: &'a QueuedRecord,
}

/// Дописывает в `out` одну строку JSON записи вместе с `\n`.
///
/// При ошибке сериализации `out` возвращается к прежней длине: в файл не попадёт обрывок строки.
pub(crate) fn append_json_line(stamped: &StampedRecord, out: &mut Vec<u8>) -> Result<(), serde_json::Error> {
    let start = out.len();
    let line = JsonLine {
        t: stamped.timestamp_ns,
        record: &stamped.record,
    };
    if let Err(error) = serde_json::to_writer(&mut *out, &line) {
        out.truncate(start);
        return Err(error);
    }
    out.push(b'\n');
    Ok(())
}
