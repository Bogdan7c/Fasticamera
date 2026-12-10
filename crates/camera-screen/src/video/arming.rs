//! Взведённое превью видео со стороны экрана (D1, пакет P2): какой взвод экран попросил у службы и чего ждёт.
//!
//! Решение владельца: превью режима `VIDEO` — ровно то, что ляжет в файл. Поэтому видеопуть (кроп, частота,
//! стабилизация, вторая камера) поднимается ЗАРАНЕЕ, при входе в `VIDEO`, а кнопка записи только подключает кодер.
//!
//! Экран не знает, как служба взводит путь (камера, рендер, look-ahead) — он владеет одним фактом: **какой взвод
//! он попросил последним** ([`PreviewArmWish`]). После каждого принятого действия редьюсер сравнивает желаемое
//! (режим, настройки, сторона камеры) с попрошенным и, если они разошлись, отправляет одну команду
//! `ArmPreview` / `DisarmPreview` (см. `reduce/video_sync_arming.rs`). Отсюда свойства:
//! * никакого «шторма»: пока желаемое не изменилось, команд нет; пачку правок подряд служба склеивает сама;
//! * во время записи (и пока старт ждёт подтверждения) спецификация заперта: расхождение копится и уходит одной
//!   командой сразу после остановки;
//! * исход каждой команды приходит событием с её номером — экран считает его, а не «отправлено = исполнено».

use camera_contract::ids::LensFacing;
use settings_contract::VideoSettings;
use video_contract::{DualCamToggle, StabilizationSettings, VideoColorProfile, VideoFps, VideoResolution};

use super::contract::VideoCommandId;

/// Почему экран просит (пере)взвести превью. Служба по причине решает, взводить сразу или подождать, пока
/// утихнет пачка правок настроек (см. [`PreviewArmUrgency`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewArmCause {
    /// Экран вошёл в режим `VIDEO` (или впервые узнал, что он в нём).
    EnteredVideo,
    /// Изменилась настройка, которая меняет картинку файла (разрешение, частота, цвет, стабилизация).
    SettingsChanged,
    /// Переворот `back ↔ front` в покое.
    CameraFlipped,
    /// Включили или выключили `Dual-Cam`.
    DualCamToggled,
    /// Запись закончилась, а пока она шла, желаемый взвод изменился (спецификация была заперта).
    RecordingFinished,
}

/// Как быстро служба должна исполнить взвод.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewArmUrgency {
    /// Сразу: пользователь ждёт картинку (вход в режим, переворот, `Dual-Cam`, конец записи).
    Immediate,
    /// После короткого затишья: правки настроек приходят пачкой (24 → 30 → 60), а каждый перевзвод стоит
    /// перенастройки камеры (~0,3–0,5 с) — пачка должна дать ровно один перевзвод.
    AfterSettle,
}

impl PreviewArmCause {
    /// Срочность взвода по этой причине.
    pub const fn urgency(self) -> PreviewArmUrgency {
        match self {
            Self::SettingsChanged => PreviewArmUrgency::AfterSettle,
            Self::EnteredVideo | Self::CameraFlipped | Self::DualCamToggled | Self::RecordingFinished => {
                PreviewArmUrgency::Immediate
            }
        }
    }
}

/// Всё, от чего на стороне экрана зависит взведённая спецификация. Остальные настройки (битрейт, кодек, звук,
/// носитель, `View Assist`) превью не меняют: `View Assist` идёт живой командой, остальное берётся при старте.
///
/// **Ориентации телефона в ключе нет сознательно** (решение владельца G3): поворот телефона в покое НЕ
/// перевзводит превью. «Верх» стабилизатора переезжает плавно без пересборки (`set_live_orientation`), а
/// приложение получает ориентацию другим путём (контекст видео), поэтому экрану нечего эмитировать:
/// ноль команд `ArmPreview` / `DisarmPreview` при любых поворотах.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewArmKey {
    pub resolution: VideoResolution,
    pub fps: VideoFps,
    pub color: VideoColorProfile,
    pub stabilization: StabilizationSettings,
    pub dual_cam: DualCamToggle,
    pub facing: LensFacing,
}

impl PreviewArmKey {
    /// Ключ из настроек видео, включённости `Dual-Cam` на экране и стороны камеры.
    pub fn from_settings(video: &VideoSettings, dual_cam: DualCamToggle, facing: LensFacing) -> Self {
        Self {
            resolution: video.resolution,
            fps: video.fps,
            color: video.color,
            stabilization: video.stabilization,
            dual_cam,
            facing,
        }
    }

    /// Причина перевзвода при переходе от `previous` к этому ключу (самая заметная пользователю).
    pub fn cause_since(&self, previous: &Self) -> PreviewArmCause {
        if self.facing != previous.facing {
            PreviewArmCause::CameraFlipped
        } else if self.dual_cam != previous.dual_cam {
            PreviewArmCause::DualCamToggled
        } else {
            PreviewArmCause::SettingsChanged
        }
    }
}

/// Какой взвод экран хочет (или последним попросил) у службы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewArmWish {
    /// Превью видео не нужно (режим не `VIDEO`).
    Disarmed,
    /// Превью видео взведено под этот ключ.
    Armed(PreviewArmKey),
}

/// Учёт команд взвода одного экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreviewArmingLedger {
    /// Что экран попросил последним (команда могла ещё не исполниться). `None` — свежий экран ещё ничего не
    /// заявил: первая же сверка отправит взвод ИЛИ снятие, чтобы служба не держала взвод прежнего экрана.
    requested: Option<PreviewArmWish>,
    /// Номер последней отправленной команды взвода, исход которой ещё не пришёл.
    awaiting: Option<VideoCommandId>,
    /// Сколько исходов взвода пришли с отказом или сбоем (служба уже записала причину в журнал).
    failures: u64,
}

impl PreviewArmingLedger {
    /// Последний попрошенный взвод (`None` — экран ещё не заявлял).
    pub const fn requested(&self) -> Option<PreviewArmWish> {
        self.requested
    }

    /// Ждёт ли экран исхода команды взвода.
    pub const fn is_awaiting(&self) -> bool {
        self.awaiting.is_some()
    }

    /// Сколько команд взвода не удалось исполнить.
    pub const fn failures(&self) -> u64 {
        self.failures
    }

    /// Экран отправил команду взвода (номер придёт следом).
    pub(crate) fn requested_now(&mut self, wish: PreviewArmWish) {
        self.requested = Some(wish);
    }

    /// Команда взвода получила номер.
    pub(crate) fn submitted(&mut self, id: VideoCommandId) {
        self.awaiting = Some(id);
    }

    /// Исход команды взвода `id` пришёл. `failed` — отказ или сбой (повтора нет: желаемое не изменилось, и
    /// новый запрос будет только при следующем изменении; кнопка записи честно скажет «превью не готово»).
    pub(crate) fn finished(&mut self, id: VideoCommandId, failed: bool) {
        if self.awaiting == Some(id) {
            self.awaiting = None;
        }
        if failed {
            self.failures += 1;
        }
    }

    /// Служба пропала: следующая сверка заявит желаемое заново.
    pub(crate) fn forget(&mut self) {
        self.awaiting = None;
        self.requested = None;
    }
}
