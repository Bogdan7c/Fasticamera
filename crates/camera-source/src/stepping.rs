//! Подача по шагам: что умеет источник с записанным материалом, когда темпом управляет пошаговый водитель
//! (план flight-recorder, `sim-10`, E56, E69).
//!
//! # Зачем
//! Два прогона одной сцены обязаны дать побитово те же решения. Значит, кадр не может приходить «когда дочитался
//! диск», а отсчёты датчиков — «когда проснулся их поток»: всё это подаёт водитель, по одному событию, в одном порядке.
//!
//! # Порядок шага (его держит водитель, не источник)
//! 1. [`SteppedFeed::upcoming`] — срок ближайшего кадра;
//! 2. [`SteppedFeed::advance_clock`] — часы к сроку, затем `TurnTable::settle`;
//! 3. действия человека, затем `settle`;
//! 4. [`SteppedFeed::deliver_sensors`], затем `settle`;
//! 5. [`SteppedFeed::order_frame`], затем `settle`; итог — в [`SteppedFeed::last_order`].
//!
//! Все вызовы делает только водитель и только тогда, когда потоки приложения стоят (между `settle`): тогда ответ не
//! зависит от загрузки процессора. О сцене контракт не знает: у него есть «материал» из пронумерованных кадров.

use std::time::Duration;

use camera_contract::ids::CameraId;
use shell_contract::answer_schedule::{PhoneTempoPorts, PhoneTempoReport};
use shell_contract::clock::BoottimeNanos;

/// Какой отрезок материала играть. Повтора витка в пошаговом режиме нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialSegment {
    /// Весь материал.
    Whole,
    /// Кадры с `first` по `last` включительно, номера — по основному потоку материала с нуля.
    Frames { first: u64, last: u64 },
    /// Кадры, снятые не раньше `from` и раньше `to`, считая от первого кадра материала.
    Span { from: Duration, to: Duration },
}

/// Кадр материала: номер и метка, с которой его снял телефон.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialFrame {
    pub index: u64,
    pub scene_ns: i64,
}

/// Что источник собирается подать следующим.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpcomingFrame {
    /// Приложение кадров сейчас не просит: запуск, перенастройка, смена потока.
    NotRequested,
    /// Кадр камеры `camera` ждёт заказа; приложению он должен прийти в момент `at` по часам источника.
    Due {
        at: BoottimeNanos,
        frame: MaterialFrame,
        camera: CameraId,
    },
    /// Отрезок сыгран: кадров больше не будет.
    Finished,
}

/// Чем кончился последний заказ кадра. «Нет места» — не потеря: заказ можно повторить, когда приложение заберёт кадры.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OrderOutcome {
    /// Ещё ничего не заказывали.
    #[default]
    NotOrdered,
    /// Заказ принят, поток подачи своего хода ещё не получал.
    Pending,
    /// Кадр у приложения.
    Delivered {
        frame: MaterialFrame,
        camera: CameraId,
        /// Метка сенсора, с которой кадр вошёл в приложение.
        timestamp: BoottimeNanos,
        /// Номер кадра камеры; `None` — ответа камеры у кадра нет.
        frame_number: Option<i64>,
    },
    /// Кадр некуда принять (очередь полна или все буферы на руках): он остаётся следующим.
    NoRoom,
    /// Кадр не прочитался из материала: он пропущен, следующим будет кадр после него.
    Unreadable,
    /// Заказанный кадр не дошёл: поток кадров его не принял или камера перестала его ждать.
    Lost,
}

/// Почему управление темпом не отдано водителю.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TakeControlError {
    #[error("управление берут до запуска приложения: бэкенд камеры уже отдан")]
    AlreadyRunning,
    #[error("в материале нет ни одного кадра")]
    EmptyMaterial,
    #[error("отрезок {first}..={last} не помещается в материал из {frames} кадров")]
    SegmentOutOfRange { first: u64, last: u64, frames: u64 },
    #[error("между {from:?} и {to:?} от начала материала нет ни одного кадра")]
    EmptySpan { from: Duration, to: Duration },
}

/// Почему темп «как на телефоне» не включён.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PhoneTempoError {
    #[error("темп телефона включают после того, как темп отдан водителю")]
    ControlNotTaken,
    #[error("темп телефона включают до запуска приложения: бэкенд камеры уже отдан")]
    AlreadyRunning,
    #[error(
        "в сцене нет записей «время железа» (журнал без pace_records или без входов): темп телефона повторить нечем — \
         играйте с --tempo even или снимите сцену заново"
    )]
    NotRecorded,
    #[error("этот источник кадров не умеет темп телефона")]
    Unsupported,
}

/// Что сделала просьба замолчать расписанию темпа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneTempoRelease {
    /// Прогон идёт «ровно»: замолкать нечему.
    NotFollowed,
    /// Расписание молчит: придержанные ответы учитываются, как только готовы.
    Released,
}

/// Заказывать нечего: [`SteppedFeed::upcoming`] сейчас не отвечает [`UpcomingFrame::Due`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("ни один кадр не ждёт заказа")]
pub struct NothingDue;

/// Источник, которым водитель управляет по шагам.
pub trait SteppedFeed: Send + Sync {
    /// Отдаёт темп водителю. Зовётся до запуска приложения: часы источника встают и дальше двигаются только
    /// [`Self::advance_clock`]; играет отрезок `segment` без повтора витка.
    ///
    /// # Errors
    /// [`TakeControlError`]: приложение уже запущено или отрезка в материале нет.
    fn take_control(&self, segment: MaterialSegment) -> Result<(), TakeControlError>;

    /// Темп «как на телефоне» (E51): источник теряет из очереди видоискателя те же кадры, что телефон, и отдаёт
    /// расписания, по которым рендер учитывает ответы видеокарты и видит обмены о белой. Зовётся после [`Self::take_control`] и до запуска
    /// приложения.
    ///
    /// # Errors
    /// [`PhoneTempoError`].
    fn follow_phone_tempo(&self) -> Result<PhoneTempoPorts, PhoneTempoError> {
        Err(PhoneTempoError::Unsupported)
    }

    /// Материал кончился: кадров, которых ждут придержанные ответы, уже не будет.
    fn release_phone_tempo(&self) -> PhoneTempoRelease {
        PhoneTempoRelease::NotFollowed
    }

    /// Итоги темпа телефона; `None` — прогон идёт «ровно».
    fn phone_tempo_report(&self) -> Option<PhoneTempoReport> {
        None
    }

    /// Ближайший по сроку кадр среди играющих камер.
    fn upcoming(&self) -> UpcomingFrame;

    /// Переносит часы источника к `to`; назад часы не ходят.
    fn advance_clock(&self, to: BoottimeNanos);

    /// Отдаёт приложению все отсчёты датчиков (гироскоп, гравитация, ориентация, нагрев) до отметки, до которой их
    /// видел телефон на следующем кадре; отметка не записана — до «сейчас». Отметка не убывает.
    fn deliver_sensors(&self);

    /// Подать ровно тот кадр, о котором отвечает [`Self::upcoming`], с ответом камеры — на ближайшем ходе потока
    /// подачи.
    ///
    /// # Errors
    /// [`NothingDue`]: кадра, ждущего заказа, нет.
    fn order_frame(&self) -> Result<(), NothingDue>;

    /// Чем кончился последний заказ.
    fn last_order(&self) -> OrderOutcome;

    /// Подготовка: вместо материала подаётся стоп-кадр первого кадра отрезка, пока приложение входит в нужный режим.
    fn hold_before_material(&self);

    /// Конец подготовки: новый поток кадров с первого кадра отрезка.
    fn begin_material(&self);

    /// Метка сцены кадра, пришедшего приложению с меткой `sensor_ns`, по отрезку, где материал играл последним;
    /// `None` — такого отрезка ещё нет или кадр снят часами до него (стоп-кадр подготовки). Нужна тем, кто ищет в
    /// прогоне кадр сцены (кадры-эталоны, FR124). Без ожидания: зовётся и с потока рендера.
    fn scene_time_of(&self, sensor_ns: i64) -> Option<i64>;
}
