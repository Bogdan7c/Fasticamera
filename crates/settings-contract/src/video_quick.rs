//! Быстрые видео-переключатели: «умолчание + быстрый выбор», как в фото и на iPhone
//! (решение владельца 09.12.2026, пункт A).
//!
//! # Модель
//! * `Settings → Video` хранит **умолчания** ([`VideoQuickDefaults`], поле `AppSettings::video_defaults`).
//! * Быстрые ручки экрана VIDEO (поповер формата: разрешение, FPS, цвет, View Assist; меню: стабилизация)
//!   меняют **живое** значение — поля `AppSettings::video`. Все потребители (экран, рендер, запись, движок)
//!   читают только `AppSettings::video`: это и есть действующее значение.
//! * Смена умолчания в `Settings` сразу ставит и живое значение — экран показывает новое умолчание.
//! * Тумблер `Preserve` группы: `Keep` — живое значение переживает перезапуск; `Reset` — при запуске
//!   живое значение заменяется умолчанием ([`AppSettings::prepare_video_for_launch`]).
//!
//! # Инварианты
//! 1. Любой HDR-профиль (и в умолчании, и в живом значении) — это профиль предпочтённого стандарта
//!    `VideoSettings::hdr_standard`. Режим цвета (`SDR/HDR/LOG`) и стандарт HDR — две независимые настройки.
//! 2. Качество активного звукового формата совпадает с запомненным качеством этого формата
//!    (`VideoSettings::audio_quality`); качество другого формата при переключении не теряется.
//! 3. Фонарик видео — только живое состояние: при запуске всегда `Off` (по аналогии с решением 348).
//! 4. Режим стабилизации совместим с форматом (`разрешение × частота`) своего набора — живого и умолчаний
//!    (решение 10.12.2026: `Horizon` в `4K` только до `30 к/с`; правило — в [`crate::video_stabilization_rule`]).

use serde::{Deserialize, Serialize};
use video_contract::{
    AacBitrateKbps, AudioFormat, AudioFormatKind, HdrStandard, HdrStandardOfProfile, PcmBitDepth, StabilizationMode,
    TorchVideoMode, VideoColorMode, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode,
};

use crate::change::SettingItem;
use crate::preserve::{Preserve, PreserveSettings};
use crate::settings::AppSettings;
use crate::video::VideoSettings;

/// Группа быстрых видео-переключателей, которой управляет один тумблер «Сохранять …».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoQuickGroup {
    /// Разрешение и FPS (`Preserve → Video Format`).
    Format,
    /// Цветовой режим и View Assist (`Preserve → Video Color`).
    Color,
    /// Режим стабилизации (`Preserve → Stabilization`).
    Stabilization,
}

impl VideoQuickGroup {
    /// Все группы.
    pub const ALL: [Self; 3] = [Self::Format, Self::Color, Self::Stabilization];

    /// Тумблер «Сохранять …» этой группы.
    pub const fn preserve_in(self, preserve: &PreserveSettings) -> Preserve {
        match self {
            Self::Format => preserve.video_format,
            Self::Color => preserve.video_color,
            Self::Stabilization => preserve.video_stabilization,
        }
    }
}

/// Одно значение быстрого видео-переключателя (для живого выбора и для умолчания одинаково).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoQuickChoice {
    /// Разрешение.
    Resolution(VideoResolution),
    /// Частота кадров.
    Fps(VideoFps),
    /// Цветовой режим; для `HDR` стандарт берётся из `VideoSettings::hdr_standard`.
    ColorMode(VideoColorMode),
    /// Просмотр LOG на экране.
    ViewAssist(ViewAssistMode),
    /// Режим стабилизации.
    Stabilization(StabilizationMode),
}

impl VideoQuickChoice {
    /// Группа «Сохранять …», к которой относится значение.
    pub const fn group(self) -> VideoQuickGroup {
        match self {
            Self::Resolution(_) | Self::Fps(_) => VideoQuickGroup::Format,
            Self::ColorMode(_) | Self::ViewAssist(_) => VideoQuickGroup::Color,
            Self::Stabilization(_) => VideoQuickGroup::Stabilization,
        }
    }

    /// Пункт экрана настроек, которому соответствует значение.
    pub const fn item(self) -> SettingItem {
        match self {
            Self::Resolution(_) => SettingItem::VideoResolution,
            Self::Fps(_) => SettingItem::VideoFps,
            Self::ColorMode(_) => SettingItem::VideoColorProfile,
            Self::ViewAssist(_) => SettingItem::VideoViewAssist,
            Self::Stabilization(_) => SettingItem::VideoStabilizationMode,
        }
    }
}

/// Умолчания быстрых видео-переключателей (`Settings → Video`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoQuickDefaults {
    /// Разрешение по умолчанию.
    pub resolution: VideoResolution,
    /// FPS по умолчанию.
    pub fps: VideoFps,
    /// Цветовой профиль по умолчанию (HDR-профиль всегда предпочтённого стандарта, инвариант 1).
    pub color: VideoColorProfile,
    /// View Assist по умолчанию.
    pub view_assist: ViewAssistMode,
    /// Режим стабилизации по умолчанию.
    pub stabilization: StabilizationMode,
}

impl Default for VideoQuickDefaults {
    /// Заводские умолчания совпадают с живыми значениями заводского [`VideoSettings`] (один источник правды).
    fn default() -> Self {
        Self::taken_from(&VideoSettings::default())
    }
}

impl VideoQuickDefaults {
    /// Умолчания, равные текущим живым значениям (заводские умолчания, перенос старого файла).
    pub fn taken_from(video: &VideoSettings) -> Self {
        Self {
            resolution: video.resolution,
            fps: video.fps,
            color: video.color,
            view_assist: video.view_assist,
            stabilization: video.stabilization.mode,
        }
    }

    /// Умолчание уже равно этому выбору (повторный тап по отмеченной строке `Settings → Video`).
    ///
    /// Для цвета сравнивается режим (`SDR/HDR/LOG`): HDR-стандарт — отдельная настройка (инвариант 1).
    pub fn holds(&self, choice: VideoQuickChoice) -> bool {
        match choice {
            VideoQuickChoice::Resolution(resolution) => self.resolution == resolution,
            VideoQuickChoice::Fps(fps) => self.fps == fps,
            VideoQuickChoice::ColorMode(mode) => self.color.mode() == mode,
            VideoQuickChoice::ViewAssist(view_assist) => self.view_assist == view_assist,
            VideoQuickChoice::Stabilization(mode) => self.stabilization == mode,
        }
    }

    /// Возвращает живые значения группы к умолчанию (запуск с `Preserve = Reset`).
    fn reset_live_group(&self, group: VideoQuickGroup, live: &mut VideoSettings) {
        match group {
            VideoQuickGroup::Format => {
                live.resolution = self.resolution;
                live.fps = self.fps;
            }
            VideoQuickGroup::Color => {
                live.color = self.color;
                live.view_assist = self.view_assist;
            }
            VideoQuickGroup::Stabilization => live.stabilization.mode = self.stabilization,
        }
    }

    /// Записывает одно значение в умолчания.
    fn store(&mut self, choice: VideoQuickChoice, hdr_standard: HdrStandard) {
        match choice {
            VideoQuickChoice::Resolution(resolution) => self.resolution = resolution,
            VideoQuickChoice::Fps(fps) => self.fps = fps,
            VideoQuickChoice::ColorMode(mode) => self.color = VideoColorProfile::for_mode(mode, hdr_standard),
            VideoQuickChoice::ViewAssist(view_assist) => self.view_assist = view_assist,
            VideoQuickChoice::Stabilization(mode) => self.stabilization = mode,
        }
    }
}

impl VideoSettings {
    /// Записывает одно значение в живые поля (цвет `HDR` — по предпочтённому стандарту).
    fn store_live(&mut self, choice: VideoQuickChoice) {
        match choice {
            VideoQuickChoice::Resolution(resolution) => self.resolution = resolution,
            VideoQuickChoice::Fps(fps) => self.fps = fps,
            VideoQuickChoice::ColorMode(mode) => self.color = VideoColorProfile::for_mode(mode, self.hdr_standard),
            VideoQuickChoice::ViewAssist(view_assist) => self.view_assist = view_assist,
            VideoQuickChoice::Stabilization(mode) => self.stabilization.mode = mode,
        }
    }

    /// Выбор вида звукового формата (`AAC / WAV`): формат получает СВОЁ запомненное качество (инвариант 2).
    pub fn choose_audio_format_kind(&mut self, kind: AudioFormatKind) {
        self.audio.format = self.audio_quality.format_of(kind);
    }

    /// Битрейт AAC: запоминается для AAC; если сейчас AAC — применяется сразу.
    pub fn choose_aac_bitrate(&mut self, bitrate_kbps: AacBitrateKbps) {
        self.audio_quality.aac_bitrate = bitrate_kbps;
        if self.audio.format.kind() == AudioFormatKind::Aac {
            self.audio.format = AudioFormat::Aac { bitrate_kbps };
        }
    }

    /// Разрядность WAV: запоминается для WAV; если сейчас WAV — применяется сразу.
    pub fn choose_wav_depth(&mut self, bits: PcmBitDepth) {
        self.audio_quality.wav_depth = bits;
        if self.audio.format.kind() == AudioFormatKind::WavLpcm {
            self.audio.format = AudioFormat::WavLpcm { bits };
        }
    }

    /// Полный звуковой формат с качеством: становится активным и запоминается для своего вида.
    pub fn choose_audio_format(&mut self, format: AudioFormat) {
        self.audio.format = format;
        self.audio_quality.remember(format);
    }
}

impl AppSettings {
    /// Живой быстрый выбор с экрана VIDEO: умолчание в `Settings` не меняется.
    pub fn choose_video_live(&mut self, choice: VideoQuickChoice) {
        self.video.store_live(choice);
        // Новый формат мог отнять у выбранной стабилизации право на жизнь (`Horizon` в 4K на 50/60 к/с).
        self.video.settle_stabilization();
    }

    /// Умолчание из `Settings → Video`; живое значение сразу следует за НОВЫМ умолчанием.
    ///
    /// Повторный выбор уже действующего умолчания — пустая операция ([`AppSettings::video_default_holds`]):
    /// иначе тап по отмеченной строке «1080p» молча сбрасывал бы выбранное на экране съёмки живое 4K.
    pub fn choose_video_default(&mut self, choice: VideoQuickChoice) {
        if self.video_default_holds(choice) {
            return;
        }
        self.video_defaults.store(choice, self.video.hdr_standard);
        self.video.store_live(choice);
        // Живой формат и формат умолчаний у каждого свой: правило стабилизации применяется к обоим.
        self.settle_video_stabilization();
    }

    /// Умолчание уже равно выбору: [`AppSettings::choose_video_default`] ничего не изменит, живое значение тоже.
    pub fn video_default_holds(&self, choice: VideoQuickChoice) -> bool {
        self.video_defaults.holds(choice)
    }

    /// Живой цветовой профиль целиком (`SettingChange::VideoColorProfile`, диагностические сценарии).
    ///
    /// HDR-профиль одновременно выбирает стандарт HDR, чтобы не нарушить инвариант 1.
    pub fn choose_video_live_color_profile(&mut self, profile: VideoColorProfile) {
        if let HdrStandardOfProfile::Hdr(standard) = profile.hdr_standard() {
            self.choose_hdr_standard(standard);
        }
        self.video.color = profile;
    }

    /// Предпочтённый стандарт HDR: все HDR-профили (умолчание и живой) переходят на него (инвариант 1).
    pub fn choose_hdr_standard(&mut self, standard: HdrStandard) {
        self.video.hdr_standard = standard;
        if self.video.color.mode() == VideoColorMode::Hdr {
            self.video.color = standard.profile();
        }
        if self.video_defaults.color.mode() == VideoColorMode::Hdr {
            self.video_defaults.color = standard.profile();
        }
    }

    /// Приводит видео-настройки к состоянию запуска приложения.
    ///
    /// Группы с `Preserve = Reset` берут умолчания, фонарик выключается (инвариант 3), предпочтения
    /// HDR и качества звука выравниваются с действующими значениями (инварианты 1 и 2: старые файлы
    /// без этих полей). Зовётся и при чтении файла, и перед записью — в файле живые значения остаются
    /// только у групп с `Keep`.
    pub fn prepare_video_for_launch(&mut self) {
        for group in VideoQuickGroup::ALL {
            if group.preserve_in(&self.preserve) == Preserve::Reset {
                self.video_defaults.reset_live_group(group, &mut self.video);
            }
        }
        self.video.torch = TorchVideoMode::Off;
        self.align_hdr_standard_with_profiles();
        self.video.audio_quality.remember(self.video.audio.format);
        // Старый файл (или `Reset` одной группы при `Keep` другой) мог оставить недоступное сочетание.
        self.settle_video_stabilization();
    }

    /// Предпочтение HDR берётся у живого HDR-профиля, иначе у HDR-умолчания; затем все HDR-профили выравниваются.
    fn align_hdr_standard_with_profiles(&mut self) {
        let standard = match (
            self.video.color.hdr_standard(),
            self.video_defaults.color.hdr_standard(),
        ) {
            (HdrStandardOfProfile::Hdr(live), _) => live,
            (HdrStandardOfProfile::NotHdr, HdrStandardOfProfile::Hdr(default)) => default,
            (HdrStandardOfProfile::NotHdr, HdrStandardOfProfile::NotHdr) => self.video.hdr_standard,
        };
        self.choose_hdr_standard(standard);
    }
}
