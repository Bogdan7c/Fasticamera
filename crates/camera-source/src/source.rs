//! Источник кадров настольной сборки: что он обязан дать приложению.

use std::sync::Arc;

use camera_contract::white::WhiteTransition;
use camera_core::backend::BackendFactory;
use raw_frame_stream::RawFrameProducer;
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::material_start::MaterialStart;
use shell_contract::motion::MotionSource;
use shell_contract::orientation::DeviceOrientation;
use shell_contract::thermal::{ThermalSource, ThermalStatus};
use shell_contract::time_source::SharedTimeSource;

use crate::frame_memory::FrameMemory;
use crate::notice::NoticeBoard;
use crate::stepping::SteppedFeed;
use crate::transport::PlaybackTransport;

/// Как назвать источник человеку и журналу.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDescription {
    /// Род источника латиницей: `raw_scene`, позже `usb_camera`.
    pub kind: &'static str,
    /// Имя материала: номер сцены или имя камеры.
    pub title: String,
    /// Подробности строками «камера 2 ← сцена …»: для панели, журнала прогона и заголовка журнала.
    pub details: Vec<String>,
}

/// Чьё это устройство: по нему приложение выбирает профили шума, оптики и движения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDevice {
    pub make: String,
    pub model: String,
}

/// Настройки, с которыми снят материал (тексты — как их записал владелец настроек).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceSettings {
    /// Снимок настроек приложения.
    pub app_settings: Option<String>,
    /// Рецепт вида картинки.
    pub look: Option<String>,
    /// Удерживаемое белое (вход, а не память — FR86).
    pub white: Option<String>,
}

/// Датчики и звук источника. `None` — у источника этого нет, настольная сборка ставит свою заглушку с пометкой.
#[derive(Clone, Default)]
pub struct SourceServices {
    pub motion: Option<Arc<dyn MotionSource>>,
    pub thermal: Option<Arc<dyn ThermalSource>>,
    pub audio: Option<Arc<dyn AudioCaptureService>>,
}

/// Событие телефона, которое источник воспроизводит по ходу материала.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SourceEvent {
    Thermal(ThermalStatus),
    Orientation(DeviceOrientation),
}

/// Кто принимает события источника. Вызов не блокирует поток источника.
pub trait SourceEventListener: Send + Sync {
    fn deliver(&self, event: SourceEvent);
}

/// Куда источник отдаёт кадры и где для них память.
pub struct SourceFrames {
    /// Основной поток: задние и одиночные камеры.
    pub primary: RawFrameProducer,
    /// Поток второй камеры (Dual-Cam).
    pub secondary: RawFrameProducer,
    pub memory: Arc<dyn FrameMemory>,
}

/// Что стояло за источником до первого кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamHistory {
    /// Камеру только открыли: живой источник.
    #[default]
    JustOpened,
    /// Камера давно шла: материал — запись середины её работы, и то, что алгоритмы уже вели (белая), продолжается,
    /// а не начинается заново.
    AlreadyRunning {
        /// Переход последнего указания белой до начала материала.
        white_transition: WhiteTransition,
    },
}

/// Источник кадров настольной сборки.
///
/// Порядок вызовов: часы, описание, устройство, настройки и службы нужны до сборки приложения; [`Self::backend`] — один
/// раз во время сборки, после рендера; [`Self::start_events`] — после сборки, когда события есть кому принять.
pub trait CameraSource: Send + Sync {
    /// Часы источника: по ним стоят метки кадров и датчиков, поэтому все сроки и метки приложения обязаны идти по
    /// ним же. У проигрывателя это часы материала (пауза, скорость, шаг), у живого источника — настоящие (E94).
    fn time(&self) -> SharedTimeSource;
    fn describe(&self) -> SourceDescription;
    /// `None` — источник профиля не знает: остаётся устройство из конфига запуска.
    fn device(&self) -> Option<SourceDevice>;
    /// `None` — материал снят без настроек приложения (живая камера): действуют настройки сборки.
    fn settings(&self) -> Option<SourceSettings>;
    fn services(&self) -> SourceServices;
    /// Фабрика бэкенда камеры: её зовёт движок на своём потоке. Второй вызов — ошибка сборки, бэкенд отказывает.
    fn backend(&self, frames: SourceFrames) -> BackendFactory;
    fn start_events(&self, listener: Arc<dyn SourceEventListener>);
    /// Доска пометок. Её клон держит и источник, и панель.
    fn notices(&self) -> NoticeBoard;
    /// Управление воспроизведением; `None` — источник живой, перемотки и повтора у него нет.
    fn transport(&self) -> Option<Arc<dyn PlaybackTransport>>;
    /// Подача по шагам; `None` — источник живой, ждать водителя его кадры не могут.
    fn stepped_feed(&self) -> Option<Arc<dyn SteppedFeed>> {
        None
    }
    /// Где у источника начинается записанный материал; `None` — записи за источником нет.
    fn material_start(&self) -> Option<MaterialStart> {
        None
    }
    /// Что было до первого кадра источника.
    fn stream_history(&self) -> StreamHistory {
        StreamHistory::JustOpened
    }
}
