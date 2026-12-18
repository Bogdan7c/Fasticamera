//! Манифест сцены на диске: начальное содержание, атомарная запись и печать журнала.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use super::audio_line::AudioTrackSummary;
use super::error::{SceneReadError, SceneWriteError};
use super::files::{ScenePlace, is_plain_file_name};
use super::manifest::{
    DataSync, FileSeal, JournalLink, SCENE_FORMAT_VERSION, SceneCounters, SceneManifest, SceneOutcome,
};
use super::memory::SceneMemory;
use super::recording::{JournalAtClosing, SceneStart};
use super::warm_up::{WarmUpEnd, WarmUpRecord};
use crate::crc32c::Crc32c;
use crate::durable::replace_file_atomically;
use crate::format_version::probe_version;
use crate::manifest::FORMAT_MARKER;
use crate::place::{MANIFEST_FILE_NAME, MANIFEST_TEMP_FILE_NAME};
use crate::sealed_json::{Checksum, JsonStyle, check_seal, looks_sealed, seal};

/// Сколько читается за раз при подсчёте суммы файла.
const CHECKSUM_CHUNK_BYTES: usize = 64 * 1024;

/// Манифест, с которым сцена начинается: без итога и без сегментов.
pub(super) fn initial_manifest(start: SceneStart) -> SceneManifest {
    SceneManifest {
        format: FORMAT_MARKER.to_owned(),
        version: SCENE_FORMAT_VERSION,
        scene_id: start.scene_id,
        origin: start.origin,
        environment: start.environment,
        build_revision: start.build_revision,
        started: start.started,
        start_facts: start.start_facts,
        limits: start.limits,
        warm_up: WarmUpRecord {
            duration_nanos: start.warm_up.duration_nanos,
            ends: WarmUpEnd::NotReached,
        },
        memory: SceneMemory::NotRecorded,
        outcome: SceneOutcome::InProgress,
        end_facts: None,
        data_sync: DataSync::NotFinished,
        counters: SceneCounters::default(),
        segments: Vec::new(),
        sensors: Vec::new(),
        audio: AudioTrackSummary::default(),
        cameras: Vec::new(),
        config: Vec::new(),
        journal: JournalLink::Missing {
            reason: "сцена не закрыта".to_owned(),
        },
        files: Vec::new(),
    }
}

/// Пишет запечатанный манифест атомарно.
pub(super) fn write_manifest(directory: &Path, manifest: &SceneManifest) -> Result<(), SceneWriteError> {
    let place = || ScenePlace::whole(MANIFEST_FILE_NAME);
    let text =
        seal(manifest, JsonStyle::Document).map_err(|source| SceneWriteError::Serialize { place: place(), source })?;
    replace_file_atomically(directory, MANIFEST_TEMP_FILE_NAME, MANIFEST_FILE_NAME, &text)
        .map_err(|source| SceneWriteError::from_io(place(), source))
}

/// Манифест с диска: версия уже известна, содержание ещё не разобрано.
#[derive(Debug)]
pub(super) struct ManifestText {
    pub version: u32,
    pub text: Vec<u8>,
}

/// Читает манифест любой версии. Печать проверяется РАНЬШЕ версии: испорченная цифра версии — это порча, а не
/// «слишком новый формат».
pub(super) fn read_manifest_text(directory: &Path) -> Result<ManifestText, SceneReadError> {
    let place = || ScenePlace::whole(MANIFEST_FILE_NAME);
    let mut text =
        std::fs::read(directory.join(MANIFEST_FILE_NAME)).map_err(|source| SceneReadError::io(place(), source))?;
    if text.last() == Some(&b'\n') {
        text.pop();
    }
    if looks_sealed(&text) {
        check_seal(&text).map_err(|error| SceneReadError::unseal(place(), &error))?;
    }
    Ok(ManifestText {
        version: probe_version(&text)?,
        text,
    })
}

/// Считает печать журнала. Нечитаемый журнал не отнимает сцену: кадры целы, а причина остаётся в манифесте.
pub(super) fn link_journal(directory: &Path, journal: JournalAtClosing) -> JournalLink {
    let file_name = match journal {
        JournalAtClosing::InSceneDirectory { file_name } => file_name,
        JournalAtClosing::Missing { reason } => return JournalLink::Missing { reason },
    };
    if !is_plain_file_name(&file_name) {
        return JournalLink::Missing {
            reason: format!("«{file_name}» — не имя файла в каталоге сцены"),
        };
    }
    match seal_file(directory, &file_name) {
        Ok(file) => JournalLink::Linked { file },
        Err(error) => JournalLink::Missing {
            reason: format!("{file_name}: {error}"),
        },
    }
}

/// Длина и сумма файла, читая его окном.
pub(super) fn seal_file(directory: &Path, name: &str) -> io::Result<FileSeal> {
    let mut file = File::open(directory.join(name))?;
    let mut chunk = vec![0u8; CHECKSUM_CHUNK_BYTES];
    let mut crc = Crc32c::new();
    let mut bytes = 0u64;
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        crc.update(&chunk[..read]);
        bytes += read as u64;
    }
    Ok(FileSeal {
        name: name.to_owned(),
        bytes,
        crc32c: Checksum(crc.finalize()),
    })
}
