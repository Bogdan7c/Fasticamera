//! Итог сверки: то, что уходит в JSON и в таблицу.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use super::aggregate::SceneReference;
use super::model_rule::ModelRuleReport;
use super::references::{ReferencesReport, ReferencesVerdict};

/// Вердикт одной системы.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SystemVerdict {
    /// Сошлась с границы разгона.
    Matched,
    /// Разошлась после границы разгона.
    Diverged,
    /// Расхождения только объяснённые пределами ПК из файла допусков.
    Explained,
    /// Расхождений нет, но сверена меньшая часть: вердикт «сошлась» не заслужен.
    Partial {
        /// Почему.
        reason: String,
    },
    /// Стадия сводок не работала ни на одной стороне: слой включён у обеих, записей и отказов нет.
    NotRun,
    /// Сверять нечего.
    NothingToCompare {
        /// На чьей стороне не хватило записей.
        lacking: Side,
        /// Почему.
        reason: String,
    },
    /// Сверить нельзя (целиком или с какого-то кадра).
    Incomparable {
        /// Первый несравнимый кадр; `None` — вся система.
        from_frame: Option<usize>,
        /// Почему.
        reason: String,
    },
}

/// На чьей стороне чего-то не хватило.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// У телефона (его журнал или эталоны).
    Phone,
    /// У прогона порта.
    Port,
    /// У обеих сторон.
    Both,
}

/// Обещанное, но не сверенное. Хоть один пропуск — общий итог уже не «сошлось».
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    /// Чего не хватило: имя системы, «кадры сцены» или «кадры-эталоны».
    pub what: String,
    /// Сколько: кадров, эталонов или (для системы) одна система.
    pub count: usize,
    /// Первый такой кадр; `None` — пропуск не привязан к кадру.
    pub first_frame: Option<usize>,
    /// Чья сторона.
    pub side: Side,
    /// Почему.
    pub reason: String,
}

/// Хвост сцены: кадры, записи темпа которых телефон сделал благодаря кадрам после конца сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SceneTail {
    /// Первый такой кадр.
    pub first_frame: usize,
    /// Сколько кадров.
    pub frames: usize,
}

/// Одно разошедшееся поле.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldReport {
    /// `вид.путь` (номера элементов — от первого расхождения).
    pub field: String,
    /// На скольких кадрах разошлось (начиная с границы разгона).
    pub frames: usize,
    /// Первый такой кадр.
    pub first_frame: usize,
    /// Значение телефона на кадре худшего превышения.
    pub phone: Value,
    /// Значение порта там же.
    pub port: Value,
    /// Допуск.
    pub allowed: String,
}

/// Расхождения, объяснённые пределом ПК.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplainedReport {
    /// Поле.
    pub field: String,
    /// Строка таблицы «Чего ПК не воспроизводит».
    pub explained_by: String,
    /// На скольких кадрах.
    pub frames: usize,
}

/// Итог одной системы. Номера кадров — место кадра в сцене, с нуля.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SystemReport {
    /// Имя системы.
    pub system: String,
    /// Вердикт.
    #[serde(flatten)]
    pub verdict: SystemVerdict,
    /// Сколько кадров сравнено (где хоть у одной стороны есть записи).
    pub frames_compared: usize,
    /// С этого кадра и до конца всё в допуске; `None` — не сошлась и к концу или нечего было сравнивать.
    pub converged_from: Option<usize>,
    /// Первый разошедшийся кадр после границы разгона.
    pub first_diverged: Option<usize>,
    /// Разошедшихся кадров после границы разгона.
    pub diverged_frames: usize,
    /// Разошедшихся кадров внутри разгона (не дефект).
    pub warm_up_diverged_frames: usize,
    /// Худшие поля, первым — самое большое превышение.
    pub fields: Vec<FieldReport>,
    /// Объяснённые расхождения.
    pub explained: Vec<ExplainedReport>,
    /// Оговорки: версии неизвестны, привязка по порядку, записей нет.
    pub notes: Vec<String>,
    /// Кадры «следствия разной модели»: в вердикт не входят, но названы.
    pub model_consequence: Option<ConsequenceReport>,
    /// Сколько кадров после разгона не несут след разной модели; `None` — система от него не зависит.
    pub clean_frames: Option<CleanFrames>,
    /// Справочные меры за сцену: не ворота.
    pub reference: Vec<SceneReference>,
}

/// Чистые кадры после разгона.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CleanFrames {
    /// Без следа разной модели.
    pub clean: usize,
    /// Всего после разгона.
    pub total: usize,
}

/// Числа системы на кадрах «следствия разной модели».
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConsequenceReport {
    /// Сколько кадров вынесено.
    pub frames: usize,
    /// На скольких из них числа вышли за допуск.
    pub diverged_frames: usize,
    /// Худшие поля.
    pub fields: Vec<FieldReport>,
}

/// Общий исход команды.
/// Общий исход сверки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Сверено всё обещанное, расхождений нет.
    Matched,
    /// Есть расхождение.
    Diverged,
    /// Расхождений нет, но сверено не всё обещанное.
    Partial,
    /// Не сверено ничего.
    Incomparable,
}

impl Outcome {
    /// Расхождение важнее неполноты; «сошлось» — только без единого пропуска.
    pub fn of(systems: &[SystemReport], references: &ReferencesVerdict, gaps: &[Gap]) -> Self {
        let any = |wanted: fn(&SystemVerdict) -> bool| systems.iter().any(|system| wanted(&system.verdict));
        if any(|verdict| matches!(verdict, SystemVerdict::Diverged)) || *references == ReferencesVerdict::Diverged {
            Self::Diverged
        } else if !any(|verdict| {
            matches!(
                verdict,
                SystemVerdict::Matched | SystemVerdict::Explained | SystemVerdict::Partial { .. }
            )
        }) {
            Self::Incomparable
        } else if gaps.is_empty() {
            Self::Matched
        } else {
            Self::Partial
        }
    }

    /// Код выхода команды.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Matched => 0,
            Self::Diverged => 1,
            Self::Partial | Self::Incomparable => 2,
        }
    }
}

/// Отчёт сверки.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReconcileReport {
    /// Сцена.
    pub scene: PathBuf,
    /// Прогон порта.
    pub run_dir: PathBuf,
    /// Общий исход.
    pub outcome: Outcome,
    /// Кадров основного потока в сцене.
    pub scene_frames: usize,
    /// Из них подано прогоном (только они и сверяются).
    pub paired_frames: usize,
    /// Первый кадр полезной части; `None` — вся сцена один разгон.
    pub warm_up_boundary: Option<usize>,
    /// Первый кадр после дыры рекордера.
    pub recorder_hole_from: Option<usize>,
    /// Оговорки о журналах и сцене.
    pub notes: Vec<String>,
    /// Системы.
    pub systems: Vec<SystemReport>,
    /// Кадры-эталоны.
    pub reference_frames: ReferencesReport,
    /// Что из обещанного не сверено; пусто — сверено всё.
    pub gaps: Vec<Gap>,
    /// Хвост сцены: не расхождение и не пробел; `None` — всё, что писал телефон, порт мог получить.
    pub scene_tail: Option<SceneTail>,
    /// Зеркальный хвост: кадры, до которых журнал телефона не дошёл, а порт их обработал.
    pub phone_tail: Option<SceneTail>,
    /// Правило выбора модели шумодава: споры у порога, следствия, нарушения.
    pub model_rule: ModelRuleReport,
    /// Обязательные системы, исключённые из сверки флагом `--systems`.
    pub excluded_systems: Vec<String>,
}
