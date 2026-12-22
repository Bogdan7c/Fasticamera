//! [`SceneInputs`] — единственная дверь порта к сцене: только входы, ничего из решений телефона (E92, E141).
//!
//! Что внутри и что снаружи. Внутри — читатель формата сцены ([`SceneReader`]) и входы журнала. Наружу читатель
//! формата не отдаётся: через него достаются опись памяти алгоритмов, счётчики рекордера и путь к журналу, то есть всё,
//! что порт считает сам или проверяет только на приёмке. Здесь собраны методы, которые отдают лишь входы.

use std::collections::BTreeMap;
use std::path::Path;

use frame_journal::input_reader::JournalInput;
use raw_series::scene::{
    AudioLines, CameraDescriptionText, ConfigPart, ConfigText, FrameQuery, SceneAudio, SceneCompletion, SceneFrame,
    SceneReadError, SceneReader, SceneSensor, SceneStream, SceneTimeline, SceneWarning, SensorKind, SensorLines,
    SensorSample, SensorStreamId, SensorWindow, StreamTimeline,
};
use raw_series::{EnvironmentFacts, FrameIndex, GyroPolicy, GyroSlice, RecordingEnvironment};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySample;
use thiserror::Error;

use crate::brief::SceneBrief;
use crate::journal_state::{JournalAbsence, JournalInputsState};
use crate::placement::{PlacedInput, SceneFrameIndex, place_inputs};

/// Входы нельзя разместить среди кадров.
#[derive(Debug, Error)]
pub enum PlacementError {
    /// Журнал не отдал входов: смотри [`SceneInputs::journal`], там причина.
    #[error("в журнале сцены нет входов, размещать нечего")]
    NoInputsInJournal,
    /// Кадры сцены не прочитались: лента оборвалась на повреждённом сегменте.
    #[error("кадры сцены не прочитались: {0}")]
    Scene(#[from] SceneReadError),
}

/// Сцена, открытая для порта: кадры, датчики, звук, конфигурация и входы журнала.
#[derive(Debug)]
pub struct SceneInputs {
    reader: SceneReader,
    brief: SceneBrief,
    journal: JournalInputsState,
}

impl SceneInputs {
    /// Открывает каталог сцены (или серии версии 1). Сцену, которую читать нельзя, отвергает с причиной; беды
    /// журнала (нет, старая схема, не читается) отвергать не мешают и названы в [`Self::journal`].
    pub fn open(directory: &Path) -> Result<Self, SceneReadError> {
        let reader = SceneReader::open(directory)?;
        let brief = SceneBrief::of_scene(reader.facts(), reader.completion(), reader.streams());
        let journal = JournalInputsState::load(&reader);
        Ok(Self { reader, brief, journal })
    }

    /// Короткие факты о сцене.
    pub fn brief(&self) -> &SceneBrief {
        &self.brief
    }

    /// Что за телефон и сборка записали сцену (профили и настройки порт выбирает по этому).
    pub fn environment(&self) -> &RecordingEnvironment {
        &self.reader.facts().environment
    }

    /// Окружение в начале записи: нагрев и свободное место.
    pub fn start_facts(&self) -> &EnvironmentFacts {
        &self.reader.facts().start_facts
    }

    /// Чем кончилась запись: порту это говорит, что дыра в конце — от рекордера, а не от камеры.
    pub fn completion(&self) -> &SceneCompletion {
        self.reader.completion()
    }

    /// Что журнал сказал о входах.
    pub fn journal(&self) -> &JournalInputsState {
        &self.journal
    }

    /// Причина, по которой журнала при сцене нет; `None` — журнал есть (прочитан, старой схемы или не читается).
    pub fn journal_absence(&self) -> Option<&JournalAbsence> {
        match &self.journal {
            JournalInputsState::Absent(absence) => Some(absence),
            JournalInputsState::Available(_)
            | JournalInputsState::PredatesInputs { .. }
            | JournalInputsState::Unreadable(_) => None,
        }
    }

    /// Что читатель отбросил или заметил, не отказываясь открыть сцену (оборванный хвост, пропавший файл датчика).
    pub fn warnings(&self) -> &[SceneWarning] {
        self.reader.warnings()
    }

    /// Отметки доставки гироскопа: метка сенсора кадра → метка последнего отсчёта, который телефон видел на этом кадре
    /// (запись-вход `sensor_delivery`, E143). Потребителей на кадре двое (стабилизатор и шумодав) — берётся поздняя
    /// отметка. Пусто — журнала со входами нет или потребители гироскоп не читали; кадра без отметки в таблице нет.
    pub fn gyro_delivery_marks(&self) -> BTreeMap<i64, i64> {
        let mut marks = BTreeMap::new();
        let JournalInputsState::Available(inputs) = &self.journal else {
            return marks;
        };
        for line in &inputs.lines {
            let JournalInput::SensorDelivery(delivery) = &line.input else {
                continue;
            };
            if let Some(until_ns) = delivery.gyro_until_ns {
                let mark = marks.entry(delivery.sensor_ns).or_insert(until_ns);
                *mark = until_ns.max(*mark);
            }
        }
        marks
    }

    /// Входы журнала вместе с их местом среди кадров сцены, по возрастанию сквозного номера.
    pub fn placed_inputs(&self) -> Result<Vec<PlacedInput>, PlacementError> {
        let JournalInputsState::Available(inputs) = &self.journal else {
            return Err(PlacementError::NoInputsInJournal);
        };
        let frames = SceneFrameIndex::build(&self.reader, &self.brief.warm_up)?;
        Ok(place_inputs(&inputs.lines, &frames))
    }

    // --- Кадры и ответы камеры -------------------------------------------------------------------------

    /// Сколько кадров в потоке.
    pub fn frame_count(&self, stream: SceneStream) -> Result<u64, SceneReadError> {
        self.reader.frame_count(stream)
    }

    /// Кадр потока по номеру: паспорт и ответ камеры сразу, байты — по требованию.
    pub fn frame(&mut self, stream: SceneStream, index: FrameIndex) -> Result<SceneFrame, SceneReadError> {
        self.reader.frame(stream, index)
    }

    /// Номер кадра, отвечающего запросу (по номеру, метке сенсора или номеру кадра камеры); `None` — такого нет.
    pub fn find_frame(&mut self, stream: SceneStream, query: FrameQuery) -> Result<Option<FrameIndex>, SceneReadError> {
        self.reader.find_frame(stream, query)
    }

    /// Лента всей сцены: кадры, смены потока и дыры по порядку метки сенсора.
    pub fn timeline(&self) -> SceneTimeline {
        self.reader.timeline()
    }

    /// Лента одного потока.
    pub fn stream_timeline(&self, stream: SceneStream) -> Result<StreamTimeline, SceneReadError> {
        self.reader.stream_timeline(stream)
    }

    // --- Датчики и звук --------------------------------------------------------------------------------

    /// Датчики сцены с номерами для запросов ниже.
    pub fn sensors(&self) -> Vec<(SensorStreamId, &SceneSensor)> {
        self.reader.sensors()
    }

    /// Первый датчик этого вида; `None` — такого в сцене нет.
    pub fn sensor_with_kind(&self, kind: SensorKind) -> Option<SensorStreamId> {
        self.reader.sensor_with_kind(kind)
    }

    /// Показания датчика в `[from, to]` и по соседу с каждой стороны.
    pub fn sensor_window(
        &self,
        id: SensorStreamId,
        from: BoottimeNanos,
        to: BoottimeNanos,
    ) -> Result<SensorWindow<SensorSample>, SceneReadError> {
        self.reader.sensor_window(id, from, to)
    }

    /// Все строки датчика по порядку, включая потери.
    pub fn sensor_lines(&self, id: SensorStreamId) -> Result<SensorLines, SceneReadError> {
        self.reader.sensor_lines(id)
    }

    /// Показания гироскопа в `[from, to]` и покрытие интервала.
    pub fn gyro_between(
        &self,
        from: BoottimeNanos,
        to: BoottimeNanos,
        policy: GyroPolicy,
    ) -> Result<GyroSlice, SceneReadError> {
        self.reader.gyro_between(from, to, policy)
    }

    /// Показания гравитации вокруг `[from, to]`.
    pub fn gravity_between(
        &self,
        from: BoottimeNanos,
        to: BoottimeNanos,
    ) -> Result<SensorWindow<GravitySample>, SceneReadError> {
        self.reader.gravity_between(from, to)
    }

    /// Все строки гироскопа по порядку, включая потери.
    pub fn gyro_lines(&self) -> SensorLines {
        self.reader.gyro_lines()
    }

    /// Все строки гравитации по порядку, включая потери.
    pub fn gravity_lines(&self) -> SensorLines {
        self.reader.gravity_lines()
    }

    /// Звуковая дорожка; `None` — у сцены её нет.
    pub fn audio(&self) -> Option<&SceneAudio> {
        self.reader.audio()
    }

    /// Индекс звука по порядку (формат, блоки, дыры); `None` — дорожки нет.
    pub fn audio_lines(&self) -> Option<AudioLines> {
        self.reader.audio().map(SceneAudio::lines)
    }

    // --- Конфигурация и описания камер -----------------------------------------------------------------

    /// Части конфигурации, которые есть в сцене.
    pub fn config_parts(&self) -> Vec<ConfigPart> {
        self.reader
            .facts()
            .config
            .iter()
            .map(|stored| stored.part.clone())
            .collect()
    }

    /// Часть конфигурации и ответ, проверена ли её сумма печатью; `None` — такой части в сцене нет.
    pub fn config_text(&self, part: &ConfigPart) -> Result<Option<ConfigText>, SceneReadError> {
        self.reader.config_text(part)
    }

    /// Описание камеры целиком и ответ, проверена ли его сумма; `None` — для этой камеры описания нет.
    pub fn camera_description(&self, camera: &str) -> Result<Option<CameraDescriptionText>, SceneReadError> {
        self.reader.camera_description_text(camera)
    }
}
