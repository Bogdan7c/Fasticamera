//! Память съёмки (решение 348 + `VD19`, `A2`): помнит только то, что включено тумблерами «Сохранять …».
//!
//! Инвариант: в хранилище лежат только значения, чей тумблер сейчас `Keep`. Выключили тумблер —
//! значение забывается сразу, поэтому «включил позже» не воскрешает старое.
//! Фото-память (`RestoredShooting`) и видео-память (`RestoredVideoShooting`) независимы друг от друга.

use settings_contract::{
    Preserve, PreserveSettings, RestoredShooting, RestoredVideoShooting, ShootingMemory, VideoShootingMemory,
};

/// Исход запроса «запомни состояние съёмки».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RememberOutcome {
    /// Хотя бы одно помнимое поле изменилось: запись на диск запрошена.
    Stored,
    /// Ни один тумблер «Сохранять» для этой группы не включён: ничего не запоминается.
    NotPreserved,
    /// Помнимые поля уже равны переданным: запись не нужна.
    Unchanged,
}

/// Владелец запомненных значений фото- и видеосъёмки.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ShootingStore {
    stored: RestoredShooting,
    video_stored: RestoredVideoShooting,
}

impl ShootingStore {
    /// Из файла: значения без включённого тумблера отбрасываются (нарушали бы инвариант).
    pub(crate) fn from_file(
        stored: RestoredShooting,
        video_stored: RestoredVideoShooting,
        preserve: &PreserveSettings,
    ) -> Self {
        let mut store = Self { stored, video_stored };
        store.forget_unpreserved(preserve);
        store
    }

    /// Что записать в файл (фото).
    pub(crate) fn stored(&self) -> RestoredShooting {
        self.stored
    }

    /// Что записать в файл (видео).
    pub(crate) fn video_stored(&self) -> RestoredVideoShooting {
        self.video_stored
    }

    /// Что вернуть фотокамере при запуске (то же, что хранится; тумблеры уже учтены инвариантом).
    pub(crate) fn restored(&self) -> RestoredShooting {
        self.stored
    }

    /// Что вернуть видеорежиму при запуске (то же, что хранится; тумблеры уже учтены инвариантом).
    pub(crate) fn restored_video(&self) -> RestoredVideoShooting {
        self.video_stored
    }

    /// Запоминает поля фотосъёмки с `Keep` (проверяет только фото-тумблеры).
    pub(crate) fn remember(&mut self, memory: ShootingMemory, preserve: &PreserveSettings) -> RememberOutcome {
        let any_kept = [preserve.aspect, preserve.raw, preserve.exposure].contains(&Preserve::Keep);
        if !any_kept {
            return RememberOutcome::NotPreserved;
        }
        let before = self.stored;
        if preserve.aspect == Preserve::Keep {
            self.stored.aspect = Some(memory.aspect);
        }
        if preserve.raw == Preserve::Keep {
            self.stored.raw = Some(memory.raw);
        }
        if preserve.exposure == Preserve::Keep {
            self.stored.exposure_bias = Some(memory.exposure_bias);
        }
        if self.stored == before {
            RememberOutcome::Unchanged
        } else {
            RememberOutcome::Stored
        }
    }

    /// Запоминает поля видеосъёмки с `Keep` (проверяет только видео-тумблеры).
    pub(crate) fn remember_video(
        &mut self,
        memory: VideoShootingMemory,
        preserve: &PreserveSettings,
    ) -> RememberOutcome {
        let any_kept = [
            preserve.video_format,
            preserve.video_color,
            preserve.video_stabilization,
            preserve.video_audio,
        ]
        .contains(&Preserve::Keep);
        if !any_kept {
            return RememberOutcome::NotPreserved;
        }
        let before = self.video_stored;
        if preserve.video_format == Preserve::Keep {
            self.video_stored.format = Some(memory.format);
        }
        if preserve.video_color == Preserve::Keep {
            self.video_stored.color = Some(memory.color);
        }
        if preserve.video_stabilization == Preserve::Keep {
            self.video_stored.stabilization = Some(memory.stabilization);
        }
        if preserve.video_audio == Preserve::Keep {
            self.video_stored.audio_pipeline = Some(memory.audio_pipeline);
        }
        if self.video_stored == before {
            RememberOutcome::Unchanged
        } else {
            RememberOutcome::Stored
        }
    }

    /// Забывает поля (фото и видео), чей тумблер выключен. `true` — что-то забыто (файл надо переписать).
    pub(crate) fn forget_unpreserved(&mut self, preserve: &PreserveSettings) -> bool {
        let before_photo = self.stored;
        if preserve.aspect == Preserve::Reset {
            self.stored.aspect = None;
        }
        if preserve.raw == Preserve::Reset {
            self.stored.raw = None;
        }
        if preserve.exposure == Preserve::Reset {
            self.stored.exposure_bias = None;
        }

        let before_video = self.video_stored;
        if preserve.video_format == Preserve::Reset {
            self.video_stored.format = None;
        }
        if preserve.video_color == Preserve::Reset {
            self.video_stored.color = None;
        }
        if preserve.video_stabilization == Preserve::Reset {
            self.video_stored.stabilization = None;
        }
        if preserve.video_audio == Preserve::Reset {
            self.video_stored.audio_pipeline = None;
        }

        self.stored != before_photo || self.video_stored != before_video
    }
}
