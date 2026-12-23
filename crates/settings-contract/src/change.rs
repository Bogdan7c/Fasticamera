//! Намерения изменения настроек: экран шлёт [`SettingChange`], владелец решает, что с ним делать.

use video_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioFormat, AudioFormatKind, AudioGainDb, AudioLimiterToggle,
    AudioPipelineMode, AudioSourceKind, BitratePreset, DualCamToggle, HdrStandard, LowSpaceWarningThreshold,
    Mp4MuxerBackend, PanResponseCurve, PcmBitDepth, PipAspectRatio, PipGeometry, SlowMoBehavior, StabilizationMode,
    StabilizationSensitivity, StorageDestination, TorchVideoMode, VideoCodec, VideoColorProfile, ViewAssistMode,
    WindFilterHpf,
};

use crate::advanced::{LensShadingSetting, MediaFolder, MeteringOwner};
use crate::aids::{Aid, Haptics};
use crate::debug::FlightRecorderSwitch;
use crate::debug_grid::SummaryGridSetting;
use crate::debug_layers::{DebugLayer, LayerSwitch};
use crate::debug_pause_preview::PausePreviewSwitch;
use crate::debug_raw_scene::RawSceneSwitch;
use crate::debug_reference_frames::ReferenceFramesSwitch;
use crate::debug_warp_grid::WarpGridSetting;
use crate::denoise::{
    AutoDenoisePresetSetting, DenoiseLayerToggle, DenoiseModeSetting, DenoisePolicySetting, DenoiseStrengthSetting,
    ImageAlignmentSetting,
};
use crate::exposure::{
    EvRange, EvStep, FlickerProtection, LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting,
};
use crate::look::StartupPreset;
use crate::metering_period::MeteringPeriod;
use crate::photo::{DngModeSetting, FrontMirror, PhotoFormat};
use crate::preserve::Preserve;
use crate::quality::EncoderQuality;
use crate::timer::TimerSlotsDraft;
use crate::video::{AutoLowLightFpsSetting, LockCameraSetting, MotionShutterCapSetting, VideoRecordSoundSetting};
use crate::video_quick::VideoQuickChoice;
use crate::white::{ThumbSide, WhiteFollowSpeed, WhiteOnReturn};

/// Когда изменение настройки начинает работать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApplyMoment {
    /// Сразу.
    Immediately,
    /// Со следующего снимка (идущий снимок не меняется).
    NextShot,
    /// Со следующей видеозаписи (идущая запись не меняет параметры потока/контейнера).
    NextRecording,
    /// При следующем запуске приложения.
    NextLaunch,
}

/// Идентификатор пункта настроек (по одному на пункт экрана).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingItem {
    /// Формат фото.
    PhotoFormat,
    /// Режим DNG (нетронутый / очищенный).
    DngMode,
    /// Качество HEIF.
    HeifQuality,
    /// Зеркало фронталки.
    MirrorFront,
    /// Защита от мерцания.
    Flicker,
    /// Шаг EV.
    EvStep,
    /// Размах EV.
    EvRange,
    /// Приоритет частоты кадров / выдержки в темноте.
    LowLightPriority,
    /// Порог ISO до снижения частоты кадров в темноте.
    LowLightIsoThreshold,
    /// Потолок авто-выдержки фото в темноте.
    LowLightMaxShutter,
    /// Белое при возврате.
    WhiteOnReturn,
    /// Скорость слежения за белым.
    WhiteFollowSpeed,
    /// Сторона кнопки белого.
    WhiteButtonSide,
    /// Пресет при запуске.
    StartupPreset,
    /// Слоты таймера.
    TimerSlots,
    /// Сохранять aspect.
    PreserveAspect,
    /// Сохранять RAW.
    PreserveRaw,
    /// Сохранять EV.
    PreserveExposure,
    /// Сохранять разрешение и FPS видео.
    PreserveVideoFormat,
    /// Сохранять цвет/LOG видео.
    PreserveVideoColor,
    /// Сохранять режим стабилизации видео.
    PreserveVideoStabilization,
    /// Сетка.
    Grid,
    /// Уровень.
    Level,
    /// Вибро-отклик.
    Haptics,
    /// Качество JPEG.
    JpegQuality,
    /// Коррекция виньетирования.
    LensShading,
    /// Кто замеряет экспозицию.
    Metering,
    /// Как часто наша автоматика замеряет яркость (каждый N-й кадр).
    MeteringPeriod,
    /// Папка снимков.
    MediaFolder,
    /// Политика шумодава (Auto / Manual).
    DenoisePolicy,
    /// Пресет авто-политики шумодава (Balanced / Quality / Eco).
    DenoiseAutoPreset,
    /// Режим шумодава превью и видео.
    DenoisePreviewMode,
    /// Режим шумодава снимка.
    DenoisePhotoMode,
    /// Общая сила шумодава (Light / Standard / Strong).
    DenoiseStrength,
    /// Уточнение совмещения кадров по картинке.
    DenoiseImageAlignment,
    /// Ручной тумблер коррекции горячих пикселей.
    DenoiseHotPixels,
    /// Ручной тумблер временного слоя CR5.
    DenoiseTemporal,
    /// Ручной тумблер пространственного прохода.
    DenoiseSpatial,
    /// Разрешение видео.
    VideoResolution,
    /// Частота кадров видео.
    VideoFps,
    /// Кодек видео.
    VideoCodec,
    /// Цветовой профиль видео.
    VideoColorProfile,
    /// View Assist для LOG-режима.
    VideoViewAssist,
    /// Пресет битрейта видео.
    VideoBitratePreset,
    /// Режим стабилизации видео.
    VideoStabilizationMode,
    /// Чувствительность стабилизации видео.
    VideoStabilizationSensitivity,
    /// Реакция стабилизации на быструю панораму (`A1`).
    VideoStabilizationPanResponse,
    /// Потолок выдержки видео ради резкости в `Action` / `Horizon`.
    VideoMotionShutterCap,
    /// Система захвата звука видео (Вендорская / Своя).
    VideoAudioPipeline,
    /// Формат звука видео (AAC / WAV LPCM).
    VideoAudioFormat,
    /// Источник звука видео.
    VideoAudioSource,
    /// Усиление DSP звука видео, дБ.
    VideoAudioGainDb,
    /// Лимитер перегруза в DSP звука видео.
    VideoAudioLimiter,
    /// Фильтр ветра (HPF) в DSP звука видео.
    VideoAudioWindHpf,
    /// Канальность звука (моно / стерео).
    VideoAudioChannels,
    /// Папка/USB OTG для сохранения видео.
    VideoStorageDestination,
    /// Выбор муксера для `.mp4` (`VD22`).
    VideoMp4Muxer,
    /// Порог предупреждения о свободном месте.
    VideoLowSpaceWarning,
    /// Тумблер режима Dual-Cam.
    VideoDualCamEnabled,
    /// Пропорции окошка PiP в Dual-Cam (`3:4` по ум. или `9:16`).
    VideoDualCamPipAspect,
    /// Геометрия окошка PiP в Dual-Cam.
    VideoDualCamPip,
    /// Поведение Slow-Mo 120 fps.
    VideoSlowMoBehavior,
    /// Блокировка смены объективов во время записи.
    VideoLockCamera,
    /// Авто-снижение FPS в темноте.
    VideoAutoLowLightFps,
    /// Режим фонарика в видео.
    VideoTorch,
    /// Звук старта/стопа видеозаписи.
    VideoRecordSound,
    /// Журнал «чёрного ящика» (Flight Recorder).
    FlightRecorder,
    /// Тумблер «All Layers» журнала.
    DebugAllLayers,
    /// Тумблер одного слоя журнала (все слои — один пункт: у них общие правила и момент вступления в силу).
    DebugLayer,
    /// Сетка зон сводки шейдера (4×4 / 8×8 / 16×16).
    DebugSummaryGrid,
    /// Тумблер «Full Warp Grid»: подробность сетки искажения стабилизатора в журнале.
    DebugWarpGrid,
    /// Тумблер «RAW Scene»: кнопка записи в режиме ВИДЕО снимает сцену вместо видео. Поток камеры пересобирается при
    /// следующем взводе видео или закрытии настроек — это делает приложение (E100).
    DebugRawScene,
    /// Тумблер «Reference Frames»: RAW-сцена сохраняет кадры-эталоны (FR124), действует со следующей сцены.
    DebugReferenceFrames,
    /// Тумблер «Pause Preview»: пока сцены раздаются по сети, камера на паузе (решает экран, исполняет приложение).
    DebugPausePreview,
}

impl SettingItem {
    /// Когда изменение пункта вступает в силу (экран показывает подсказку).
    pub const fn apply_moment(self) -> ApplyMoment {
        match self {
            Self::PhotoFormat
            | Self::DngMode
            | Self::HeifQuality
            | Self::JpegQuality
            | Self::MirrorFront
            | Self::MediaFolder
            | Self::DenoisePhotoMode => ApplyMoment::NextShot,
            Self::VideoResolution
            | Self::VideoFps
            | Self::VideoCodec
            | Self::VideoColorProfile
            | Self::VideoBitratePreset
            | Self::VideoAudioPipeline
            | Self::VideoAudioFormat
            | Self::VideoAudioSource
            | Self::VideoAudioChannels
            | Self::VideoStorageDestination
            | Self::VideoMp4Muxer
            | Self::VideoDualCamEnabled
            | Self::VideoSlowMoBehavior => ApplyMoment::NextRecording,
            Self::Metering | Self::StartupPreset => ApplyMoment::NextLaunch,
            Self::Flicker
            | Self::EvStep
            | Self::EvRange
            | Self::LowLightPriority
            | Self::LowLightIsoThreshold
            | Self::LowLightMaxShutter
            | Self::WhiteOnReturn
            | Self::WhiteFollowSpeed
            | Self::WhiteButtonSide
            | Self::TimerSlots
            | Self::PreserveAspect
            | Self::PreserveRaw
            | Self::PreserveExposure
            | Self::PreserveVideoFormat
            | Self::PreserveVideoColor
            | Self::PreserveVideoStabilization
            | Self::Grid
            | Self::Level
            | Self::Haptics
            | Self::LensShading
            | Self::MeteringPeriod
            | Self::DenoisePolicy
            | Self::DenoiseAutoPreset
            | Self::DenoisePreviewMode
            | Self::DenoiseStrength
            | Self::DenoiseImageAlignment
            | Self::DenoiseHotPixels
            | Self::DenoiseTemporal
            | Self::DenoiseSpatial
            | Self::VideoViewAssist
            | Self::VideoStabilizationMode
            | Self::VideoStabilizationSensitivity
            | Self::VideoStabilizationPanResponse
            | Self::VideoMotionShutterCap
            | Self::VideoAudioGainDb
            | Self::VideoAudioLimiter
            | Self::VideoAudioWindHpf
            | Self::VideoLowSpaceWarning
            | Self::VideoDualCamPipAspect
            | Self::VideoDualCamPip
            | Self::VideoLockCamera
            | Self::VideoAutoLowLightFps
            | Self::VideoTorch
            | Self::VideoRecordSound
            // Снимок меняется сразу; смену во время записи владелец журнала сам откладывает до следующей записи.
            | Self::FlightRecorder
            | Self::DebugAllLayers
            | Self::DebugLayer
            | Self::DebugSummaryGrid
            | Self::DebugWarpGrid
            | Self::DebugRawScene
            | Self::DebugReferenceFrames
            | Self::DebugPausePreview => ApplyMoment::Immediately,
        }
    }
}

/// Одно изменение настройки: пункт вместе с новым значением.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingChange {
    /// Формат фото.
    PhotoFormat(PhotoFormat),
    /// Режим DNG (нетронутый / очищенный).
    DngMode(DngModeSetting),
    /// Качество HEIF.
    HeifQuality(EncoderQuality),
    /// Зеркало фронталки.
    MirrorFront(FrontMirror),
    /// Защита от мерцания.
    Flicker(FlickerProtection),
    /// Шаг EV.
    EvStep(EvStep),
    /// Размах EV.
    EvRange(EvRange),
    /// Приоритет частоты кадров / выдержки в темноте.
    LowLightPriority(LowLightPrioritySetting),
    /// Порог ISO до снижения частоты кадров в темноте.
    LowLightIsoThreshold(LowLightIsoThreshold),
    /// Потолок авто-выдержки фото в темноте.
    LowLightMaxShutter(LowLightMaxShutter),
    /// Белое при возврате.
    WhiteOnReturn(WhiteOnReturn),
    /// Скорость слежения.
    WhiteFollowSpeed(WhiteFollowSpeed),
    /// Сторона кнопки белого.
    WhiteButtonSide(ThumbSide),
    /// Пресет при запуске.
    StartupPreset(StartupPreset),
    /// Слоты таймера (черновик: порядок проверяет владелец настроек).
    TimerSlots(TimerSlotsDraft),
    /// Сохранять aspect.
    PreserveAspect(Preserve),
    /// Сохранять RAW.
    PreserveRaw(Preserve),
    /// Сохранять EV.
    PreserveExposure(Preserve),
    /// Сохранять разрешение и FPS видео.
    PreserveVideoFormat(Preserve),
    /// Сохранять цвет/LOG видео.
    PreserveVideoColor(Preserve),
    /// Сохранять режим стабилизации видео.
    PreserveVideoStabilization(Preserve),
    /// Сетка.
    Grid(Aid),
    /// Уровень.
    Level(Aid),
    /// Вибро-отклик.
    Haptics(Haptics),
    /// Качество JPEG.
    JpegQuality(EncoderQuality),
    /// Коррекция виньетирования.
    LensShading(LensShadingSetting),
    /// Кто замеряет экспозицию.
    Metering(MeteringOwner),
    /// Как часто наша автоматика замеряет яркость (каждый N-й кадр).
    MeteringPeriod(MeteringPeriod),
    /// Папка снимков.
    MediaFolder(MediaFolder),
    /// Политика шумодава (Auto / Manual).
    DenoisePolicy(DenoisePolicySetting),
    /// Пресет авто-политики шумодава.
    DenoiseAutoPreset(AutoDenoisePresetSetting),
    /// Режим шумодава превью и видео.
    DenoisePreviewMode(DenoiseModeSetting),
    /// Режим шумодава снимка.
    DenoisePhotoMode(DenoiseModeSetting),
    /// Общая сила шумодава (Light / Standard / Strong).
    DenoiseStrength(DenoiseStrengthSetting),
    /// Уточнение совмещения кадров по картинке.
    DenoiseImageAlignment(ImageAlignmentSetting),
    /// Ручной тумблер коррекции горячих пикселей.
    DenoiseHotPixels(DenoiseLayerToggle),
    /// Ручной тумблер временного слоя CR5.
    DenoiseTemporal(DenoiseLayerToggle),
    /// Ручной тумблер пространственного прохода.
    DenoiseSpatial(DenoiseLayerToggle),
    /// Живой быстрый выбор с экрана VIDEO (поповер формата, меню): умолчание в `Settings` не меняется.
    VideoQuick(VideoQuickChoice),
    /// Умолчание из `Settings → Video`; живое значение сразу следует за ним (решение 09.12.2026, пункт A).
    VideoDefault(VideoQuickChoice),
    /// Предпочтённый стандарт HDR (`HLG / PQ`): все HDR-профили переходят на него, режим цвета не меняется.
    VideoHdrStandard(HdrStandard),
    /// Вид звукового формата (`AAC / WAV`): формат получает своё запомненное качество.
    VideoAudioFormatKind(AudioFormatKind),
    /// Битрейт AAC (запоминается для AAC; если активен AAC — применяется сразу).
    VideoAacBitrate(AacBitrateKbps),
    /// Разрядность WAV (запоминается для WAV; если активен WAV — применяется сразу).
    VideoWavBitDepth(PcmBitDepth),
    /// Кодек видео.
    VideoCodec(VideoCodec),
    /// Живой цветовой профиль целиком (HDR-профиль заодно выбирает стандарт HDR).
    ///
    /// Экран так больше не говорит (поповер шлёт `VideoQuick(ColorMode)`): вариант оставлен для диагностического
    /// сценария `scenario/camera/video_ui_smoke.rs`, которому нужен точный профиль (`HLG` против `HDR10 PQ`).
    VideoColorProfile(VideoColorProfile),
    /// Живой View Assist; экран шлёт `VideoQuick(ViewAssist)`, вариант оставлен для сценария `video_ui_smoke.rs`.
    VideoViewAssist(ViewAssistMode),
    /// Пресет битрейта видео.
    VideoBitratePreset(BitratePreset),
    /// Живой режим стабилизации; экран шлёт `VideoQuick(Stabilization)`, вариант оставлен для сценария
    /// `video_ui_smoke.rs`.
    VideoStabilizationMode(StabilizationMode),
    /// Чувствительность стабилизации видео.
    VideoStabilizationSensitivity(StabilizationSensitivity),
    /// Реакция стабилизации на быструю панораму.
    VideoStabilizationPanResponse(PanResponseCurve),
    /// Потолок выдержки видео ради резкости в `Action` / `Horizon`.
    VideoMotionShutterCap(MotionShutterCapSetting),
    /// Аудиосистема видеозаписи.
    VideoAudioPipeline(AudioPipelineMode),
    /// Формат звуковой дорожки видео целиком (качество запоминается для своего вида формата).
    VideoAudioFormat(AudioFormat),
    /// Источник звука видео.
    VideoAudioSource(AudioSourceKind),
    /// Усиление DSP звука видео, дБ.
    VideoAudioGainDb(AudioGainDb),
    /// Лимитер перегруза в DSP.
    VideoAudioLimiter(AudioLimiterToggle),
    /// Фильтр ветра (HPF) в DSP.
    VideoAudioWindHpf(WindFilterHpf),
    /// Моно или стерео для звука.
    VideoAudioChannels(AudioChannelLayout),
    /// Место сохранения видео (MediaStore / SAF / USB OTG).
    VideoStorageDestination(StorageDestination),
    /// Выбор муксера `.mp4` (`VD22`).
    VideoMp4Muxer(Mp4MuxerBackend),
    /// Порог предупреждения о свободном месте.
    VideoLowSpaceWarning(LowSpaceWarningThreshold),
    /// Включённость Dual-Cam.
    VideoDualCamEnabled(DualCamToggle),
    /// Пропорции окошка PiP в Dual-Cam.
    VideoDualCamPipAspect(PipAspectRatio),
    /// Геометрия окошка PiP в Dual-Cam.
    VideoDualCamPip(PipGeometry),
    /// Поведение Slow-Mo.
    VideoSlowMoBehavior(SlowMoBehavior),
    /// Блокировка смены камер во время записи.
    VideoLockCamera(LockCameraSetting),
    /// Авто-снижение FPS в темноте.
    VideoAutoLowLightFps(AutoLowLightFpsSetting),
    /// Фонарик в видео (только живое состояние: при запуске всегда `Off`).
    VideoTorch(TorchVideoMode),
    /// Звуки старта/стопа видеозаписи.
    VideoRecordSound(VideoRecordSoundSetting),
    /// Журнал «чёрного ящика» (Flight Recorder).
    FlightRecorder(FlightRecorderSwitch),
    /// Тумблер «All Layers»: выбранный набор слоёв не стирается.
    DebugAllLayers(LayerSwitch),
    /// Тумблер одного слоя журнала (набор «All Layers» не трогается).
    DebugLayer { layer: DebugLayer, switch: LayerSwitch },
    /// Сторона сетки зон сводки шейдера.
    DebugSummaryGrid(SummaryGridSetting),
    /// Подробность сетки искажения стабилизатора (сводка или полная сетка каждого кадра).
    DebugWarpGrid(WarpGridSetting),
    /// Тумблер «RAW Scene».
    DebugRawScene(RawSceneSwitch),
    /// Тумблер «Reference Frames».
    DebugReferenceFrames(ReferenceFramesSwitch),
    /// Тумблер «Pause Preview».
    DebugPausePreview(PausePreviewSwitch),
}

impl SettingChange {
    /// Какой пункт меняется.
    pub const fn item(&self) -> SettingItem {
        match self {
            Self::PhotoFormat(_) => SettingItem::PhotoFormat,
            Self::DngMode(_) => SettingItem::DngMode,
            Self::HeifQuality(_) => SettingItem::HeifQuality,
            Self::MirrorFront(_) => SettingItem::MirrorFront,
            Self::Flicker(_) => SettingItem::Flicker,
            Self::EvStep(_) => SettingItem::EvStep,
            Self::EvRange(_) => SettingItem::EvRange,
            Self::LowLightPriority(_) => SettingItem::LowLightPriority,
            Self::LowLightIsoThreshold(_) => SettingItem::LowLightIsoThreshold,
            Self::LowLightMaxShutter(_) => SettingItem::LowLightMaxShutter,
            Self::WhiteOnReturn(_) => SettingItem::WhiteOnReturn,
            Self::WhiteFollowSpeed(_) => SettingItem::WhiteFollowSpeed,
            Self::WhiteButtonSide(_) => SettingItem::WhiteButtonSide,
            Self::StartupPreset(_) => SettingItem::StartupPreset,
            Self::TimerSlots(_) => SettingItem::TimerSlots,
            Self::PreserveAspect(_) => SettingItem::PreserveAspect,
            Self::PreserveRaw(_) => SettingItem::PreserveRaw,
            Self::PreserveExposure(_) => SettingItem::PreserveExposure,
            Self::PreserveVideoFormat(_) => SettingItem::PreserveVideoFormat,
            Self::PreserveVideoColor(_) => SettingItem::PreserveVideoColor,
            Self::PreserveVideoStabilization(_) => SettingItem::PreserveVideoStabilization,
            Self::Grid(_) => SettingItem::Grid,
            Self::Level(_) => SettingItem::Level,
            Self::Haptics(_) => SettingItem::Haptics,
            Self::JpegQuality(_) => SettingItem::JpegQuality,
            Self::LensShading(_) => SettingItem::LensShading,
            Self::Metering(_) => SettingItem::Metering,
            Self::MeteringPeriod(_) => SettingItem::MeteringPeriod,
            Self::MediaFolder(_) => SettingItem::MediaFolder,
            Self::DenoisePolicy(_) => SettingItem::DenoisePolicy,
            Self::DenoiseAutoPreset(_) => SettingItem::DenoiseAutoPreset,
            Self::DenoisePreviewMode(_) => SettingItem::DenoisePreviewMode,
            Self::DenoisePhotoMode(_) => SettingItem::DenoisePhotoMode,
            Self::DenoiseStrength(_) => SettingItem::DenoiseStrength,
            Self::DenoiseImageAlignment(_) => SettingItem::DenoiseImageAlignment,
            Self::DenoiseHotPixels(_) => SettingItem::DenoiseHotPixels,
            Self::DenoiseTemporal(_) => SettingItem::DenoiseTemporal,
            Self::DenoiseSpatial(_) => SettingItem::DenoiseSpatial,
            Self::VideoQuick(choice) | Self::VideoDefault(choice) => choice.item(),
            Self::VideoHdrStandard(_) => SettingItem::VideoColorProfile,
            Self::VideoAudioFormatKind(_) | Self::VideoAacBitrate(_) | Self::VideoWavBitDepth(_) => {
                SettingItem::VideoAudioFormat
            }
            Self::VideoCodec(_) => SettingItem::VideoCodec,
            Self::VideoColorProfile(_) => SettingItem::VideoColorProfile,
            Self::VideoViewAssist(_) => SettingItem::VideoViewAssist,
            Self::VideoBitratePreset(_) => SettingItem::VideoBitratePreset,
            Self::VideoStabilizationMode(_) => SettingItem::VideoStabilizationMode,
            Self::VideoStabilizationSensitivity(_) => SettingItem::VideoStabilizationSensitivity,
            Self::VideoStabilizationPanResponse(_) => SettingItem::VideoStabilizationPanResponse,
            Self::VideoMotionShutterCap(_) => SettingItem::VideoMotionShutterCap,
            Self::VideoAudioPipeline(_) => SettingItem::VideoAudioPipeline,
            Self::VideoAudioFormat(_) => SettingItem::VideoAudioFormat,
            Self::VideoAudioSource(_) => SettingItem::VideoAudioSource,
            Self::VideoAudioGainDb(_) => SettingItem::VideoAudioGainDb,
            Self::VideoAudioLimiter(_) => SettingItem::VideoAudioLimiter,
            Self::VideoAudioWindHpf(_) => SettingItem::VideoAudioWindHpf,
            Self::VideoAudioChannels(_) => SettingItem::VideoAudioChannels,
            Self::VideoStorageDestination(_) => SettingItem::VideoStorageDestination,
            Self::VideoMp4Muxer(_) => SettingItem::VideoMp4Muxer,
            Self::VideoLowSpaceWarning(_) => SettingItem::VideoLowSpaceWarning,
            Self::VideoDualCamEnabled(_) => SettingItem::VideoDualCamEnabled,
            Self::VideoDualCamPipAspect(_) => SettingItem::VideoDualCamPipAspect,
            Self::VideoDualCamPip(_) => SettingItem::VideoDualCamPip,
            Self::VideoSlowMoBehavior(_) => SettingItem::VideoSlowMoBehavior,
            Self::VideoLockCamera(_) => SettingItem::VideoLockCamera,
            Self::VideoAutoLowLightFps(_) => SettingItem::VideoAutoLowLightFps,
            Self::VideoTorch(_) => SettingItem::VideoTorch,
            Self::VideoRecordSound(_) => SettingItem::VideoRecordSound,
            Self::FlightRecorder(_) => SettingItem::FlightRecorder,
            Self::DebugAllLayers(_) => SettingItem::DebugAllLayers,
            Self::DebugLayer { .. } => SettingItem::DebugLayer,
            Self::DebugSummaryGrid(_) => SettingItem::DebugSummaryGrid,
            Self::DebugWarpGrid(_) => SettingItem::DebugWarpGrid,
            Self::DebugRawScene(_) => SettingItem::DebugRawScene,
            Self::DebugReferenceFrames(_) => SettingItem::DebugReferenceFrames,
            Self::DebugPausePreview(_) => SettingItem::DebugPausePreview,
        }
    }
}

/// Почему изменение отвергнуто.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RejectionReason {
    /// Слоты таймера не возрастают.
    #[error("слоты таймера должны строго возрастать (короткий < средний < длинный)")]
    TimerSlotsNotIncreasing,
    /// Режим стабилизации недоступен на выбранном формате записи (`Horizon` в `4K` на `50/60 к/с`).
    #[error("режим стабилизации недоступен на выбранном формате: {0:?}")]
    StabilizationUnavailable(video_contract::StabilizationUnavailable),
}

/// Изменение отвергнуто: состояние настроек не тронуто.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("настройка {item:?} отвергнута: {reason}")]
pub struct SettingRejected {
    /// Какой пункт.
    pub item: SettingItem,
    /// Почему.
    pub reason: RejectionReason,
}
