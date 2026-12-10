//! Фейки платформы фото во время видео: `MediaStore` (отложенная публикация), `HEIF`-кодер и `JPEG`-компрессор.
//!
//! Вынесены из `fakes.rs` (там остальные фейки оболочки и рендера), адреса типов прежние: `fakes` их реэкспортирует.
//! Подключаются из `fakes.rs` явным путём: тот файл общий для нескольких тестовых крейтов.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use shell_contract::still_media::{
    EncodeError, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, JpegCompressor, MediaStoreError,
    MediaStoreService, PendingMedia, PendingMediaRequest, PublishedMedia,
};
use shell_contract::surface::NativeSurface;

use super::fake_native_surface;

pub struct FakePendingMedia {
    uri: String,
    bytes: Mutex<Vec<u8>>,
    pub published: Arc<Mutex<Vec<String>>>,
}

impl PendingMedia for FakePendingMedia {
    fn uri(&self) -> &str {
        &self.uri
    }
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), MediaStoreError> {
        self.bytes.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    }
    fn publish(self: Box<Self>) -> Result<PublishedMedia, MediaStoreError> {
        self.published.lock().unwrap().push(self.uri.clone());
        Ok(PublishedMedia { uri: self.uri })
    }
    fn discard(self: Box<Self>) {}
}

pub struct FakeStillPlatform {
    pub published: Arc<Mutex<Vec<String>>>,
}

impl FakeStillPlatform {
    pub fn new() -> Self {
        Self {
            published: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl MediaStoreService for FakeStillPlatform {
    fn create_pending(&self, request: &PendingMediaRequest) -> Result<Box<dyn PendingMedia>, MediaStoreError> {
        Ok(Box::new(FakePendingMedia {
            uri: format!("content://media/external/images/media/{}", request.display_name),
            bytes: Mutex::new(Vec::new()),
            published: Arc::clone(&self.published),
        }))
    }
}

pub struct FakeHeifSession;
impl HeifSurfaceEncoder for FakeHeifSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        Some(fake_native_surface(2))
    }
    fn finish(self: Box<Self>, _timeout: Duration) -> Result<(), EncodeError> {
        Ok(())
    }
    fn abort(self: Box<Self>) {}
}

impl HeifEncoderService for FakeStillPlatform {
    fn open(
        &self,
        _target: &dyn PendingMedia,
        _settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        Ok(Box::new(FakeHeifSession))
    }
}

impl JpegCompressor for FakeStillPlatform {
    fn compress(&self, rgba: &[u8], width: u32, height: u32, _quality: u8) -> Result<Vec<u8>, EncodeError> {
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
    }
}
