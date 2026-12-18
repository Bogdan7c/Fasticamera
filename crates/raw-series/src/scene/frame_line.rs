//! Строка индекса кадров сегмента (`*.frames.jsonl`): один кадр — одна запечатанная строка.
//!
//! # Где стоит потеря кадра камерой
//! Камера не сообщает, какой кадр потеряла: ни номера, ни времени у него нет. Известно только, что между
//! двумя соседними кадрами не хватает стольких-то шагов. Поэтому пометка живёт в строке кадра, ПЕРЕД
//! которым дыра ([`CameraLossBefore`]): место названо точно, и кадр с пометкой нельзя разорвать сбоем.
//!
//! # Потери рекордера здесь нет
//! Первая же потеря рекордера кончает сцену (FR69), поэтому внутри индекса её не бывает; номер потерянного
//! кадра и причина стоят в итоге сцены (`SceneEnding::RecorderLost`).
//!
//! # Кадр по разовому запросу
//! Кадр снимка, серии, вспышки или тапа фокуса отличается полем `capture.result.three_a.origin`: ответ камеры
//! уже несёт происхождение, второго поля рядом нет. У кадра без ответа (`capture.state = "missing"`)
//! происхождение НЕИЗВЕСТНО, и читатель ничего не додумывает.

use std::num::NonZeroU64;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence};
use serde::{Deserialize, Serialize};

use crate::events::FrameIndex;
use crate::sealed_json::Checksum;

/// Потеряла ли камера кадры прямо перед этим кадром. Считает поток кадров телефона по меткам сенсора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum CameraLossBefore {
    /// Судить было не по чему: первые кадры потока, остановка повторяющегося запроса, серия версии 1.
    NotJudged,
    /// Кадр пришёл в темпе.
    OnPace,
    /// Не хватает `frames` кадров. Их не видел и телефон, поэтому сравнению с ним дыра не мешает (E68).
    Lost { frames: NonZeroU64 },
}

impl CameraLossBefore {
    /// Сколько кадров потеряно; ноль — не потеряно или не известно.
    pub fn lost_frames(self) -> u64 {
        match self {
            Self::NotJudged | Self::OnPace => 0,
            Self::Lost { frames } => frames.get(),
        }
    }
}

/// Где лежит полный ответ камеры на кадр: кусок файла `<сегмент>.results.bin` («капля», E97).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawResultRef {
    /// Смещение капли в файле ответов сегмента.
    pub offset: u64,
    pub length: u64,
    /// Сумма байт капли.
    pub crc32c: Checksum,
}

/// Кадр в индексе.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SceneFrameLine {
    /// Номер кадра в потоке сцены: 0, 1, 2… без пропусков через все сегменты.
    pub index: FrameIndex,
    /// Номер кадра в потоке камеры: им же (`seq`) кадр назван в журнале. Через смену объектива не
    /// обнуляется; пропуск в нём внутри непрерывного потока — потеря, о которой никто не сказал.
    pub sequence: FrameSequence,
    pub sensor_timestamp: SensorTimestamp,
    /// Смещение кадра в файле кадров сегмента.
    pub offset: u64,
    /// Полезные байты кадра.
    pub length: u64,
    /// Сумма полезных байт.
    pub crc32c: Checksum,
    pub camera_loss_before: CameraLossBefore,
    /// Разобранный ответ камеры на этот кадр: поля, которые знает конвейер.
    pub capture: FrameCaptureMeta,
    /// Ответ камеры целиком, как отдала платформа; поля нет, если капли у кадра нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_result: Option<RawResultRef>,
}
