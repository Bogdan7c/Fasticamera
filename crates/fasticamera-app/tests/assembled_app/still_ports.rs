//! Службы снимков ПК-платформы: хранилище, кодеры и звук затвора. В этом тесте снимки не делаются, но сборка
//! приложения обязана получить рабочие части (обязательные поля `StillShellPorts`), и они должны отвечать честно.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use fasticamera::app_assembly::StillShellPorts;
use fasticamera::still_runtime::OrphanSweepSource;
use shell_contract::commands::CommandOutcome;
use shell_contract::still_media::{
    EncodeError, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, JpegCompressor, MediaStoreError,
    MediaStoreService, PendingMedia, PendingMediaRequest, PublishedMedia, ShutterSoundService,
};
use shell_contract::surface::NativeSurface;

use super::headless_surface::headless_surface;

/// Черновик файла в памяти: публикация записывает адрес в общий список.
struct InMemoryPending {
    uri: String,
    published: Arc<Mutex<Vec<String>>>,
}

impl PendingMedia for InMemoryPending {
    fn uri(&self) -> &str {
        &self.uri
    }

    fn write_all(&mut self, _bytes: &[u8]) -> Result<(), MediaStoreError> {
        Ok(())
    }

    fn publish(self: Box<Self>) -> Result<PublishedMedia, MediaStoreError> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(self.uri.clone());
        Ok(PublishedMedia { uri: self.uri })
    }

    fn discard(self: Box<Self>) {}
}

/// Одна подставная платформа фото: хранилище + HEIF + JPEG + звук затвора.
#[derive(Default)]
struct PcStillPlatform {
    published: Arc<Mutex<Vec<String>>>,
}

impl MediaStoreService for PcStillPlatform {
    fn create_pending(&self, request: &PendingMediaRequest) -> Result<Box<dyn PendingMedia>, MediaStoreError> {
        Ok(Box::new(InMemoryPending {
            uri: format!("content://pc-test/images/{}", request.display_name),
            published: Arc::clone(&self.published),
        }))
    }
}

struct PcHeifSession;

impl HeifSurfaceEncoder for PcHeifSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        Some(headless_surface(2))
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<(), EncodeError> {
        Ok(())
    }

    fn abort(self: Box<Self>) {}
}

impl HeifEncoderService for PcStillPlatform {
    fn open(
        &self,
        _target: &dyn PendingMedia,
        _settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        Ok(Box::new(PcHeifSession))
    }
}

impl JpegCompressor for PcStillPlatform {
    fn compress(&self, _rgba: &[u8], _width: u32, _height: u32, _quality: u8) -> Result<Vec<u8>, EncodeError> {
        // Минимальный JPEG: маркеры начала и конца файла.
        Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
    }
}

impl ShutterSoundService for PcStillPlatform {
    fn play_shutter_sound(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

/// Части снимков, из которых платформа собирает и `StillShellPorts`, и службу «фото во время записи».
pub struct PcStillPorts {
    platform: Arc<PcStillPlatform>,
}

impl Default for PcStillPorts {
    fn default() -> Self {
        Self {
            platform: Arc::new(PcStillPlatform::default()),
        }
    }
}

impl PcStillPorts {
    pub fn media_store(&self) -> Arc<dyn MediaStoreService> {
        self.platform.clone()
    }

    pub fn heif(&self) -> Arc<dyn HeifEncoderService> {
        self.platform.clone()
    }

    pub fn jpeg(&self) -> Arc<dyn JpegCompressor> {
        self.platform.clone()
    }

    pub fn shutter_sound(&self) -> Arc<dyn ShutterSoundService> {
        self.platform.clone()
    }

    /// Порты службы снимков. Хранилище — СВОЁ (как на Android: у службы снимков свой реестр черновиков).
    pub fn ports(&self, orphan_sweep: Arc<dyn OrphanSweepSource>) -> StillShellPorts {
        let own_store = Arc::new(PcStillPlatform::default());
        StillShellPorts {
            store: own_store.clone(),
            heif: own_store.clone(),
            jpeg: own_store.clone(),
            shutter_sound: own_store,
            orphan_sweep,
        }
    }
}
