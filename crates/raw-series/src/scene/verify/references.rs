//! Ссылки манифеста на кадры: конец разгона и сбросы памяти обязаны называть кадры, которые есть в сцене.
//!
//! Писатель при записи сверяет только конец разгона и то лишь по списку записанных кадров своей сессии, а сбросы
//! памяти не сверяет вовсе: рендер сбрасывает память раньше, чем рекордер записывает кадр. Окончательно сверяет
//! проверка по готовой сцене: пустая ссылка конца разгона — проблема (сцена негодна), пустая ссылка сброса —
//! предупреждение.

use camera_contract::capture_result::SensorTimestamp;

use super::report::{Findings, SceneProblem, SceneVerifyWarning};
use crate::place::MANIFEST_FILE_NAME;
use crate::scene::error::SceneReadError;
use crate::scene::files::ScenePlace;
use crate::scene::memory::{MemoryReset, SceneFrameRef};
use crate::scene::reader::{FrameQuery, SceneReader};

pub(super) fn check_frame_references(reader: &mut SceneReader, findings: &mut Findings) -> Result<(), SceneReadError> {
    let facts = reader.facts();
    let resets: Vec<MemoryReset> = facts.memory.resets().to_vec();
    let warm_up_end = facts.warm_up.end_frame();
    // Конец разгона писатель принимает только по записанному кадру: пустая ссылка — порча или чужая правка.
    if let Some(frame) = warm_up_end {
        match problem_with_reference(reader, &frame) {
            Ok(None) => {}
            Ok(Some(detail)) => findings.problems.push(SceneProblem::Disagreement {
                place: ScenePlace::whole(MANIFEST_FILE_NAME),
                detail: format!("конец разгона: {detail}"),
            }),
            Err(error) => findings.note(error)?,
        }
    }
    // Сброс памяти писатель не сверяет (рендер сбрасывает раньше записи кадра), поэтому здесь — предупреждение.
    for reset in resets {
        match problem_with_reference(reader, &reset.frame) {
            Ok(None) => {}
            Ok(Some(detail)) => findings.warnings.push(SceneVerifyWarning::MemoryResetFrameNotInScene {
                owner: reset.owner.to_string(),
                detail,
            }),
            // Порчу файлов кадров уже назвали проходы по потокам: ссылку по такому кадру не проверить.
            Err(error) => findings.note(error)?,
        }
    }
    Ok(())
}

/// Чем ссылка плоха; `None` — кадр есть и метка его.
fn problem_with_reference(
    reader: &mut SceneReader,
    reference: &SceneFrameRef,
) -> Result<Option<String>, SceneReadError> {
    let found = match reader.find_frame(reference.stream, FrameQuery::Sequence(reference.sequence)) {
        Ok(found) => found,
        Err(SceneReadError::StreamAbsent { stream }) => return Ok(Some(format!("потока {stream} в сцене нет"))),
        Err(error) => return Err(error),
    };
    let Some(index) = found else {
        return Ok(Some(format!(
            "кадра {} потока {} в сцене нет",
            reference.sequence.0, reference.stream
        )));
    };
    let frame = reader.frame(reference.stream, index)?;
    let actual: SensorTimestamp = frame.passport.sensor_timestamp;
    Ok((actual != reference.sensor_timestamp).then(|| {
        format!(
            "у кадра {} потока {} метка {}, а в ссылке {}",
            reference.sequence.0,
            reference.stream,
            actual.as_nanos(),
            reference.sensor_timestamp.as_nanos()
        )
    }))
}
