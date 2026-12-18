//! Отчёт о проверке сцены: находки, предупреждения и их сбор.

use serde::Serialize;

use crate::events::FrameIndex;
use crate::gyro::GyroCoverage;
use crate::scene::audio_line::AudioTrackSummary;
use crate::scene::error::SceneReadError;
use crate::scene::files::ScenePlace;
use crate::scene::reader::{SceneCompletion, SceneWarning};
use crate::scene::segment::{FrameSpan, SceneStream};
use crate::scene::sensor::SensorKind;
use crate::scene::sensor_line::SensorTrackSummary;

/// Что делает сцену негодной.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "problem")]
pub enum SceneProblem {
    /// Итога нет: запись оборвана. Кадры до обрыва читаются.
    AbandonedWithoutOutcome,
    NoFramesWritten,
    /// Испорчены байты кадра.
    FrameDamaged {
        stream: SceneStream,
        frame: FrameIndex,
        place: ScenePlace,
        detail: String,
    },
    /// Испорчена строка индекса: кадр может быть цел, но найти его нечем.
    FrameIndexDamaged {
        stream: SceneStream,
        frame: FrameIndex,
        place: ScenePlace,
        detail: String,
    },
    /// Номер кадра камеры пропущен внутри непрерывного потока, и никто не сказал почему.
    UnnamedFrameLoss {
        stream: SceneStream,
        before: FrameIndex,
        frames: u64,
    },
    /// Испорчен, обрезан или пропал файл.
    FileDamaged {
        place: ScenePlace,
        detail: String,
    },
    /// Испорчен или не лежит в файле полный ответ камеры на кадр (капля в `*.results.bin`).
    RawResultDamaged {
        stream: SceneStream,
        frame: FrameIndex,
        place: ScenePlace,
        detail: String,
    },
    /// Файлы целы, но противоречат друг другу.
    Disagreement {
        place: ScenePlace,
        detail: String,
    },
    /// Журнала при сцене нет.
    JournalMissing {
        reason: String,
    },
}

/// О чём стоит знать, но годность это не отнимает.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "warning")]
pub enum SceneVerifyWarning {
    /// Камера потеряла кадры; места названы в индексе.
    CameraLostFrames {
        stream: SceneStream,
        frames: u64,
    },
    /// Метки времени показывают дыры, о которых индекс не говорит (поток не мог судить или темп менялся).
    UnmarkedTimestampGaps {
        stream: SceneStream,
        gaps: u64,
        first_before: FrameIndex,
    },
    /// Гироскоп не покрывает сцену.
    GyroNotCovering {
        coverage: GyroCoverage,
    },
    /// Показания датчика вытеснены и названы.
    SensorSamplesLost {
        file: String,
        /// Сколько показаний потеряно по названным в строках потерь числам.
        samples: u64,
        /// Сколько строк потерь; у потери с неизвестным числом показаний видна хотя бы она.
        losses: u64,
    },
    /// Опись памяти называет кадр сброса, которого в сцене нет. Рендер сбрасывает память раньше, чем рекордер
    /// записывает кадр, поэтому такой сброс — предупреждение: запись кадра могла не состояться (потеря рекордера),
    /// а память чиста с начала сцены всё равно.
    MemoryResetFrameNotInScene {
        owner: String,
        detail: String,
    },
    AudioGaps {
        gaps: u64,
    },
    /// При закрытии данные не удалось сбросить на носитель.
    DataNotSynced {
        message: String,
    },
    /// Приёмник кадров камеры упирался в предел пула: кадры задержаны, не потеряны.
    ReaderPoolExhausted {
        count: u64,
    },
    /// Сегмент лежит в каталоге, но в итоге сцены его нет.
    UnlistedSegment {
        segment: String,
    },
    /// Читатель отбросил хвост оборванной записи.
    Dropped(SceneWarning),
}

/// Один поток в отчёте.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StreamReport {
    pub stream: SceneStream,
    pub frames: u64,
    pub segments: u64,
    pub span: Option<FrameSpan>,
    pub camera_lost_frames: u64,
    /// Первый кадр, которому нельзя верить: испорчены его байты или строка индекса.
    pub first_damaged_frame: Option<FrameIndex>,
}

/// Один датчик в отчёте: что прочитано из его файла.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SensorReport {
    pub file: String,
    pub kind: SensorKind,
    pub summary: SensorTrackSummary,
}

/// Отчёт о проверке сцены.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneVerifyReport {
    pub format_version: u32,
    pub scene_id: String,
    pub completion: SceneCompletion,
    pub streams: Vec<StreamReport>,
    /// Датчики в порядке, в котором их отдаёт читатель.
    pub sensors: Vec<SensorReport>,
    pub audio: AudioTrackSummary,
    pub problems: Vec<SceneProblem>,
    pub warnings: Vec<SceneVerifyWarning>,
}

impl SceneVerifyReport {
    /// Годна ли сцена (см. описание модуля).
    pub fn is_usable(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Находки, собранные по ходу проверки.
#[derive(Default)]
pub(super) struct Findings {
    pub problems: Vec<SceneProblem>,
    pub warnings: Vec<SceneVerifyWarning>,
}

impl Findings {
    /// Добавляет находку о файле. Один и тот же файл сначала проверяется по общей сумме, потом по содержанию:
    /// вторая находка о файле целиком ничего нового не скажет.
    pub(super) fn push_file_problem(&mut self, problem: SceneProblem) {
        let repeats_known = matches!(&problem, SceneProblem::FileDamaged { place, .. }
            if self.problems.iter().any(|known| matches!(known, SceneProblem::FileDamaged { place: known, .. } if known == place)));
        if !repeats_known {
            self.problems.push(problem);
        }
    }

    /// Файл сцены пропал.
    pub(super) fn push_missing_file(&mut self, name: &str) {
        self.push_file_problem(missing_file(ScenePlace::whole(name)));
    }

    /// Раскладывает ошибку чтения: порча и противоречие — находка, отказ самого накопителя — ошибка проверки.
    pub(super) fn note(&mut self, error: SceneReadError) -> Result<(), SceneReadError> {
        let problem = match error {
            SceneReadError::Damaged { place, message } => SceneProblem::FileDamaged { place, detail: message },
            SceneReadError::Inconsistent { place, message } => SceneProblem::Disagreement { place, detail: message },
            SceneReadError::FileAbsent { name } => missing_file(ScenePlace::whole(name)),
            SceneReadError::Io { place, source } if source.kind() == std::io::ErrorKind::NotFound => {
                missing_file(place)
            }
            other => return Err(other),
        };
        self.push_file_problem(problem);
        Ok(())
    }
}

fn missing_file(place: ScenePlace) -> SceneProblem {
    SceneProblem::FileDamaged {
        place,
        detail: "файл пропал".to_owned(),
    }
}
