//! Граница видеопути рендера (D1, пакет P1): «взведённое» превью видео и кодер, которого кормят кадры камеры.
//!
//! # Машина состояний (владелец — `vulkan_backend::camera::video_path`)
//! ```text
//! Disarmed ─Arm(spec)→ Armed{spec} ─AttachEncoder→ Recording{spec, кодер}
//!    ↑                  │ ↑ Arm(spec') = перевзвод   │ Pause/Resume — только окно меток
//!    └──── Disarm ──────┘ └──── DetachEncoder ───────┘ (кодер закрывается после кадра границы стопа)
//! ```
//! * `Arm` поднимает ВСЮ видеоцепочку (VideoFastIsp, варп, стабилизатор, look-ahead) ещё до записи: превью
//!   видеорежима — ровно то, что ляжет в файл (решение владельца 09.12.2026). `Record` только подключает кодер,
//!   `Stop` только отключает его — ни перенастройки, ни скачка кропа.
//! * `AttachEncoder` берёт размер, цвет и частоту ИЗ взведённой спецификации; несовпадение с ожиданием кодера —
//!   отказ [`super::VideoProbeCommandOutcome::SpecMismatch`], а не перенастройка.
//! * Метки времени — `CLOCK_BOOTTIME` сенсора. Границы записи ([`RecordBoundary`]) задаёт вызывающий
//!   (приложение владеет и звуком, и часами: начало звуковой дорожки привязано к тому же мгновению).

use serde::{Deserialize, Serialize};
use shell_contract::clock::BoottimeNanos;
use shell_contract::surface::NativeSurface;
use video_contract::{VideoFps, VideoSourceFrame};
use video_stabilization::{FramingPolicy, VideoOrientationHint};

use super::dual_cam::DualCamRenderConfig;
use super::video_probe::{
    VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent, VideoStabilizationAttachConfig,
};

/// Мгновение границы записи на шкале `CLOCK_BOOTTIME` (той же, что метки сенсора).
///
/// Старт: первый записанный кадр — первый выход с меткой сенсора `>=` границы. Стоп: кадры пишутся, пока не
/// записан выход с меткой `>=` границы (естественный «хвост» look-ahead), затем кодер отключается.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordBoundary(BoottimeNanos);

impl RecordBoundary {
    /// Граница в заданное мгновение `CLOCK_BOOTTIME`.
    pub const fn at(instant: BoottimeNanos) -> Self {
        Self(instant)
    }

    /// Граница из наносекунд `CLOCK_BOOTTIME` (метка сенсора в тех же единицах).
    pub const fn from_nanos(nanos: i64) -> Self {
        Self(BoottimeNanos::from_nanos(nanos))
    }

    /// Наносекунды `CLOCK_BOOTTIME`.
    pub const fn as_nanos(self) -> i64 {
        self.0.as_nanos()
    }
}

/// Итог старта записи (диагностика): по нему приложение выравнивает начало звука с началом видео.
///
/// Граница старта приходит от приложения ДО подключения кодера, а выходы цепочки идут и в превью без записи.
/// Поэтому выходы с меткой `>= requested_ns`, успевшие уйти до подключения, в файл попасть не могут: файл
/// начинается с `first_frame_sensor_ts_ns`, а не с `requested_ns`. Эти выходы не теряются молча: их число —
/// `gap_frames`, действующая граница — `effective_ns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingStartReport {
    /// Граница старта, которую запросило приложение (`CLOCK_BOOTTIME`, нс).
    pub requested_ns: i64,
    /// Действующая граница: не раньше первого выхода, который кодер мог получить после подключения.
    pub effective_ns: i64,
    /// Сколько выходов цепочки с меткой `>= requested_ns` ушло до подключения кодера.
    pub gap_frames: u64,
    /// Метка сенсора первого записанного кадра (`None` — кадров в файле ещё нет). Начало звука — отсюда.
    pub first_frame_sensor_ts_ns: Option<i64>,
}

/// Накопленная длительность пауз записи (нс `CLOCK_BOOTTIME`), которая вычитается из меток сенсора.
///
/// Единственный источник — `PauseTimeline` приложения; рендер только применяет её начиная с `Resume.at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PausedOffset(i64);

impl PausedOffset {
    /// Без пауз.
    pub const ZERO: Self = Self(0);

    /// Сдвиг из наносекунд (отрицательный не бывает: прижимается к нулю).
    pub const fn from_nanos(nanos: i64) -> Self {
        if nanos < 0 { Self(0) } else { Self(nanos) }
    }

    /// Наносекунды сдвига.
    pub const fn as_nanos(self) -> i64 {
        self.0
    }
}

/// Запас ячеек `2×2` вокруг кадра кодера под стабилизационный варп (обычно `(0, 0)` или `(32, 18)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StabilizationMarginCells {
    /// Запас по ширине, ячеек `2×2`.
    pub width: u32,
    /// Запас по высоте, ячеек `2×2`.
    pub height: u32,
}

impl StabilizationMarginCells {
    /// Без запаса (стабилизация выключена или QuickTake из PHOTO).
    pub const NONE: Self = Self { width: 0, height: 0 };
}

/// Запрос живой стабилизации во взведённой цепочке.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StabilizationRequest {
    /// Без стабилизации: кадр идёт в кодер без look-ahead (QuickTake из PHOTO — ровно превью фото).
    #[default]
    Off,
    /// Активная стабилизация с look-ahead и `WarpGrid`.
    Active(VideoStabilizationAttachConfig),
}

impl StabilizationRequest {
    /// Глубина look-ahead этой стабилизации (0 — выключена).
    pub fn look_ahead_frames(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Active(config) => config.look_ahead_frames,
        }
    }
}

/// Запрос второй камеры (`Dual-Cam` PiP) во взведённой цепочке. Включение второй камеры у бэкенда камеры —
/// забота приложения (пакет P2); рендер по спецификации только включает композицию PiP.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum DualCamArm {
    /// Одна камера.
    #[default]
    Off,
    /// Задняя + фронтальная в одном файле (только 24/30 к/с, пакет P3).
    RearPlusFront(DualCamRenderConfig),
}

/// Спецификация взведённого видеопути: всё, что определяет картинку превью и файла.
///
/// Пока путь взведён или идёт запись, именно она — единственный источник размера, цвета и частоты кодера.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoArmSpec {
    /// Размер КАДРА ФАЙЛА: swapchain кодера и формат, который ждёт кодер. Размер выхода самой цепочки совпадает с
    /// ним, кроме [`VideoSourceFrame::PhotoFrame`] (там цепочка шире, см. `source_frame`).
    pub target_extent: VideoProbeTargetExtent,
    /// Какой кадр камеры выдаёт цепочка относительно кадра файла: тот же (`VIDEO`) или кадр превью фото, из
    /// которого файл берёт центральное окно `16:9` (QuickTake из `PHOTO`, решение владельца F1). Окно считается
    /// одной формулой `video_contract::file_window_in_photo_frame` — той же, по которой экран рисует маску.
    pub source_frame: VideoSourceFrame,
    /// Целевая частота файла (шаг меток при удвоении фронтальной камеры).
    pub fps: VideoFps,
    /// Цветовой режим цепочки и кодера.
    pub color_mode: VideoProbeColorMode,
    /// Режим видеоцепочки (единый `UnifiedVideoIsp` или отладочный 06a).
    pub chain_mode: VideoProbeChainMode,
    /// Запас ячеек под стабилизационный варп.
    pub stab_margin_cells: StabilizationMarginCells,
    /// Живая стабилизация.
    pub stabilization: StabilizationRequest,
    /// Композиция второй камеры.
    pub dual_cam: DualCamArm,
    /// Кадрировка окна `1.0×`: полный угол обзора или «точка в точку» по пикселям сенсора (`4K` на `50/60 к/с`).
    /// Выбирает приложение по формату записи; формулу окна ведёт `video-stabilization`, а превью до записи и файл
    /// строятся от одной и той же спецификации — кадр в видоискателе совпадает с кадром файла.
    pub framing: FramingPolicy,
}

/// Нужны ли потоку рендера шаги видео, пока показа нет. Ответ бэкенда: поток по нему решает, спать ли на ящике без
/// срока или просыпаться по таймеру (`video_steps.step_interval_without_display_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoWorkload {
    /// Видеопуть не взведён (или бэкенд видео не умеет): будить поток незачем.
    Idle,
    /// Видеопуть взведён: кадры камеры обязаны обрабатываться (и попадать в файл) и без показа.
    Armed,
}

/// Есть ли у взведённого видеопути работа GPU, завершение которой поток обязан заметить быстро, и чем он об этом
/// узнает. Ответ бэкенда ([`crate::backend::DisplayBackend::video_gpu_watch`]): по нему поток решает, просыпаться ли
/// коротким опросом (`video_steps.gpu_poll_interval_us`) или ждать события «GPU закончил».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoGpuWatch {
    /// Ждать от GPU нечего: хватит прихода кадров и такта экрана (плюс редкая служебная проверка взведённого пути).
    NothingInFlight,
    /// Работа на GPU есть, а завершение разбудит поток событием (поток-ожидатель): опроса по таймеру не нужно, срок
    /// сна — обычная служебная проверка.
    WorkInFlightEventDriven,
    /// Работа на GPU есть, а событий нет (ожидатель не запущен или остановился; тестовые бэкенды): завершение надо
    /// замечать опросом в пределах `video_steps.gpu_poll_interval_us`.
    WorkInFlightPolled,
}

/// Сколько шагов видео одновременно держат буферы камеры до сигнала GPU: столько слотов у кольца шагов. Один
/// источник числа: кольцо шагов (`step_ring`) и потребность пула камеры считаются от него, а не от двух копий.
pub const VIDEO_STEP_SLOTS: usize = 3;

/// Запас пула сверх слотов шагов: кадр, который уже взят из ячейки, но шаг для него ещё не открыт.
const VIDEO_POOL_MARGIN_FRAMES: u32 = 1;

impl VideoArmSpec {
    /// Потребность пула кадров камеры при записи по этой спецификации: look-ahead стабилизатора и шаги в полёте.
    /// Приложение отдаёт её потоку кадров ПРИ ВЗВОДЕ (`RawFrameStream::set_video_pool_demand`): `EveryFrame`
    /// держит аренду каждого кадра до сигнала GPU, и без этого пул заканчивается раньше первого освобождения.
    pub fn pool_demand(&self) -> raw_frame_stream::VideoPoolDemand {
        let in_flight_steps = u32::try_from(VIDEO_STEP_SLOTS).unwrap_or(u32::MAX);
        raw_frame_stream::VideoPoolDemand {
            look_ahead_frames: u32::try_from(self.stabilization.look_ahead_frames()).unwrap_or(u32::MAX),
            in_flight_frames: in_flight_steps + VIDEO_POOL_MARGIN_FRAMES,
            // Очередь кадров ждёт, пока поток рендера занят: глубина из конфига потока кадров (`video_queue_depth_frames`).
            queue: raw_frame_stream::VideoQueueDemand::VideoDepth,
        }
    }

    /// Ориентация «верха» ролика, с которой собрана живая стабилизация (`None` — стабилизации нет, ориентация
    /// цепочку не определяет).
    pub fn orientation_hint(&self) -> Option<VideoOrientationHint> {
        match self.stabilization {
            StabilizationRequest::Off => None,
            StabilizationRequest::Active(config) => Some(config.orientation_hint),
        }
    }

    /// Та же спецификация с другой ориентацией «верха» ролика. Без живой стабилизации ориентация в спецификации
    /// не хранится — возвращается неизменная копия.
    #[must_use]
    pub fn with_orientation_hint(mut self, hint: VideoOrientationHint) -> Self {
        if let StabilizationRequest::Active(config) = &mut self.stabilization {
            config.orientation_hint = hint;
        }
        self
    }

    /// `true`, если спецификации описывают ОДНУ И ТУ ЖЕ цепочку и различаются только ориентацией «верха» ролика:
    /// поворот телефона до записи не должен пересобирать цепочку, а применяется на лету
    /// ([`super::VideoProbeCommand::SetLiveOrientation`]). Равные спецификации — `false` (различия нет).
    pub fn differs_only_in_orientation_hint_from(&self, other: &Self) -> bool {
        match (self.orientation_hint(), other.orientation_hint()) {
            (Some(own), Some(theirs)) => own != theirs && self.with_orientation_hint(theirs) == *other,
            _ => false,
        }
    }

    /// Формат, который из этой спецификации получит кодер.
    pub fn encoder_format(&self) -> EncoderFormat {
        EncoderFormat {
            extent: self.target_extent,
            color_mode: self.color_mode,
            fps: self.fps,
        }
    }
}

/// Что кодер ожидает получить: сверяется со взведённой спецификацией при `AttachEncoder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderFormat {
    /// Размер кадра кодера.
    pub extent: VideoProbeTargetExtent,
    /// Цвет кадра кодера.
    pub color_mode: VideoProbeColorMode,
    /// Частота файла.
    pub fps: VideoFps,
}

/// Запрос подключения входной `Surface` аппаратного кодера к взведённому видеопути.
#[derive(Debug)]
pub struct EncoderAttachRequest {
    /// Окно входной `Surface` из `MediaCodec.createInputSurface()`.
    pub surface: NativeSurface,
    /// Формат, под который настроен кодер (должен совпасть со взведённой спецификацией).
    pub expected: EncoderFormat,
    /// Граница старта записи (первый кадр файла — первый выход с меткой `>=` неё).
    pub starts_at: RecordBoundary,
    /// Ориентация, которая уходит в контейнер файла (то же значение, что приложение передаёт в `start_preflighted`).
    /// Подключение кодера замораживает ею «верх» стабилизатора: весь файл пишется с одним «верхом», поворот телефона
    /// во время записи откладывается до стопа.
    pub file_orientation: VideoOrientationHint,
}

/// Причина несовпадения кодера со взведённой спецификацией.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSpecMismatch {
    /// Формат взведённой цепочки.
    pub armed: EncoderFormat,
    /// Формат, который ждал кодер.
    pub requested: EncoderFormat,
}

/// Фаза видеопути (диагностика).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoPathPhase {
    /// Цепочка не поднята: обычный видоискатель.
    #[default]
    Disarmed,
    /// Цепочка поднята, превью видео живёт, кодера нет.
    Armed,
    /// Кодер подключён и получает кадры.
    Recording,
    /// Стоп принят: дописывается хвост до кадра границы, затем кодер отключится.
    StoppingAtBoundary,
}

/// Почему кодер потерян не по команде стопа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncoderLossCause {
    /// Рисовальщик камеры пересоздан во время записи (surface отсоединена или пересоздана, смена формата цели):
    /// сессия показа ушла вместе с кодером. Взвод и `View Assist` восстанавливаются из памяти бэкенда, кодер — нет:
    /// его `Surface` принадлежала ушедшей сессии, а файл уже оборван.
    PainterRebuilt,
}

/// Потеря кодера во время записи: не нормальный отсоединённый кодер, а обрыв файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderLoss {
    /// Причина потери.
    pub cause: EncoderLossCause,
    /// Метка сенсора последнего кадра, записанного в файл до потери (`None` — файл не получил ни одного).
    pub last_written_sensor_ts_ns: Option<i64>,
}

/// Почему кадр не записан из-за немонотонной метки (`pts <= last_pts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NonMonotonicCause {
    /// Смена объектива одной стороны (одни часы `BOOTTIME`: обычно не бывает).
    LensSwitch,
    /// Переворот `back ↔ front` (столкновение с кадрами заполнителя).
    Flip,
    /// Возобновление после паузы.
    Resume,
}

/// Счётчики немонотонных кадров по причинам.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NonMonotonicDrops {
    /// По смене объектива.
    pub lens_switch: u64,
    /// По перевороту камеры.
    pub flip: u64,
    /// По возобновлению.
    pub resume: u64,
}

impl NonMonotonicDrops {
    /// Учитывает один немонотонный кадр.
    pub fn note(&mut self, cause: NonMonotonicCause) {
        match cause {
            NonMonotonicCause::LensSwitch => self.lens_switch += 1,
            NonMonotonicCause::Flip => self.flip += 1,
            NonMonotonicCause::Resume => self.resume += 1,
        }
    }

    /// Всего немонотонных кадров.
    pub fn total(&self) -> u64 {
        self.lens_switch + self.flip + self.resume
    }
}
