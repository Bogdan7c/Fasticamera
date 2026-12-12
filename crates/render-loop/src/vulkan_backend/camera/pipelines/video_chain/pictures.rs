//! Учёт картинок видеоцепочки: какая из них «для показа» и лежит ли в полноразмерной картинке самый свежий кадр.
//!
//! У цепочки две картинки (см. `VideoFastIsp`): собственная полноразмерная и, при прямых шагах с половинным превью,
//! вдвое меньшее превью. Обычный шаг (с переносом в кодер) и прямой шаг с полным превью пишут полноразмерную картинку;
//! прямой шаг с половинным превью пишет только превью, и полноразмерная остаётся с прошлого кадра («устарела»).
//! Читатели знают о картинках не больше, чем говорит этот учёт: экран, заполнители и хранитель берут «картинку для
//! показа», а фото во время записи и дубль кадра — полноразмерную, и каждый видит, свежа ли она.
//!
//! Откат: шаг, чей сабмит не принят, возвращает учёт к состоянию до своей записи (по слоту кольца).

use isp_vulkan::video::VideoPictureWritten;

/// Какая картинка сейчас «для показа».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum DisplayPicture {
    /// Собственная полноразмерная картинка цепочки.
    FullOutput,
    /// Вдвое меньшее превью прямого шага.
    HalfPreview,
}

/// Состояние полноразмерной картинки относительно последнего записанного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FullPicture {
    /// В полноразмерную картинку ещё ничего не писали.
    Never,
    /// Там лежит один из прошлых кадров: последний кадр записан только в превью.
    Stale,
    /// Там лежит последний записанный кадр.
    Latest,
}

/// Требуемая свежесть полноразмерной картинки для читателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FullPictureAge {
    /// Подойдёт любой записанный кадр (фото во время записи: заранее заказанный шаг уже записал свежий).
    AnyRecorded,
    /// Нужен именно последний кадр (кадр файла этого шага, дубль прошлого кадра).
    LatestOnly,
}

/// Какой кадр камеры лежит в картинке «для показа» (паспорт для журнала «чёрного ящика»: связь «показ ↔ кадр»).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct PictureFrame {
    /// Наш порядковый номер кадра (`FrameSequence`).
    pub sequence: u64,
    /// Метка сенсора кадра, нс (`BOOTTIME`).
    pub sensor_timestamp_ns: i64,
}

/// Что показывает цепочка и что лежит в её полноразмерной картинке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct LivePictures {
    pub display: DisplayPicture,
    pub full: FullPicture,
    /// Сколько кадров записано в полноразмерную картинку (растёт на каждом шаге, писавшем её): по нему «заказ» полного
    /// кадра узнаёт, что нужный шаг уже записан.
    pub full_serial: u64,
    /// Кадр камеры, чей выход лежит в картинке «для показа» (последний записанный шаг: и полный выход, и превью
    /// пишет один и тот же шаг). `None` — шагов ещё не было или владелец шага не назвал кадр. Метку ставит
    /// [`PictureLedger::stamp_frame`] сразу после записи шага, откат непринятого сабмита возвращает прежнюю.
    pub frame: Option<PictureFrame>,
}

impl LivePictures {
    const INITIAL: Self = Self {
        display: DisplayPicture::FullOutput,
        full: FullPicture::Never,
        full_serial: 0,
        frame: None,
    };

    /// Годится ли полноразмерная картинка читателю с требованием `age`.
    pub(in crate::vulkan_backend::camera) fn full_is_usable(self, age: FullPictureAge) -> bool {
        match (self.full, age) {
            (FullPicture::Never, _) => false,
            (FullPicture::Stale, FullPictureAge::LatestOnly) => false,
            (FullPicture::Stale, FullPictureAge::AnyRecorded) | (FullPicture::Latest, _) => true,
        }
    }
}

/// Учёт картинок с откатом по слотам кольца.
#[derive(Debug)]
pub(super) struct PictureLedger {
    live: LivePictures,
    /// Состояние до записи шага в слот (для отката не принятого сабмита).
    before_slot: Vec<Option<LivePictures>>,
}

impl PictureLedger {
    pub(super) fn new(slots: usize) -> Self {
        Self {
            live: LivePictures::INITIAL,
            before_slot: vec![None; slots.max(1)],
        }
    }

    pub(super) fn live(&self) -> LivePictures {
        self.live
    }

    /// Шаг записан в слот `slot` и пишет `written`.
    pub(super) fn record(&mut self, slot: usize, written: VideoPictureWritten) {
        if let Some(saved) = self.before_slot.get_mut(slot) {
            *saved = Some(self.live);
        }
        self.live = match written {
            VideoPictureWritten::FullOutput => LivePictures {
                display: DisplayPicture::FullOutput,
                full: FullPicture::Latest,
                full_serial: self.live.full_serial + 1,
                frame: self.live.frame,
            },
            VideoPictureWritten::HalfPreviewOnly => LivePictures {
                display: DisplayPicture::HalfPreview,
                full: match self.live.full {
                    FullPicture::Never => FullPicture::Never,
                    FullPicture::Stale | FullPicture::Latest => FullPicture::Stale,
                },
                full_serial: self.live.full_serial,
                frame: self.live.frame,
            },
        };
    }

    /// Шаг, только что записанный методом [`Self::record`], написал кадр `frame`: картинка «для показа» теперь
    /// содержит именно его. Вызывать сразу после `record` того же шага (метку откатит `roll_back_unsubmitted`
    /// вместе со всем остальным состоянием слота).
    pub(super) fn stamp_frame(&mut self, frame: PictureFrame) {
        self.live.frame = Some(frame);
    }

    /// Сабмит шага слота `slot` принят: откат больше не нужен.
    pub(super) fn confirm_submitted(&mut self, slot: usize) {
        if let Some(saved) = self.before_slot.get_mut(slot) {
            *saved = None;
        }
    }

    /// Сабмит шага слота `slot` не принят: учёт возвращается к состоянию до его записи.
    pub(super) fn roll_back_unsubmitted(&mut self, slot: usize) {
        if let Some(before) = self.before_slot.get_mut(slot).and_then(Option::take) {
            self.live = before;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_preview_step_makes_the_full_picture_stale_and_keeps_its_serial() {
        let mut ledger = PictureLedger::new(3);
        assert_eq!(ledger.live().full, FullPicture::Never);
        ledger.record(0, VideoPictureWritten::HalfPreviewOnly);
        assert_eq!(
            ledger.live(),
            LivePictures {
                display: DisplayPicture::HalfPreview,
                full: FullPicture::Never,
                full_serial: 0,
                frame: None,
            },
            "полной картинки не было и не появилось"
        );
        ledger.record(1, VideoPictureWritten::FullOutput);
        assert_eq!(ledger.live().full, FullPicture::Latest);
        assert_eq!(ledger.live().full_serial, 1);
        assert_eq!(ledger.live().display, DisplayPicture::FullOutput);
        ledger.record(2, VideoPictureWritten::HalfPreviewOnly);
        assert_eq!(ledger.live().full, FullPicture::Stale);
        assert_eq!(ledger.live().display, DisplayPicture::HalfPreview);
        assert_eq!(
            ledger.live().full_serial,
            1,
            "серийный номер растёт только от записи полной картинки"
        );
    }

    #[test]
    fn readers_see_whether_the_full_picture_suits_them() {
        let latest = LivePictures {
            full: FullPicture::Latest,
            ..LivePictures::INITIAL
        };
        let stale = LivePictures {
            full: FullPicture::Stale,
            ..LivePictures::INITIAL
        };
        let never = LivePictures::INITIAL;
        assert!(latest.full_is_usable(FullPictureAge::LatestOnly));
        assert!(latest.full_is_usable(FullPictureAge::AnyRecorded));
        assert!(!stale.full_is_usable(FullPictureAge::LatestOnly));
        assert!(stale.full_is_usable(FullPictureAge::AnyRecorded));
        assert!(!never.full_is_usable(FullPictureAge::AnyRecorded));
    }

    #[test]
    fn an_unsubmitted_step_restores_the_state_before_its_record_and_a_submitted_one_cannot_be_rolled_back() {
        let mut ledger = PictureLedger::new(2);
        ledger.record(0, VideoPictureWritten::FullOutput);
        ledger.confirm_submitted(0);
        let before = ledger.live();
        ledger.record(1, VideoPictureWritten::HalfPreviewOnly);
        ledger.roll_back_unsubmitted(1);
        assert_eq!(ledger.live(), before, "шаг не принят: учёт как до него");
        ledger.record(1, VideoPictureWritten::HalfPreviewOnly);
        ledger.confirm_submitted(1);
        ledger.roll_back_unsubmitted(1);
        assert_eq!(
            ledger.live().display,
            DisplayPicture::HalfPreview,
            "принятый шаг откатить нельзя"
        );
    }

    #[test]
    fn the_display_picture_names_the_frame_of_the_last_recorded_step_and_a_rollback_forgets_it() {
        let first = PictureFrame {
            sequence: 10,
            sensor_timestamp_ns: 1_000,
        };
        let second = PictureFrame {
            sequence: 11,
            sensor_timestamp_ns: 2_000,
        };
        let mut ledger = PictureLedger::new(3);
        assert_eq!(ledger.live().frame, None, "шагов ещё не было");
        ledger.record(0, VideoPictureWritten::FullOutput);
        ledger.stamp_frame(first);
        ledger.confirm_submitted(0);
        // Шаг с превью пишет только превью, но показываемая картинка — тоже его кадр.
        ledger.record(1, VideoPictureWritten::HalfPreviewOnly);
        ledger.stamp_frame(second);
        assert_eq!(ledger.live().frame, Some(second));
        ledger.roll_back_unsubmitted(1);
        assert_eq!(
            ledger.live().frame,
            Some(first),
            "сабмит не принят: в картинке по-прежнему прошлый кадр"
        );
    }
}
