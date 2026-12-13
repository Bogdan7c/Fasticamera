//! Маршрут страницы настроек: стопка страниц, как у навигации iOS (решение 355).

use settings_contract::SettingItem;

/// Страница настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    /// Главная страница с группами.
    Main,
    /// Полный раздел `Settings → Video ›` (5 подгрупп).
    Video,
    /// Выбор стандарта HDR (`HLG 10-bit` vs `HDR10 PQ`).
    VideoHdrStandard,
    /// Выбор качества выбранного аудиоформата (`AAC Bitrate` или `WAV Bit Depth`).
    VideoAudioQuality,
    /// Выбор места сохранения видео (`DCIM/Camera`, папка SAF или USB OTG).
    VideoStorageDestination,
    /// Отдельный раздел «Denoise»: режимы превью/видео, снимка и совмещение.
    Denoise,
    /// «Advanced»: качество JPEG, виньетирование, экспонометрия, папка.
    Advanced,
    /// «Debug»: журнал «чёрного ящика» и очистка журналов (последняя строка главной страницы, FR16).
    Debug,
    /// Подстраница вариантов одного пункта (список с галочкой и пояснением).
    Choice(SettingItem),
}

impl SettingsPage {
    /// Пункты, у которых есть подстраница вариантов. Остальные — переключатели, ползунки или отдельные страницы.
    pub const CHOICE_ITEMS: [SettingItem; 41] = [
        SettingItem::PhotoFormat,
        SettingItem::DngMode,
        SettingItem::HeifQuality,
        SettingItem::Flicker,
        SettingItem::EvStep,
        SettingItem::EvRange,
        SettingItem::LowLightPriority,
        SettingItem::LowLightIsoThreshold,
        SettingItem::LowLightMaxShutter,
        SettingItem::WhiteOnReturn,
        SettingItem::WhiteFollowSpeed,
        SettingItem::WhiteButtonSide,
        SettingItem::StartupPreset,
        SettingItem::TimerSlots,
        SettingItem::JpegQuality,
        SettingItem::LensShading,
        SettingItem::Metering,
        SettingItem::MeteringPeriod,
        SettingItem::MediaFolder,
        SettingItem::SeriesLength,
        SettingItem::DenoisePolicy,
        SettingItem::DenoiseAutoPreset,
        SettingItem::DenoisePreviewMode,
        SettingItem::DenoisePhotoMode,
        SettingItem::DenoiseStrength,
        SettingItem::VideoResolution,
        SettingItem::VideoFps,
        SettingItem::VideoCodec,
        SettingItem::VideoColorProfile,
        SettingItem::VideoBitratePreset,
        SettingItem::VideoStabilizationMode,
        SettingItem::VideoStabilizationPanResponse,
        SettingItem::VideoAudioPipeline,
        SettingItem::VideoAudioFormat,
        SettingItem::VideoMp4Muxer,
        SettingItem::VideoAudioSource,
        SettingItem::VideoAudioWindHpf,
        SettingItem::VideoAudioChannels,
        SettingItem::VideoDualCamPipAspect,
        SettingItem::VideoLowSpaceWarning,
        SettingItem::DebugSummaryGrid,
    ];

    /// Есть ли такая страница (подстраница пункта-переключателя не существует).
    pub fn exists(self) -> bool {
        match self {
            SettingsPage::Main
            | SettingsPage::Video
            | SettingsPage::VideoHdrStandard
            | SettingsPage::VideoAudioQuality
            | SettingsPage::VideoStorageDestination
            | SettingsPage::Denoise
            | SettingsPage::Advanced
            | SettingsPage::Debug => true,
            SettingsPage::Choice(item) => Self::CHOICE_ITEMS.contains(&item),
        }
    }
}

/// Что сделало «назад».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackOutcome {
    /// Вернулись на предыдущую страницу.
    PoppedToParent,
    /// Закрыли страницу целиком (вернулись к камере).
    ClosedPage,
    /// Страница и не была открыта.
    NothingOpen,
}

/// Стопка открытых страниц; пуста — страница настроек закрыта.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsRoute {
    stack: Vec<SettingsPage>,
}

impl SettingsRoute {
    /// Открыта ли страница настроек (любая).
    pub fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    /// Верхняя страница; `None` — закрыто.
    pub fn current(&self) -> Option<SettingsPage> {
        self.stack.last().copied()
    }

    /// Страница, на которую ведёт «назад» (её имя стоит на кнопке); `None` — «назад» ведёт к камере.
    pub fn parent(&self) -> Option<SettingsPage> {
        let depth = self.stack.len();
        depth.checked_sub(2).and_then(|index| self.stack.get(index)).copied()
    }

    /// Глубина стопки (1 — главная).
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    pub(crate) fn open_main(&mut self) {
        self.stack.clear();
        self.stack.push(SettingsPage::Main);
    }

    pub(crate) fn push(&mut self, page: SettingsPage) {
        self.stack.push(page);
    }

    pub(crate) fn back(&mut self) -> BackOutcome {
        match self.stack.len() {
            0 => BackOutcome::NothingOpen,
            1 => {
                self.stack.clear();
                BackOutcome::ClosedPage
            }
            _ => {
                self.stack.pop();
                BackOutcome::PoppedToParent
            }
        }
    }
}
