//! Факты о начале сцены, которые становятся известны уже в ходе записи: опись памяти, конец разгона и объём.
//!
//! Все они попадают только в итоговый манифест: переписывать манифест посреди записи значило бы ждать накопитель
//! (`fsync`) между кадрами, а рекордер при потере кадра обязан кончить сцену (FR69).
//!
//! Файлов эти вызовы не трогают, поэтому работают и после отравления писателя: исход закрытой после отказа
//! накопителя сцены должен нести всё, что о ней известно.

use super::SceneWriter;
use crate::durable::DurableWrite;
use crate::scene::error::SceneWriteError;
use crate::scene::memory::{MemoryKept, MemoryReset, SceneFrameRef};
use crate::scene::recording::SceneCapacity;
use crate::scene::warm_up::WarmUpEnd;

impl<FramesSink: DurableWrite> SceneWriter<FramesSink> {
    /// Память этого владельца сброшена перед кадром `reset.frame`. Один владелец — одна строка описи (сброс или
    /// «оставлена»); повтор — отказ принять вызов. Кадр здесь не сверяется: рендер сбрасывает память раньше, чем
    /// рекордер успевает записать этот кадр. Что кадр есть в сцене, проверяет `verify_scene`.
    pub fn record_memory_reset(&mut self, reset: MemoryReset) -> Result<(), SceneWriteError> {
        let owner = reset.owner.clone();
        self.manifest
            .memory
            .record_reset(reset)
            .map_err(|_| SceneWriteError::MemoryOwnerAlreadyRecorded { owner })
    }

    /// Память этого владельца не сбрасывали, и причина названа. Правила те же, что у
    /// [`Self::record_memory_reset`].
    pub fn record_memory_kept(&mut self, kept: MemoryKept) -> Result<(), SceneWriteError> {
        let owner = kept.owner.clone();
        self.manifest
            .memory
            .record_kept(kept)
            .map_err(|_| SceneWriteError::MemoryOwnerAlreadyRecorded { owner })
    }

    /// Разгон кончился на кадре `frame`. Ровно один раз за сцену; кадр обязан быть уже записанным (поток, номер и
    /// метка совпадают с записанным кадром). Не отмечен до закрытия — в манифесте будет «разгон не кончился».
    pub fn mark_warm_up_end(&mut self, frame: SceneFrameRef) -> Result<(), SceneWriteError> {
        if matches!(self.manifest.warm_up.ends, WarmUpEnd::Reached { .. }) {
            return Err(SceneWriteError::WarmUpEndAlreadyMarked);
        }
        if !self.has_written(&frame)? {
            return Err(SceneWriteError::WarmUpFrameNotWritten { frame });
        }
        self.manifest.warm_up.ends = WarmUpEnd::Reached { frame };
        Ok(())
    }

    /// Записан ли кадр с такими номером и меткой. Поток, которого в сцене нет, — ошибка, а не «не записан».
    fn has_written(&self, frame: &SceneFrameRef) -> Result<bool, SceneWriteError> {
        let written = &self.track(frame.stream)?.written;
        let position = written.partition_point(|key| key.sequence < frame.sequence);
        Ok(written
            .get(position)
            .is_some_and(|key| key.sequence == frame.sequence && key.sensor_timestamp == frame.sensor_timestamp))
    }

    /// Сколько места в сцене занято и сколько позволено: по этому считается, сколько ещё можно писать.
    pub fn capacity(&self) -> SceneCapacity {
        SceneCapacity {
            limit_bytes: self.manifest.limits.scene_bytes,
            used_bytes: self.manifest.counters.frames_file_bytes,
        }
    }
}
