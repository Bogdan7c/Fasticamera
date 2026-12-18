//! Факты и события RAW-сцены, которые драйвер записи (приложение) отдаёт экрану (план `flight-recorder`, `sim-04`,
//! решения FR68, FR69, FR85, FR90).
//!
//! Экран сцену не снимает и не решает, что она идёт: он только показывает состояние, которое ему сообщили.
//! Кто и когда снимает сцену, считает приложение; здесь — типы и правила «причина конца → баннер».
//!
//! # Договор с приложением
//! * Пока сцена идёт, `VideoFacts::recording_state` ведёт себя как у обычной записи (`Recording` / `Paused`), а
//!   `VideoFacts::raw_scene` — `Some`: затвор, пауза и таймер экрана сверяются с одной и той же правдой, а сцена
//!   лишь подменяет подписи и прячет кнопку снимка.
//! * Конец сцены приходит одним событием `VideoRecorderEvent::RawSceneEnded` (не `RecordingEnded`: у сцены нет
//!   файла, который «сохранён» или «потерян»).
//! * Пока сцена идёт, `VideoFacts::raw_scene_readiness` не меняется на `NotArmed`: между нажатием записи и первым
//!   снимком с `raw_scene` экран по взведённой готовности уже знает, что запись — это сцена.

use super::contract::VideoAlert;

/// Что снимет кнопка записи прямо сейчас, пока запись не идёт (режим ВИДЕО).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RawSceneReadiness {
    /// Кнопка снимет обычное видео (тумблер «RAW Scene» выключен или сцену снять нечем) — умолчание.
    #[default]
    NotArmed,
    /// Кнопка снимет сцену; полезной части (без разгона) хватит на `useful_capacity_us` микросекунд при текущем
    /// режиме камеры (предел объёма сцены делится на размер кадра и частоту).
    Armed { useful_capacity_us: u64 },
}

impl RawSceneReadiness {
    /// Снимет ли кнопка записи сцену.
    pub const fn is_armed(self) -> bool {
        matches!(self, Self::Armed { .. })
    }
}

/// Этап идущей сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawScenePhase {
    /// Разгон (FR85): память алгоритмов набирается, сцена ещё «не готова»; осталось `remaining_us` микросекунд.
    WarmingUp { remaining_us: u64 },
    /// Разгон кончился: идёт полезная часть, можно начинать нужное движение.
    Recording,
}

/// Факты идущей сцены (поле `VideoFacts::raw_scene` — `Some`, пока сцена идёт).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawSceneFacts {
    /// Этап: разгон или полезная часть.
    pub phase: RawScenePhase,
    /// Сколько полезной части (после разгона) осталось до предела объёма сцены, мкс. В разгоне — вся ёмкость.
    pub useful_remaining_us: u64,
}

/// Почему сцена кончилась.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawSceneEndReason {
    /// Человек нажал стоп: баннера нет.
    Stopped,
    /// Достигнут предел объёма (18 ГБ в конфиге): нормальный конец, сцена полная (FR68).
    SizeLimit,
    /// Кончилось место на накопителе.
    OutOfSpace,
    /// Рекордер потерял кадр (очередь полна или буфер не читается): первая потеря кончает сцену (FR69).
    RecorderLost,
    /// Ошибка записи на накопитель.
    WriteFailed,
    /// Камера прервалась (потеряна, перезапущена).
    CameraInterrupted,
    /// Приложение ушло в фон.
    AppPaused,
    /// Сцена не началась (рекордер, поток камеры или накопитель отказали на старте).
    StartFailed,
}

impl RawSceneEndReason {
    /// Кончилась ли сцена не по воле человека (тогда затвор экрана ещё «идёт» и его надо вернуть в покой).
    pub const fn is_automatic(self) -> bool {
        !matches!(self, Self::Stopped)
    }

    /// Баннер для причины; `None` — стоп человеком, объяснять нечего. Явный `match` без `_`: новая причина без
    /// решения о баннере не соберётся.
    pub const fn alert(self) -> Option<VideoAlert> {
        match self {
            Self::Stopped => None,
            Self::SizeLimit => Some(VideoAlert::RawSceneSizeLimit),
            Self::OutOfSpace => Some(VideoAlert::RawSceneOutOfSpace),
            Self::RecorderLost => Some(VideoAlert::RawSceneFramesLost),
            Self::WriteFailed => Some(VideoAlert::RawSceneWriteFailed),
            Self::CameraInterrupted => Some(VideoAlert::RawSceneCameraLost),
            Self::AppPaused => Some(VideoAlert::RawSceneAppInBackground),
            Self::StartFailed => Some(VideoAlert::RawSceneNotStarted),
        }
    }

    /// Нормальный ли это конец (сцена целая): о нём сообщаем без вибро ошибки.
    pub const fn is_normal_end(self) -> bool {
        matches!(self, Self::Stopped | Self::SizeLimit)
    }
}
