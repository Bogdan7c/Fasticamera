//! Итог сравнения: структура для машинного вывода и человеческое описание расхождений.

use std::fmt;

use serde::Serialize;
use serde_json::Value;

/// Чем кончилось сравнение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Прогоны совпали.
    Match,
    /// Есть хотя бы одно расхождение.
    Diverged,
    /// Сравнить не получилось; причина — в [`CompareReport::reason`].
    Incomparable,
}

impl Verdict {
    /// Код выхода процесса: совпали, разошлись, нельзя сравнить.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Match => 0,
            Self::Diverged => 1,
            Self::Incomparable => 2,
        }
    }
}

/// Сравнённая пара файлов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComparedFile {
    /// Имя файла; `a ~ b`, если у прогонов имена разные.
    pub name: String,
    /// Строк в первом прогоне.
    pub left_lines: u64,
    /// Строк во втором прогоне.
    pub right_lines: u64,
}

/// Одно расхождение.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Divergence {
    /// Пара файлов, как в [`ComparedFile::name`].
    pub file: String,
    /// Номер строки с единицы.
    pub line: u64,
    /// Вид записи: `k` (с событием или действием), `kind` проигрывателя, `служба.вызов`, `video_sum`, `screen_sum`.
    pub record: String,
    /// Номер кадра камеры приложения, если он в строке есть.
    pub seq: Option<u64>,
    /// Путь поля; пустой — у одной стороны строки нет вовсе.
    pub field: String,
    /// Значение в первом прогоне; `None` — поля (строки) нет.
    pub left: Option<Value>,
    /// Значение во втором прогоне; `None` — поля (строки) нет.
    pub right: Option<Value>,
}

impl fmt::Display for Divergence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = |value: &Option<Value>| value.as_ref().map_or_else(|| "нет".to_owned(), Value::to_string);
        write!(formatter, "{}, строка {}, {}", self.file, self.line, self.record)?;
        if let Some(seq) = self.seq {
            write!(formatter, ", кадр {seq}")?;
        }
        if !self.field.is_empty() {
            write!(formatter, ", поле {}", self.field)?;
        }
        write!(formatter, ": {} против {}", side(&self.left), side(&self.right))
    }
}

/// Итог сравнения двух прогонов.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompareReport {
    /// Итог.
    pub verdict: Verdict,
    /// Почему сравнить нельзя.
    pub reason: Option<String>,
    /// Что сравнено.
    pub files: Vec<ComparedFile>,
    /// Первые расхождения в порядке обхода файлов.
    pub divergences: Vec<Divergence>,
    /// Сколько расхождений всего.
    pub total_divergences: u64,
    /// Самый ранний кадр приложения среди ВСЕХ расхождений, не только перечисленных.
    pub first_diverged_seq: Option<u64>,
    #[serde(skip)]
    listed_limit: usize,
}

impl CompareReport {
    pub(super) fn new(listed_limit: usize) -> Self {
        Self {
            verdict: Verdict::Match,
            reason: None,
            files: Vec::new(),
            divergences: Vec::new(),
            total_divergences: 0,
            first_diverged_seq: None,
            listed_limit,
        }
    }

    pub(super) fn add(&mut self, divergence: Divergence) {
        self.total_divergences += 1;
        self.first_diverged_seq = [self.first_diverged_seq, divergence.seq].into_iter().flatten().min();
        if self.divergences.len() < self.listed_limit {
            self.divergences.push(divergence);
        }
    }

    pub(super) fn mark_incomparable(&mut self, reason: String) {
        self.reason = Some(reason);
    }

    /// Выставляет итог по собранному.
    pub(super) fn finish(mut self) -> Self {
        self.verdict = if self.reason.is_some() {
            Verdict::Incomparable
        } else if self.total_divergences > 0 {
            Verdict::Diverged
        } else {
            Verdict::Match
        };
        self
    }
}
