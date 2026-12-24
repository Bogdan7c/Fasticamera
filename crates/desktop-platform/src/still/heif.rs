//! Настоящий HEIC на ПК: программа `heif-enc` из libheif отдельным процессом.
//!
//! Кодера с входной поверхностью, как на телефоне, здесь нет: сервис берёт готовые пиксели
//! ([`HeifAvailability::EncodesPixels`]). Картинка идёт программе файлом PNG во временной папке (своей на каждый
//! снимок, закрытой от других пользователей), результат читается оттуда же, папка убирается при любом исходе.
//!
//! Что в файле: поворот — свойство `irot` (пиксели не вращаются, как у телефона), Exif — из PNG, цвет — профиль
//! sRGB плюс `nclx` (матрица BT.601, полный диапазон, передаточная функция sRGB), чтобы декодеры, читающие только
//! одно из двух, поняли цвет одинаково. Нет программы — доска пометок говорит, чего не хватает, а служба пишет
//! JPEG; сбой самой программы — отказ снимка с причиной, как при сбое сжатия JPEG.

use std::fs;
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use android_shell::still_encode_input::{exif_block_from_tiff, prepare_heif_request};
use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind};
use shell_contract::still_media::{
    EncodeError, HeifAvailability, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, PendingMedia,
};

use super::heif_config::DesktopStillConfig;
use super::png_input::write_png_input;
use super::process::{RunError, run_with_limit};
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Ключ пометки о замене формата.
pub const HEIF_NOTICE_KEY: &str = "still.heif";

/// Сколько имён временной папки пробовать, если прежние заняты остатками чужого запуска.
const SCRATCH_ATTEMPTS: u32 = 32;

/// Цвет HEIC в свойстве `nclx`: первичные цвета BT.709 и передаточная функция sRGB, матрица BT.601, полный
/// диапазон — то, в чём программа и переводит RGB в яркость и цветность.
const SRGB_NCLX_ARGUMENTS: [&str; 9] = [
    "--enable-two-colr-boxes",
    "--colour_primaries",
    "1",
    "--transfer_characteristic",
    "13",
    "--matrix_coefficients",
    "6",
    "--full_range_flag",
    "1",
];

/// `HeifEncoderService` настольной сборки поверх `heif-enc`.
pub struct DesktopHeifEncoder {
    journal: RunJournal,
    notices: Option<NoticeBoard>,
    config: DesktopStillConfig,
}

impl DesktopHeifEncoder {
    /// `config` уже проверен ([`DesktopStillConfig::validate`]).
    pub fn new(journal: RunJournal, config: DesktopStillConfig) -> Self {
        Self {
            journal,
            notices: None,
            config,
        }
    }

    /// Доска пометок источника: без неё замена формата видна только в журнале прогона.
    #[must_use]
    pub fn with_notices(mut self, notices: NoticeBoard) -> Self {
        self.notices = Some(notices);
        self
    }

    /// Запускается ли программа. Код выхода не проверяется: сломанная программа честно откажет на снимке.
    fn probe(&self) -> Result<(), String> {
        let mut command = Command::new(&self.config.heif_enc_program);
        command.arg("--version");
        let program = self.config.heif_enc_program.display();
        match run_with_limit(&mut command, self.config.heif_timeout()) {
            Ok(_finished) => Ok(()),
            Err(RunError::Start(error)) if error.kind() == io::ErrorKind::NotFound => Err(format!(
                "программа {program} не найдена (нужен пакет libheif: paru -S libheif)"
            )),
            Err(RunError::Start(error) | RunError::Wait(error)) => {
                Err(format!("программа {program} не запускается: {error}"))
            }
            Err(RunError::TimedOut) => Err(format!("программа {program} не отвечает")),
        }
    }

    fn compress(&self, rgba: &[u8], settings: &HeifEncodeSettings) -> Result<Vec<u8>, EncodeError> {
        // Те же проверки настроек, что перед телефонным кодером; длина буфера — своя.
        let request = prepare_heif_request(settings)?;
        check_buffer(rgba.len(), settings)?;
        if let Some(exif) = &settings.exif_tiff {
            // Только проверка, что это блок TIFF: мусор программа записала бы в файл молча.
            exif_block_from_tiff(exif)?;
        }
        let scratch = ScratchDir::create().map_err(|error| platform("временная папка", &error))?;
        let input = scratch.path().join("still.png");
        let output = scratch.path().join("still.heic");
        write_input(&input, rgba, settings)?;
        let mut command = Command::new(&self.config.heif_enc_program);
        command
            .arg("--quality")
            .arg(request.quality.to_string())
            .arg("-p")
            .arg(format!("preset={}", self.config.heif_preset.name()))
            .arg("--rotate-cw")
            .arg(request.rotation_degrees.to_string())
            .args(SRGB_NCLX_ARGUMENTS)
            .arg("--output")
            .arg(&output)
            .arg(&input);
        let limit = self.config.heif_timeout();
        let finished = run_with_limit(&mut command, limit).map_err(|error| match error {
            RunError::TimedOut => EncodeError::TimedOut(limit),
            RunError::Start(error) => platform("heif-enc не запустилась", &error),
            RunError::Wait(error) => platform("ожидание heif-enc", &error),
        })?;
        if !finished.status.success() {
            return Err(EncodeError::Platform(format!(
                "heif-enc: {}: {}",
                finished.status, finished.stderr
            )));
        }
        let heic = fs::read(&output).map_err(|error| platform("heif-enc не оставила файл", &error))?;
        if heic.is_empty() {
            return Err(EncodeError::Platform("heif-enc оставила пустой файл".to_owned()));
        }
        Ok(heic)
    }
}

impl HeifEncoderService for DesktopHeifEncoder {
    fn availability(&self) -> HeifAvailability {
        match self.probe() {
            Ok(()) => HeifAvailability::EncodesPixels,
            Err(reason) => {
                let text = format!("HEIF: {reason}, снимок сохранён в JPEG");
                self.journal.record(
                    StubService::HeifEncoder,
                    "availability",
                    &text,
                    StubOutcome::Unsupported,
                );
                if let Some(notices) = &self.notices {
                    notices.raise(Notice {
                        key: NoticeKey::new(HEIF_NOTICE_KEY),
                        kind: NoticeKind::NotFulfilled,
                        text,
                    });
                }
                HeifAvailability::Unavailable
            }
        }
    }

    fn open(
        &self,
        target: &dyn PendingMedia,
        settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        let detail = format!("{}x{} в {}", settings.width, settings.height, target.uri());
        self.journal
            .record(StubService::HeifEncoder, "open", &detail, StubOutcome::Unsupported);
        Err(EncodeError::Platform(
            "на ПК нет кодера HEIF с входной поверхностью".to_owned(),
        ))
    }

    fn encode_rgba(&self, rgba: &[u8], settings: &HeifEncodeSettings) -> Result<Vec<u8>, EncodeError> {
        let result = self.compress(rgba, settings);
        let detail = format!(
            "{}x{}, качество {}, поворот {}°",
            settings.width, settings.height, settings.quality, settings.rotation_degrees
        );
        let (detail, outcome) = match &result {
            Ok(_) => (detail, StubOutcome::Done),
            Err(error) => (format!("{detail}: {error}"), StubOutcome::Failed),
        };
        self.journal
            .record(StubService::HeifEncoder, "encode", &detail, outcome);
        result
    }
}

/// Буфер ровно `width * height * 4` байт.
fn check_buffer(rgba_len: usize, settings: &HeifEncodeSettings) -> Result<(), EncodeError> {
    let expected = u64::from(settings.width) * u64::from(settings.height) * 4;
    if u64::try_from(rgba_len) != Ok(expected) {
        return Err(EncodeError::InvalidInput(format!(
            "буфер {rgba_len} байт, для {}×{} нужно {expected}",
            settings.width, settings.height
        )));
    }
    Ok(())
}

fn write_input(path: &Path, rgba: &[u8], settings: &HeifEncodeSettings) -> Result<(), EncodeError> {
    let file = fs::File::create(path).map_err(|error| platform("вход heif-enc", &error))?;
    let mut writer = BufWriter::new(file);
    write_png_input(
        &mut writer,
        rgba,
        settings.width,
        settings.height,
        settings.exif_tiff.as_deref(),
    )
    .map_err(|error| platform("вход heif-enc", &error))?;
    writer.flush().map_err(|error| platform("вход heif-enc", &error))
}

fn platform(what: &str, error: &dyn std::fmt::Display) -> EncodeError {
    EncodeError::Platform(format!("{what}: {error}"))
}

/// Временная папка одного сжатия; убирается при уничтожении на любом пути.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut builder = fs::DirBuilder::new();
        // Снимок личный: в общей /tmp его не должен прочитать другой пользователь.
        builder.mode(0o700);
        let mut last_error = io::Error::from(io::ErrorKind::AlreadyExists);
        for _ in 0..SCRATCH_ATTEMPTS {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("fasticamera-heif-{}-{number}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = error,
                Err(error) => return Err(error),
            }
        }
        Err(last_error)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::warn!(path = %self.0.display(), %error, "временная папка HEIF не убрана");
        }
    }
}
