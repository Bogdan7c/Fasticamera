//! Кадры-эталоны: у каждого записанного кадра пиксели на месте и сходятся с суммой из индекса.
//!
//! Эталоны не входят в годность записи сенсора как обязательная часть (их может не быть вовсе), но испорченный
//! байт в сцене — испорченный байт: сверка по нему дала бы ложную разницу.

use std::path::Path;

use super::report::Findings;
use crate::reference::ReferenceReader;
use crate::scene::error::SceneReadError;

pub(super) fn check_reference_frames(directory: &Path, findings: &mut Findings) -> Result<(), SceneReadError> {
    let reader = match ReferenceReader::open(directory) {
        Ok(Some(reader)) => reader,
        Ok(None) => return Ok(()),
        Err(error) => return findings.note(error),
    };
    for frame in reader.frames() {
        if let Err(error) = reader.read_pixels(frame) {
            findings.note(error)?;
        }
    }
    Ok(())
}
