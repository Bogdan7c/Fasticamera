//! Память фотосъёмки (решение 348): помнит только то, что включено фото-тумблерами «Сохранять …».
//!
//! Инвариант: в хранилище лежат только значения, чей тумблер сейчас `Keep`. Выключили тумблер —
//! значение забывается сразу, поэтому «включил позже» не воскрешает старое.
//! Видео здесь нет: живые значения быстрых видео-переключателей лежат прямо в `AppSettings::video`,
//! а `Preserve` для них применяет `AppSettings::prepare_video_for_launch` (модуль `video_quick`).

use settings_contract::{Preserve, PreserveSettings, RestoredShooting, ShootingMemory};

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

/// Владелец запомненных значений фотосъёмки.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ShootingStore {
    stored: RestoredShooting,
}

impl ShootingStore {
    /// Из файла: значения без включённого тумблера отбрасываются (нарушали бы инвариант).
    pub(crate) fn from_file(stored: RestoredShooting, preserve: &PreserveSettings) -> Self {
        let mut store = Self { stored };
        store.forget_unpreserved(preserve);
        store
    }

    /// Что записать в файл.
    pub(crate) fn stored(&self) -> RestoredShooting {
        self.stored
    }

    /// Что вернуть фотокамере при запуске (то же, что хранится; тумблеры уже учтены инвариантом).
    pub(crate) fn restored(&self) -> RestoredShooting {
        self.stored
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

    /// Забывает поля, чей фото-тумблер выключен. `true` — что-то забыто (файл надо переписать).
    pub(crate) fn forget_unpreserved(&mut self, preserve: &PreserveSettings) -> bool {
        let before = self.stored;
        if preserve.aspect == Preserve::Reset {
            self.stored.aspect = None;
        }
        if preserve.raw == Preserve::Reset {
            self.stored.raw = None;
        }
        if preserve.exposure == Preserve::Reset {
            self.stored.exposure_bias = None;
        }
        self.stored != before
    }
}
