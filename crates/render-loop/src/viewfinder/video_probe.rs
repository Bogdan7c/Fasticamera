//! Контракт приёмника видеокодера (измерительная проба 06a) между приложением, ящиком и потоком рендера.
//!
//! Здесь нет Vulkan: только команды подключения/отключения `Surface` видеокодера, итоги команд,
//! диагностика счёта отправленных кадров (`SENSOR_TIMESTAMP` + `present_id`) и явная классификация
//! каждого пропуска ([`VideoProbeDropEvent`], решение V1).
//!
//! По умолчанию проба ВЫКЛЮЧЕНА: пока не пришла команда [`VideoProbeCommand::Attach`], поток рендера
//! не выделяет ресурсов кодера и не добавляет никакой работы к кадрам видоискателя.

use std::sync::{Arc, Mutex};

use camera_contract::geometry::{PixelRect, PixelSize};
use serde::{Deserialize, Serialize};
use shell_contract::surface::NativeSurface;
use shell_contract::video_probe::VideoProbeDropReason;
use video_contract::{HorizonBehavior, StabilizationMode};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode, VideoOrientationHint, WarpGrid};

use super::video_still::VideoStillRequest;

/// Цветовой режим цепочки видеокодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeColorMode {
    /// 10 бит HLG (`VK_FORMAT_A2B10G10R10_UNORM_PACK32` / HLG BT.2020).
    #[default]
    Hlg10,
    /// 10 бит HDR10 PQ (`VK_FORMAT_A2B10G10R10_UNORM_PACK32` / SMPTE ST 2084 BT.2020).
    Pq10 {
        /// Номинальный пик HDR в нитах (обычно `1000`).
        nominal_peak_nits: u16,
    },
    /// 10 бит LOG ACEScct (Academy S-2016-001, AP1 D60).
    LogAcescct10,
    /// 8 бит SDR (`R8G8B8A8_UNORM` / BT.709).
    Sdr8,
}

/// Режим экранного `View Assist` во время записи видео (`A1`, без второго прохода ISP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoViewAssistMode {
    /// Плоский лог без кривой (по умолчанию для `ACEScct` LOG).
    #[default]
    FlatLog,
    /// Нейтральное кино-превью в `sRGB` / `Display P3` поверх одного `VideoOutputImage`.
    Rec709Preview,
}

/// Задел настроек экранных ассистентов `VA6` поверх `ImageCompositor`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct VideoAssistantOverlayConfig {
    /// Порог «зебры» по яркости сигнала (`0.0..=1.0`, `None` — выключена).
    pub zebra_threshold: Option<f32>,
    /// Ложные цвета экспозиции (`VA6`).
    pub false_color: bool,
    /// Подсветка резкости (`VA6`).
    pub focus_peaking: bool,
}

/// Целевой размер буфера видеокодера (обычно 3840×2160 или 1920×1080).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoProbeTargetExtent {
    /// Ширина кодируемого видео, пиксели.
    pub width: u32,
    /// Высота кодируемого видео, пиксели.
    pub height: u32,
}

/// Режим конвейера видеопробы / видеозаписи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeChainMode {
    /// Единый видео-конвейер 16b (`VideoCrop` → `FusedDenoiser`/`FrontPass` → `VideoFastIsp`):
    /// один 4K/1080p проход питает кодер и превью без второго прохода ISP.
    #[default]
    UnifiedVideoIsp,
    /// Прежний совместимый путь (06a): `ViewfinderIsp` на экране + билинейное растяжение в кодере.
    LegacyViewfinderUpscale,
}

/// Профиль шумоподавления, выбранный для активного видеопотока (`DN117`, `16b`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoDenoiseProfile {
    Video1080p,
    Video4k30,
    Video4k60,
}

/// Снимок активной 2D-сетки варпа для точной обратной проекции тап-фокуса (`screen -> sensor`).
#[derive(Debug, Clone)]
pub struct ActiveWarpSnapshot {
    /// Сетка варпа стабилизированного кадра (`video-stabilization`).
    pub grid: Arc<WarpGrid>,
    /// Исходный прямоугольник 16:9 в буфере камеры (которым `camera-screen` переводит тап экрана).
    pub crop_rect: PixelRect,
    /// Размер активной области сенсора (`StreamPassport::sensor_area`) для нормировки `SensorPoint`.
    pub active_array_size: PixelSize,
}

/// Потокобезопасный ящик последней активной сетки стабилизации (`ActiveWarpSnapshot`).
///
/// Пишет поток рендера при каждом готовом кадре стабилизатора (или очищает при остановке);
/// читает UI/порт команд камеры только в момент тапа (`FocusAndExposeAt` / `LockFocusAndExposureAt`).
#[derive(Debug, Clone, Default)]
pub struct ActiveWarpGridSlot {
    inner: Arc<Mutex<Option<ActiveWarpSnapshot>>>,
}

impl ActiveWarpGridSlot {
    /// Читает снимок активной сетки (`None`, если стабилизатор выключен или ещё накапливает look-ahead).
    pub fn snapshot(&self) -> Option<ActiveWarpSnapshot> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Обновляет снимок активной сетки.
    pub fn set(&self, snapshot: ActiveWarpSnapshot) {
        *self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(snapshot);
    }

    /// Сбрасывает активную сетку (остановка/отключение стабилизатора).
    pub fn clear(&self) {
        *self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Конфигурация живой GPU-стабилизации при подключении видеопотока (`VideoProbeCommand::Attach`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoStabilizationAttachConfig {
    /// Пользовательский режим стабилизации (`Off / Standard / Action / Horizon`).
    pub mode: StabilizationMode,
    /// Глубина скользящего окна `look-ahead` (0 для `Off`, по умолчанию 3 для активного режима).
    pub look_ahead_frames: usize,
    /// Целевое поведение горизонта (`Disabled / Leveling / Full360Lock`).
    pub horizon_behavior: HorizonBehavior,
    /// Учёт оптостаба объектива (`PureGyro` или `HybridWithOis`).
    pub ois_mode: OisCompensationMode,
    /// Политика кропа для 4K Horizon Leveling (`NoUpscale` или `FixedScale`).
    pub horizon_crop_policy: HorizonLevelingCropPolicy,
    /// Целевая ориентация ролика для верного удержания горизонта в портрете/ландшафте.
    pub orientation_hint: VideoOrientationHint,
}

impl Default for VideoStabilizationAttachConfig {
    fn default() -> Self {
        Self {
            mode: StabilizationMode::Off,
            look_ahead_frames: 0,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            orientation_hint: VideoOrientationHint::Landscape0,
        }
    }
}

/// Запрос на подключение входной `Surface` аппаратного видеокодера.
#[derive(Debug)]
pub struct VideoProbeAttachRequest {
    /// Окно входной `Surface` из `MediaCodec.createInputSurface()`.
    pub surface: NativeSurface,
    /// Размер swapchain кодера.
    pub extent: VideoProbeTargetExtent,
    /// Цветовой режим кодера (10-бит HLG или 8-бит SDR).
    pub color_mode: VideoProbeColorMode,
    /// Целевая частота кадров видео (например 30 или 60; `0` трактуется как 30 к/с).
    pub fps: u32,
    /// Режим видеоцепочки (единый `UnifiedVideoIsp` 16b или прежний 06a для отладки).
    pub chain_mode: VideoProbeChainMode,
    /// Запас ячеек `2×2` вокруг кадра кодера для стабилизации внутри `4096×2304` (обычно `(0, 0)` или `(32, 18)`).
    pub stab_margin_cells: (u32, u32),
    /// Опциональная живая видеостабилизация в `VideoFastIsp` (сессия `video 07`).
    pub stabilization: Option<VideoStabilizationAttachConfig>,
}

/// Команда потоку рендера для управления приёмником видеопробы и видеозаписи.
///
/// Не `Clone` (`Attach` владеет `NativeSurface`, `CaptureVideoStill` — одноразовым каналом ответа) и
/// не схлопывается в почтовом ящике: порядок `Attach` / `Pause` / `Resume` / `Detach` сохраняется строго.
#[derive(Debug)]
pub enum VideoProbeCommand {
    /// Подключить swapchain кодера к уже активной камере и surface показа.
    Attach(VideoProbeAttachRequest),
    /// Отсоединить swapchain кодера (с предварительным ожиданием текущих сабмитов показа).
    Detach,
    /// Поставить отправку кадров в кодер на паузу (видоискатель продолжает жить, пропуски не считаются).
    Pause,
    /// Снять паузу и вычитать накопленную длительность пауз `paused_offset_ns` из `desiredPresentTime`.
    Resume { paused_offset_ns: i64 },
    /// Сменить экранный `View Assist` на лету без остановки записи и без второго прохода ISP.
    SetViewAssist(VideoViewAssistMode),
    /// Снять фото из активного `VideoFastIsp` без остановки записи и без смены режима сенсора.
    CaptureVideoStill(VideoStillRequest),
}

/// Вид выполненной команды видеопробы (хранится в журнале статуса потока).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoProbeCommandKind {
    Attach,
    Detach,
    Pause,
    Resume,
    SetViewAssist,
    CaptureVideoStill,
}

impl VideoProbeCommand {
    /// Возвращает вид команды до её перемещения в обработчик.
    pub fn kind(&self) -> VideoProbeCommandKind {
        match self {
            Self::Attach(_) => VideoProbeCommandKind::Attach,
            Self::Detach => VideoProbeCommandKind::Detach,
            Self::Pause => VideoProbeCommandKind::Pause,
            Self::Resume { .. } => VideoProbeCommandKind::Resume,
            Self::SetViewAssist(_) => VideoProbeCommandKind::SetViewAssist,
            Self::CaptureVideoStill(_) => VideoProbeCommandKind::CaptureVideoStill,
        }
    }

    /// Корректно отклоняет команду, когда бэкенд не поддерживает камеру (`Unsupported`).
    pub fn unsupported(self) -> VideoProbeCommandOutcome {
        if let Self::CaptureVideoStill(request) = self {
            let _ = request
                .responder
                .send(Err("бэкенд рендера не поддерживает видеофото".to_owned()));
        }
        VideoProbeCommandOutcome::Unsupported
    }

    /// Корректно отклоняет команду, когда surface показа не присоединена.
    pub fn reject_without_display(self, reason: &str) -> VideoProbeCommandOutcome {
        match self {
            Self::Detach => VideoProbeCommandOutcome::NothingToDetach,
            Self::CaptureVideoStill(request) => {
                let _ = request.responder.send(Err(reason.to_owned()));
                VideoProbeCommandOutcome::Rejected {
                    reason: reason.to_owned(),
                }
            }
            Self::Attach(_) | Self::Pause | Self::Resume { .. } | Self::SetViewAssist(_) => {
                VideoProbeCommandOutcome::Rejected {
                    reason: reason.to_owned(),
                }
            }
        }
    }
}

/// Итог обработки [`VideoProbeCommand`] бэкендом.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoProbeCommandOutcome {
    /// Команда выполнена: swapchain кодера подключён или отсоединен.
    Applied,
    /// Приёмник уже подключён; входящая `Surface` отпущена без замены текущего.
    AlreadyAttached,
    /// Просили `Detach`, но приёмник не был подключён.
    NothingToDetach,
    /// Бэкенд не поддерживает камеру/видеопробу или неисправен.
    Unsupported,
    /// Подключение невозможно на текущем состоянии (напр. нет surface показа) или отклонено swapchain.
    Rejected { reason: String },
}

/// Запись об одной обработанной команде видеопробы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoProbeCommandRecord {
    pub kind: VideoProbeCommandKind,
    pub outcome: VideoProbeCommandOutcome,
}

/// Журнал команд видеопробы в [`crate::thread::RenderStatus`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoProbeCommandLog {
    pub applied: u64,
    pub already_attached: u64,
    pub nothing_to_detach: u64,
    pub rejected: u64,
    pub unsupported: u64,
    pub last: Option<VideoProbeCommandRecord>,
}

impl VideoProbeCommandLog {
    /// Учитывает итог выполненной команды видеопробы.
    pub fn note(&mut self, kind: VideoProbeCommandKind, outcome: VideoProbeCommandOutcome) {
        match &outcome {
            VideoProbeCommandOutcome::Applied => self.applied += 1,
            VideoProbeCommandOutcome::AlreadyAttached => self.already_attached += 1,
            VideoProbeCommandOutcome::NothingToDetach => self.nothing_to_detach += 1,
            VideoProbeCommandOutcome::Rejected { .. } => self.rejected += 1,
            VideoProbeCommandOutcome::Unsupported => self.unsupported += 1,
        }
        self.last = Some(VideoProbeCommandRecord { kind, outcome });
    }
}

/// Подтверждённая отправка кадра на входную `Surface` видеокодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoProbeSubmittedStamp {
    /// Монотонный порядковый номер события (1, 2, …) внутри жизни бэкенда: позволяет опрашивать
    /// `RenderStatus` без потери записей между кадрами.
    pub seq: u64,
    /// `present_id`, переданный в `VK_GOOGLE_display_timing`.
    pub present_id: u32,
    /// Метка времени сенсора (`CLOCK_BOOTTIME`), нс, переданная как `desiredPresentTime`.
    pub sensor_timestamp_ns: i64,
}

/// Зафиксированный пропуск или потеря кадра в активной видеопробе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoProbeDropEvent {
    /// Монотонный порядковый номер события пропуска внутри жизни бэкенда.
    pub seq: u64,
    /// Метка времени сенсора, если она известна для пропущенного кадра.
    pub sensor_timestamp_ns: Option<i64>,
    /// Номер кадра потока/камеры, если известен.
    pub sequence: Option<u64>,
    /// Явная причина потери (решение V1).
    pub reason: VideoProbeDropReason,
}

/// Диагностика приёмника видеопробы в [`super::ViewfinderDiagnostics`].
///
/// При выключенной пробе все счётчики равны 0, списки событий пусты.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoProbeSinkDiagnostics {
    /// Приёмник подключён и принимает кадры.
    pub active: bool,
    /// Приёмник перешёл в состояние сбоя после ошибки записи/показа (дальше кадры не шлёт, экран жив).
    pub failed: bool,
    /// Цветовой режим активного (или последнего) подключения.
    pub color_mode: Option<VideoProbeColorMode>,
    /// Целевой размер активного (или последнего) подключения.
    pub target_extent: Option<VideoProbeTargetExtent>,
    /// Поддержано ли `VK_GOOGLE_display_timing` для передачи `SENSOR_TIMESTAMP`.
    pub display_timing_supported: bool,
    /// Сколько кадров успешно скомпоновано и поставлено в `vkQueuePresentKHR` кодера.
    pub frames_composed: u64,
    /// Потери кадров до потока рендера (`CameraLossBeforeFrame`).
    pub drops_camera_lost: u64,
    /// Пропуски из-за обратного давления кодера (`EncoderBusy`).
    pub drops_encoder_busy: u64,
    /// Ошибки записи композиции, сабмита или `vkQueuePresentKHR` кодера (`EncoderError`).
    pub drops_encoder_error: u64,
    /// Новые кадры камеры, не попавшие в кодер из-за неготовности видоискателя (`RenderNotLive`).
    pub drops_render_not_live: u64,
    /// Текст последней ошибки приёмника (если была).
    pub last_error: Option<String>,
    /// Скользящее окно последних отправленных меток (ёмкость 512, с монотонным `seq`).
    pub submitted_stamps: Vec<VideoProbeSubmittedStamp>,
    /// Скользящее окно последних пропусков (ёмкость 512, с монотонным `seq`).
    pub drop_events: Vec<VideoProbeDropEvent>,
    /// Режим видеоцепочки активного (или последнего) подключения.
    pub chain_mode: Option<VideoProbeChainMode>,
    /// Профиль шумодава видео активного (или последнего) подключения (`1080p`/`4k30`/`4k60`).
    pub video_denoise_profile: Option<VideoDenoiseProfile>,
    /// Размер выхода единого видео-ISP (`VideoOutputImage`), пиксели.
    pub video_output_extent: Option<VideoProbeTargetExtent>,
    /// Запись на паузе: кадры видоискателя продолжают идти, но кодеру не отдаются.
    pub paused: bool,
    /// Накопленный сдвиг пауз `CLOCK_BOOTTIME` (нс), вычитаемый из меток кодера.
    pub paused_offset_ns: i64,
    /// Сколько кадров успешно дошли до сборки итогов в `VideoFastIsp`.
    pub unified_frames_rendered: u64,
    /// Последнее измеренное GPU-время `VideoFastIsp` (в микросекундах).
    pub video_isp_gpu_us_last: Option<u64>,
    /// Текущий режим экранного `View Assist` (`FlatLog` или `Rec709Preview`).
    pub view_assist: VideoViewAssistMode,
    /// Активна ли живая видеостабилизация (`look-ahead` + `WarpGrid`).
    pub stabilization_active: bool,
    /// Сколько кадров сейчас удерживается в `LookAheadQueue`.
    pub stabilizer_buffered_frames: u32,
    /// Сколько хвостовых кадров было доиграно через `flush()` при остановке.
    pub stabilizer_flushed_frames: u64,
    /// Сколько CPU-копий видеокадра было сделано при стабилизации (строго `0`).
    pub cpu_video_frame_copies: u64,
    /// Сколько кадров стабилизатор честно выдал в деградированном безопасном виде (напр. дыра гиро).
    pub stabilizer_degraded_frames: u64,
    /// Сколько синтетических кадров вставлено при дотягивании фронтальной `30 fps` до `50/60 fps`.
    pub front_upsampled_frames: u64,
    /// Сколько размытых удержанных кадров записано за холодное переоткрытие `back ↔ front`.
    pub held_transition_frames: u64,
}
