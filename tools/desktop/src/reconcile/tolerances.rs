//! Допуски сверки: один файл `tools/desktop/config/reconcile-tolerances.json`.
//!
//! Поле называется как `вид.путь` (`stab_frame.correction[]`, `shader_summary.zones.luma_q1023_sum[]`); номера
//! элементов списков в правилах не пишутся. В шаблоне `*` — любые знаки одной части пути (без точки), `**` в конце —
//! всё остальное. Действует первое подходящее правило; без правила дробные числа сравниваются с `float_absolute`,
//! всё остальное (перечисления, флаги, целые, строки) — точно.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Имя файла допусков рядом с конфигом инструмента.
pub const TOLERANCES_FILE_NAME: &str = "reconcile-tolerances.json";

/// Почему допуски не прочитались.
#[derive(Debug, thiserror::Error)]
pub enum TolerancesError {
    /// Файл не открылся.
    #[error("файл допусков {path}: {source}")]
    Io {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Файл не разбирается.
    #[error("файл допусков {path}: {source}")]
    Parse {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: serde_json::Error,
    },
    /// Правило без объяснения: допуск без причины не принимается.
    #[error("файл допусков: у правила «{0}» пустая причина или ссылка объяснения")]
    Unexplained(String),
}

/// Что правило разрешает.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Allowance {
    /// Поле не сравнивается.
    Ignore,
    /// Только равенство.
    Exact,
    /// `|телефон − порт| ≤ предел`.
    Absolute(f64),
    /// `|телефон − порт| ≤ предел × большее по модулю`.
    Relative(f64),
    /// Матрица 3×3: углы кадра `width × height` переносятся не дальше `limit_px` друг от друга.
    Corners {
        /// Предел, пиксели.
        limit_px: f64,
        /// Ширина кадра, в координатах которого задана матрица.
        width: f64,
        /// Его высота.
        height: f64,
    },
    /// Список сравнивается суммой по кадру: доля от большей суммы.
    FrameSum {
        /// Доля.
        relative: f64,
        /// При стольких кадрах в памяти шумодава вместо доли — квант на ячейку (ничья округления веса).
        #[serde(default)]
        rounding_tie_at: Option<u64>,
    },
    /// Сумма по кадру расходится не больше чем на `share` от числа ячеек сетки шумодава.
    FrameCells {
        /// Доля.
        share: f64,
    },
    /// Плитки кадра: сильнее `limit` расходятся не больше доли `share`.
    FrameShare {
        /// Порог одной плитки.
        limit: f64,
        /// Разрешённая доля плиток кадра.
        share: f64,
    },
    /// Не ворота: только справочная строка за сцену.
    Reference,
}

impl Allowance {
    /// Правило называет список или матрицу целиком, а не их элементы.
    pub fn takes_container(self) -> bool {
        matches!(
            self,
            Self::Corners { .. }
                | Self::FrameSum { .. }
                | Self::FrameCells { .. }
                | Self::FrameShare { .. }
                | Self::Reference
        )
    }
}

/// Числа правила выбора модели шумодава (сам порог F — в настройках совмещения, не здесь).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRuleTolerances {
    /// «Спор у порога»: оба F не дальше этого от порога.
    pub dispute_f_window: f64,
    /// Почему такие.
    pub reason: String,
    /// Признак того, что телефон неверно сложил остатки двух моделей.
    pub broken_phone_fit: BrokenPhoneFit,
}

/// Старая сборка телефона неверно складывала остатки моделей (сами подгонки верны; причина и починка — шапка
/// `tile_solve_homography.comp`): разная модель из-за этого — объяснённый предел, а не дефект порта.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrokenPhoneFit {
    /// Сборки приложения, у которых дефект был (`app.revision` заголовка журнала). Остальным расхождение не прощается:
    /// дефект починен, и та же примета у новой сборки — новая поломка.
    pub phone_revisions: Vec<String>,
    /// Наименьшее отношение остатка аффинной подгонки к остатку гомографии, при котором гомографии ещё верят.
    pub rss_ratio_floor: f64,
    /// Строка таблицы «Чего ПК не воспроизводит».
    pub explained_by: String,
    /// Почему такой порог.
    pub reason: String,
}

/// Правило одного поля или группы.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Шаблон `вид.путь`.
    pub field: String,
    /// Допуск.
    pub allow: Allowance,
    /// Почему такой.
    pub reason: String,
    /// Строка таблицы «Чего ПК не воспроизводит» README: расхождения по этому правилу — объяснённый предел ПК.
    #[serde(default)]
    pub explained_by: Option<String>,
    /// Правило действует, только когда поле-признак равно названному значению у обеих сторон; иначе поле
    /// сравнивается без правила.
    #[serde(default)]
    pub when: Option<Condition>,
}

/// Признак записи, при котором действует правило.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// Путь `вид.поле` в той же записи, без номеров элементов.
    pub field: String,
    /// Значение, при котором правило действует.
    pub equals: serde_json::Value,
}

/// Поле с меткой времени: у порта оно в часах прогона и переводится в часы сцены перед сравнением.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockField {
    /// Шаблон `вид.путь`.
    pub field: String,
    /// Что это за метка.
    pub reason: String,
}

/// Допуск дробных чисел без своего правила.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultFloat {
    /// Абсолютный предел.
    pub limit: f64,
    /// Почему такой.
    pub reason: String,
}

/// Допуск отношения: от `min` до `max` включительно.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatioRange {
    /// Нижняя граница.
    pub min: f64,
    /// Верхняя граница.
    pub max: f64,
    /// Почему такие.
    pub reason: String,
}

/// Допуски картинок-эталонов, в единицах 10-битного кода.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceTolerances {
    /// Средняя разница канала.
    pub mean_code: DefaultFloat,
    /// 99,9-й процентиль разницы канала.
    pub p999_code: DefaultFloat,
    /// Отношение энергии мелкой текстуры порта к телефону.
    pub detail_energy_ratio: RatioRange,
}

/// Весь файл допусков.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tolerances {
    /// Дробные числа без правила.
    pub float_absolute: DefaultFloat,
    /// Системы и стадии сводок, без сверки которых общий итог — не «сошлось», даже если расхождений нет.
    pub required_systems: Vec<String>,
    /// Сколько разошедшихся полей системы перечислить в отчёте.
    pub listed_fields: usize,
    /// Система → раздел `config-versions.json`, где лежит номер версии её алгоритма.
    pub version_keys: BTreeMap<String, String>,
    /// Поля-метки времени.
    pub scene_clock: Vec<ClockField>,
    /// Правила полей.
    pub rules: Vec<Rule>,
    /// Правило выбора модели шумодава.
    pub model_rule: ModelRuleTolerances,
    /// Картинки-эталоны.
    pub reference_frames: ReferenceTolerances,
}

impl Tolerances {
    /// Читает и проверяет файл допусков.
    ///
    /// # Errors
    /// [`TolerancesError`].
    pub fn load(path: &Path) -> Result<Self, TolerancesError> {
        let text = std::fs::read_to_string(path).map_err(|source| TolerancesError::Io {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text).map_err(|error| match error {
            ParseFailure::Json(source) => TolerancesError::Parse {
                path: path.to_owned(),
                source,
            },
            ParseFailure::Unexplained(field) => TolerancesError::Unexplained(field),
        })
    }

    fn parse(text: &str) -> Result<Self, ParseFailure> {
        let parsed: Self = serde_json::from_str(text).map_err(ParseFailure::Json)?;
        let blank = |text: &str| text.trim().is_empty();
        for rule in &parsed.rules {
            if blank(&rule.reason) || rule.explained_by.as_deref().is_some_and(blank) {
                return Err(ParseFailure::Unexplained(rule.field.clone()));
            }
        }
        let fit = &parsed.model_rule.broken_phone_fit;
        if blank(&parsed.model_rule.reason) || blank(&fit.reason) || blank(&fit.explained_by) {
            return Err(ParseFailure::Unexplained("model_rule".to_owned()));
        }
        let pictures = &parsed.reference_frames;
        for (field, reason) in [
            ("reference_frames.mean_code", &pictures.mean_code.reason),
            ("reference_frames.p999_code", &pictures.p999_code.reason),
            (
                "reference_frames.detail_energy_ratio",
                &pictures.detail_energy_ratio.reason,
            ),
        ] {
            if blank(reason) {
                return Err(ParseFailure::Unexplained(field.to_owned()));
            }
        }
        for clock in &parsed.scene_clock {
            if blank(&clock.reason) {
                return Err(ParseFailure::Unexplained(clock.field.clone()));
            }
        }
        Ok(parsed)
    }

    /// Первое правило, подходящее полю.
    pub fn rule_for(&self, field: &str) -> Option<&Rule> {
        self.rules.iter().find(|rule| matches_pattern(&rule.field, field))
    }

    /// Метка времени ли это поле.
    pub fn is_scene_clock(&self, field: &str) -> bool {
        self.scene_clock
            .iter()
            .any(|clock| matches_pattern(&clock.field, field))
    }
}

/// Почему текст допусков отвергнут (путь к нему знает только [`Tolerances::load`]).
enum ParseFailure {
    Json(serde_json::Error),
    Unexplained(String),
}

/// Подходит ли поле под шаблон (см. модуль).
fn matches_pattern(pattern: &str, field: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix(".**") {
        let parts = prefix.split('.').count();
        let mut split = field.match_indices(['.', '[']);
        // Голова поля из стольких же частей, сколько в шаблоне; хвост может быть любым, в том числе пустым.
        let head_end = split.nth(parts - 1).map_or(field.len(), |(index, _)| index);
        return matches_pattern(prefix, &field[..head_end]);
    }
    let mut pattern_parts = pattern.split('.');
    let mut field_parts = field.split('.');
    loop {
        match (pattern_parts.next(), field_parts.next()) {
            (None, None) => return true,
            (Some(pattern), Some(part)) if matches_part(pattern, part) => {}
            _ => return false,
        }
    }
}

/// Одна часть пути против шаблона с не более чем одной звёздочкой.
fn matches_part(pattern: &str, part: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == part,
        Some((head, tail)) => part.len() >= head.len() + tail.len() && part.starts_with(head) && part.ends_with(tail),
    }
}

#[cfg(test)]
#[path = "tolerances_tests.rs"]
mod tests;
