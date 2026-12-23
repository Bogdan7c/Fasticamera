//! Дорожка кадров-эталонов в сцене (FR124): открытие и приём обратно на печать.
//!
//! Писатель эталонов уходит своему потоку (кадры сенсора не должны ждать записи мегабайтов картинки); предел
//! объёма сцены эталоны не расходуют — место им выделяет вызывающий ([`ReferenceRoom`]).

use super::SceneWriter;
use crate::durable::DurableWrite;
use crate::reference::{ReferenceRoom, ReferenceWriter};
use crate::scene::error::SceneWriteError;

impl<FramesSink: DurableWrite> SceneWriter<FramesSink> {
    /// Открывает файлы эталонов в каталоге сцены; `room` — сколько места им можно занять.
    /// Второе открытие — ошибка существующего файла.
    pub fn open_reference_track(&mut self, room: ReferenceRoom) -> Result<ReferenceWriter, SceneWriteError> {
        self.ensure_healthy()?;
        ReferenceWriter::in_room(&self.directory, room)
    }

    /// Забирает дорожку перед закрытием: [`Self::finish`] сбросит её на носитель и запечатает индекс в манифесте.
    pub fn adopt_reference_track(&mut self, track: ReferenceWriter) {
        self.reference = Some(track);
    }
}
