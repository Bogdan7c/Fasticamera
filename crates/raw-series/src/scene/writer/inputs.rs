//! Входы сцены, которые не кадры: датчики, звук, снимок настроек и описания камер.
//!
//! Это продолжение [`SceneWriter`](super::SceneWriter): те же правила отравления (ошибка накопителя останавливает
//! запись, неверный вызов в файлы ничего не отправляет и записи не мешает).

use super::SceneWriter;
use crate::durable::DurableWrite;
use crate::scene::audio_line::{AudioFormat, AudioGap};
use crate::scene::audio_writer::AudioBlockHeader;
use crate::scene::camera_description::{CameraDescriptionFile, CameraName};
use crate::scene::config_part::ConfigPart;
use crate::scene::error::SceneWriteError;
use crate::scene::files::{camera_description_file_name, config_file_name};
use crate::scene::manifest::ConfigFile;
use crate::scene::segment_writer::WholeFile;
use crate::scene::sensor::{SensorDescriptor, SensorSample, SensorStreamId};
use crate::scene::sensor_line::SensorLoss;

impl<FramesSink: DurableWrite> SceneWriter<FramesSink> {
    /// Открывает датчик: создаёт его файл и запоминает описание из платформы. Вид (`SensorKind::Gyroscope` и
    /// другие известные) можно открыть один раз; датчиков производителя может быть несколько.
    pub fn open_sensor(&mut self, descriptor: SensorDescriptor) -> Result<SensorStreamId, SceneWriteError> {
        self.ensure_healthy()?;
        let opened = self.sensors.open(&self.directory, descriptor);
        self.poison_on_storage_error(opened)
    }

    /// Дописывает показания датчика. Метки обязаны строго расти (и внутри пачки, и от пачки к пачке), значений
    /// столько, сколько в описании, и все — числа; иначе вся пачка отвергнута.
    pub fn append_sensor(&mut self, sensor: SensorStreamId, samples: &[SensorSample]) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let appended = self.sensors.append(sensor, samples);
        self.poison_on_storage_error(appended)
    }

    /// Показания датчика потеряны (вытеснены из кольца или очереди). `loss.after` обязан быть последним
    /// записанным показанием, `loss.before` — моментом, с которого показания снова идут.
    pub fn record_sensor_loss(&mut self, sensor: SensorStreamId, loss: SensorLoss) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let recorded = self.sensors.record_loss(sensor, loss);
        self.poison_on_storage_error(recorded)
    }

    /// Микрофон открыт (или открыт заново) и отдаёт звук в этом формате.
    pub fn open_audio(&mut self, format: AudioFormat) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let opened = self.audio.open_track(format);
        self.poison_on_storage_error(opened)
    }

    /// Блок звука, как его отдал микрофон, до обработки приложения.
    pub fn append_audio(&mut self, header: AudioBlockHeader, bytes: &[u8]) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let appended = self.audio.append_block(header, bytes);
        self.poison_on_storage_error(appended)
    }

    /// Дыра в звуке.
    pub fn record_audio_gap(&mut self, gap: AudioGap) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let recorded = self.audio.record_gap(gap);
        self.poison_on_storage_error(recorded)
    }

    /// Сохраняет часть конфигурации, с которой идёт запись. `json_text` кладётся как есть.
    pub fn store_config(&mut self, part: ConfigPart, json_text: &str) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        if self.manifest.config.iter().any(|stored| stored.part == part) {
            return Err(SceneWriteError::ConfigAlreadyStored { part });
        }
        if let Err(source) = serde_json::from_str::<serde::de::IgnoredAny>(json_text) {
            return Err(SceneWriteError::ConfigNotJson { part, source });
        }
        let file_name = config_file_name(&part);
        let stored = WholeFile::create(&self.directory, &file_name, json_text.as_bytes());
        let file = self.poison_on_storage_error(stored)?;
        self.config_files.push(file);
        self.manifest.config.push(ConfigFile { part, file_name });
        Ok(())
    }

    /// Сохраняет описание камеры целиком (E97): байты как отдала платформа, формат их не разбирает. Одна камера —
    /// одно описание.
    pub fn store_camera_description(&mut self, camera: &str, description: &[u8]) -> Result<(), SceneWriteError> {
        self.ensure_healthy()?;
        let camera = CameraName::new(camera)?;
        if description.is_empty() {
            return Err(SceneWriteError::CameraDescriptionEmpty { camera });
        }
        if self.manifest.cameras.iter().any(|stored| stored.camera == camera) {
            return Err(SceneWriteError::CameraDescriptionAlreadyStored { camera });
        }
        let file_name = camera_description_file_name(&camera);
        let stored = WholeFile::create(&self.directory, &file_name, description);
        let file = self.poison_on_storage_error(stored)?;
        self.manifest.cameras.push(CameraDescriptionFile {
            camera,
            file: file_name,
            bytes: file.seal.bytes,
            crc32c: file.seal.crc32c,
        });
        self.camera_files.push(file);
        Ok(())
    }
}
