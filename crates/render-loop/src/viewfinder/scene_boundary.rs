//! Граница RAW-сцены в видеопути рендера (sim-04, решения E98, E99, FR87): словарь команд и исходов.
//!
//! # Как это устроено
//! Приложение готовит сцену заранее (каталог, файлы, журнал, датчики), затем выбирает номер кадра `S` впереди —
//! номер кадра, который рендер ещё не получил — и шлёт [`super::VideoProbeCommand::SceneBoundary`]. Рендер отвечает
//! сразу: [`super::VideoProbeCommandOutcome::SceneBoundaryArmed`] (граница взведена) или
//! [`super::VideoProbeCommandOutcome::SceneBoundaryAlreadyPast`] (рендер уже принял кадр с номером не меньше `S`:
//! приложение выбирает новый `S`). Дальше рендер сам сбрасывает память алгоритмов перед первым кадром с номером не
//! меньше `S`, который он реально обрабатывает, и отчитывается событием
//! [`super::VideoProbeCommandOutcome::SceneMemoryReset`] — для манифеста сцены. Конец сцены —
//! [`super::VideoProbeCommand::SceneFinished`].
//!
//! # Где приложение читает ответ
//! Ответы на сами команды и событие сброса приходят тем же путём, что итоги остальных команд видеопути:
//! `RenderStatus::video_probe_commands` ([`super::VideoProbeCommandLog`]). Ответ на команду — в
//! `last`/`last_scene_boundary`, событие сброса — в `last_scene_memory_reset` (оно не затирает `last`: приходит
//! позже и не является ответом на команду).
//!
//! # Номер кадра
//! `sequence` — наш порядковый номер кадра (`RawFramePassport::sequence`, непрерывный на всю жизнь хаба потока
//! кадров), а не метка времени сенсора.

/// Номер запроса границы сцены: связывает команду, ответ на неё и событие сброса. Выдаёт приложение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SceneRequestId(pub u64);

/// Кадр, на котором что-то произошло с памятью сцены: номер кадра потока и метка сенсора (нс, `CLOCK_BOOTTIME`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneFrameStamp {
    /// Порядковый номер кадра потока (`RawFramePassport::sequence`).
    pub sequence: u64,
    /// Метка сенсора кадра, нс.
    pub sensor_timestamp_ns: i64,
}

/// Поток кадров, к которому относится память: номера и метки кадров у потоков свои.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneMemoryStream {
    /// Основная камера: то, что показывает видоискатель.
    Main,
    /// Вторая камера режима `Dual-Cam`.
    Secondary,
}

/// Чья память сброшена на границе сцены. Тот же закрытый список, что у записи журнала `memory_reset.owner`
/// (`frame_journal::record::MemoryOwner`): одно слово — один владелец.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneMemoryOwner {
    /// История шумодава (кадры, накопленные в памяти) и его бухгалтерия.
    DenoiseHistory,
    /// Опора совмещения шумодава.
    AlignmentReference,
    /// Долгая память стабилизатора: сдвиг после упора, автозум, горизонт и его включённость, модель оптостаба.
    StabilizerLongMemory,
    /// Автоэкспозиция рендера: сглаженная цель, «движется», «устоялась», холодный старт, предвспышка, слежение за сценой.
    AutoExposure,
    /// Расписание замеров (счётчик периода статистики: первый кадр сцены меряется).
    MeteringSchedule,
    /// Селектор плана зума (покой и чёткий план).
    ZoomPlanSelector,
    /// Удержание белого второй камеры: белая по подсказкам её HAL держится на прежнем значении, пока новое не вышло
    /// из полосы нечувствительности, и срока давности у удержания нет. Единственная память пути второй камеры
    /// (шумодава, совмещения, AE и стабилизатора у него нет); запросов к сенсору она не ведёт (3A второй камеры
    /// вендорские), поэтому сбрасывается (E91).
    SecondaryWhiteStabilizer,
}

impl SceneMemoryOwner {
    /// Все владельцы: сначала основного потока в порядке, в котором рендер их сбрасывает и перечисляет в событии,
    /// затем второго (его сброс приходит отдельным событием, см. [`SceneSecondaryResetEvent`]).
    pub const ALL: [Self; 7] = [
        Self::DenoiseHistory,
        Self::AlignmentReference,
        Self::StabilizerLongMemory,
        Self::AutoExposure,
        Self::MeteringSchedule,
        Self::ZoomPlanSelector,
        Self::SecondaryWhiteStabilizer,
    ];

    /// Поток, чьи кадры эта память обрабатывает.
    #[must_use]
    pub const fn stream(self) -> SceneMemoryStream {
        match self {
            Self::DenoiseHistory
            | Self::AlignmentReference
            | Self::StabilizerLongMemory
            | Self::AutoExposure
            | Self::MeteringSchedule
            | Self::ZoomPlanSelector => SceneMemoryStream::Main,
            Self::SecondaryWhiteStabilizer => SceneMemoryStream::Secondary,
        }
    }

    /// Слово для манифеста сцены (то же, что пишет журнал в `memory_reset.owner`, `snake_case`).
    #[must_use]
    pub const fn manifest_word(self) -> &'static str {
        match self {
            Self::DenoiseHistory => "denoise_history",
            Self::AlignmentReference => "alignment_reference",
            Self::StabilizerLongMemory => "stabilizer_long_memory",
            Self::AutoExposure => "auto_exposure",
            Self::MeteringSchedule => "metering_schedule",
            Self::ZoomPlanSelector => "zoom_plan_selector",
            Self::SecondaryWhiteStabilizer => "secondary_white_stabilizer",
        }
    }
}

/// Сброс памяти одного владельца: кто и перед каким кадром. Владельцы, чью память читает разные стадии конвейера,
/// сбрасываются перед разными кадрами в смысле момента (приём в очередь `look-ahead` и выдача из неё), а номер кадра
/// один и тот же, пока первый кадр сцены дошёл до обработки; если он не дошёл (кадр пропущен), выдача сбрасывает
/// перед следующим — и это видно здесь.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneOwnerReset {
    /// Чья память сброшена.
    pub owner: SceneMemoryOwner,
    /// Перед каким кадром.
    pub frame: SceneFrameStamp,
}

/// Событие «память сброшена на границе сцены» — строка для манифеста сцены и запись журнала по каждому владельцу.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneMemoryResetEvent {
    /// Запрос, который взвёл границу.
    pub request: SceneRequestId,
    /// Номер кадра `S`, который просили.
    pub from_sequence: u64,
    /// Первый принятый рендером кадр с номером не меньше `S`: перед ним начался сброс (у приложения это первый кадр
    /// сцены, с которого пишет рекордер, если оба не пропустили кадр `S`).
    pub frame: SceneFrameStamp,
    /// Каждый сброшенный владелец с кадром, перед которым его память сброшена.
    pub owners: Vec<SceneOwnerReset>,
}

/// Когда сброс памяти второй камеры случился относительно первого кадра сцены второй камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondaryResetTiming {
    /// Рендер узнал границу раньше, чем обработал первый кадр второй камеры с меткой не раньше неё: память сброшена
    /// ровно перед ним, и у порта с пустой памятью картинка с этого кадра та же.
    BeforeFirstSceneFrame,
    /// Кадры второй камеры с меткой не раньше границы уже были обработаны, когда рендер её узнал (вторая камера
    /// доставила кадры раньше основной): сброс сделан перед следующим кадром, а кадры сцены между границей и сбросом
    /// обработаны со старой памятью. Рекордер их пишет, порт их с пустой памятью не повторит.
    AfterSceneFramesWereProcessed,
}

/// Событие «память второй камеры сброшена на границе сцены» — строка для манифеста сцены и запись журнала.
///
/// Приходит отдельно от [`SceneMemoryResetEvent`] основной камеры и обычно позже него: первый кадр второй камеры
/// сцены (метка не раньше метки первого кадра основной) снят после первого кадра основной и приходит, как правило,
/// уже после того, как основная начала память заново. Событие основной камеры вторую не ждёт.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneSecondaryResetEvent {
    /// Запрос, который взвёл границу основного потока.
    pub request: SceneRequestId,
    /// Метка сенсора первого кадра сцены основного потока, нс: граница, «не раньше» которой считается первый кадр
    /// сцены второй камеры (то же правило, что у ворот вторичного потока рекордера).
    pub boundary_sensor_timestamp_ns: i64,
    /// Первый обработанный кадр второй камеры с меткой не раньше границы: перед ним память сброшена.
    pub frame: SceneFrameStamp,
    /// Успел ли сброс до первого кадра сцены второй камеры.
    pub timing: SecondaryResetTiming,
    /// Сброшенные владельцы второй камеры (все со [`SceneMemoryStream::Secondary`]), кадр у каждого — `frame`.
    pub owners: Vec<SceneOwnerReset>,
}
