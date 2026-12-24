//! Правило выбора модели совмещения шумодава (аффинная или гомография) и след разной модели.
//!
//! Модель выбирается по F-отношению `model_f_ratio` против порога значимости. F стороны гуляет от арифметики
//! видеокарты, поэтому у порога стороны вправе выбрать разное. Правило отличает это от дефекта:
//!
//! * а) каждая сторона сама с собой: гомография ⇔ F посчитан и не ниже порога. Считался ли F, видно по
//!   `model_rss_perspective` (само F бывает отрицательным);
//! * б) «спор у порога»: разная модель, обе стороны верны своему F и оба F не дальше окна от порога — не
//!   расхождение, но считается. `|ΔF|` — только справочно;
//! * в) УЧАСТОК — кадры между двумя общими перезапусками памяти шумодава (`outcome = restarted` у обеих сторон на
//!   одном кадре). До первого расхождения участка сравнивается строго. Начало расхождения — кадр, где у сторон разная
//!   модель, вердикт совмещения или решение о сбросе. Всё после него до общего перезапуска — СЛЕДСТВИЕ (цепочка
//!   «модель или вердикт → затравка → плитки → перезапуск»): отдельная строка отчёта с числами;
//! * г) начало объяснено дефектом телефона (`explained_by`), когда на этом же кадре его гомография посчитана заведомо
//!   неверно: остаток подгонки с большей свободой оказался в разы больше аффинного. Один только отрицательный F
//!   ничего не объясняет: без разной модели, вердикта или сброса на том же кадре участок не начинается. Начало без
//!   этого признака остаётся расхождением и называется поимённо. Дефект починен, поэтому признак действует только для
//!   сцен старых сборок телефона (`phone_revisions` файла допусков).
//!
//! Без поля F судить нечем: разная модель остаётся расхождением, след отделяется так же.

use std::collections::BTreeSet;

use camera_motion::MotionConfig;
use serde::Serialize;
use serde_json::Value;

use super::fields::Mismatch;
use super::tolerances::ModelRuleTolerances;

/// Запись совмещения в журнале.
pub(super) const ALIGN_KIND: &str = "denoise_align";

const MODEL: &str = "model";
const F_RATIO: &str = "model_f_ratio";
const RSS: &str = "model_rss_perspective";
const PERSPECTIVE: &str = "perspective";
/// Параметров у гомографии: степеней свободы остатка `2·n − 8`.
const HOMOGRAPHY_PARAMETERS: f64 = 8.0;

/// Поля записи совмещения, которые выносит сам вердикт: расходятся — совмещение принято по-разному.
const VERDICT_FIELDS: [&str; 3] = ["status", "soft_rebase", "promoted_keyframe"];

/// Что на кадре начала расхождения зависит от решения о кадре. Плитки считаются до выбора модели и сюда не входят.
pub(super) const DECISION_DEPENDENT_FIELDS: [&str; 12] = [
    "denoise_align.model",
    "denoise_align.status",
    "denoise_align.soft_rebase",
    "denoise_align.promoted_keyframe",
    "denoise_align.frame_to_anchor",
    "denoise_align.residual_px",
    "denoise_align.expected_error_px",
    "denoise_align.inlier_tiles",
    "denoise_frame.outcome",
    "denoise_frame.fold",
    "denoise_frame.history",
    "denoise_gpu_reset",
];

/// Что правило увидело на сцене.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ModelRuleReport {
    /// Порог F телефона и откуда он.
    pub phone_threshold: Threshold,
    /// Порог F порта и откуда он.
    pub port_threshold: Threshold,
    /// Кадры «спора у порога».
    pub disputes: Vec<usize>,
    /// Начала расхождения, объяснённые неверным сравнением моделей на телефоне.
    pub broken_phone_fits: BTreeSet<usize>,
    /// Начала расхождения без этого признака: остаются расхождением.
    pub unexplained_starts: BTreeSet<usize>,
    /// След: кадры от начала расхождения (или спора у порога) до общего перезапуска памяти, вместе с началом.
    pub consequences: BTreeSet<usize>,
    /// Кадры с нарушением правила а.
    pub violations: Vec<usize>,
    /// Кадры с разной моделью, где F не записан и правило не проверить.
    pub unverified: Vec<usize>,
    /// Наибольшая `|ΔF|` там, где F посчитан у обеих; справочно.
    pub max_f_difference: Option<f64>,
    /// Кадров после разгона вне следа.
    pub clean_frames: usize,
    /// Кадров после разгона всего.
    pub frames_after_warm_up: usize,
}

/// Порог значимости гомографии одной стороны.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Threshold {
    /// Значение.
    pub value: f64,
    /// Записан в заголовке журнала стороны; иначе взят из настроек совмещения этой сборки.
    pub from_header: bool,
}

impl Threshold {
    /// Сверка разных версий алгоритма отказывает раньше (`ALGORITHM_VERSION`), поэтому без заголовка настройка
    /// сборки — та же, с которой сторона считала.
    pub(super) fn of(header: Option<f64>) -> Self {
        Self {
            value: header.unwrap_or_else(|| MotionConfig::default().image.perspective_significance_ratio),
            from_header: header.is_some(),
        }
    }
}

/// Можно ли объяснять расхождение неверными суммами остатков на телефоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PhoneModelSums {
    /// Сцена снята сборкой с дефектом.
    KnownBroken,
    /// Сборка без дефекта (или неизвестная): прощать нечего.
    Trusted,
}

impl PhoneModelSums {
    /// `app_revision` — сборка из заголовка журнала телефона.
    pub(super) fn of(app_revision: Option<&str>, tolerances: &ModelRuleTolerances) -> Self {
        let broken = &tolerances.broken_phone_fit.phone_revisions;
        if app_revision.is_some_and(|revision| broken.iter().any(|known| known == revision)) {
            Self::KnownBroken
        } else {
            Self::Trusted
        }
    }
}

/// Итог правила: отчёт и расхождения по кадрам.
pub(super) struct ModelRule {
    pub(super) report: ModelRuleReport,
    pub(super) violations: Vec<(usize, Mismatch)>,
}

/// Кадр на входе правила.
pub(super) struct ModelFrame<'record> {
    pub(super) number: usize,
    /// Записи совмещения телефона и порта.
    pub(super) phone_align: Option<&'record Value>,
    pub(super) port_align: Option<&'record Value>,
    /// Стороны по-разному решили о сбросе памяти на этом кадре (снятие опоры видеокартой, исход шумодава).
    pub(super) reset_decisions_differ: bool,
    /// Обе стороны начали память шумодава заново на этом кадре.
    pub(super) common_restart: bool,
}

/// Одна сторона на кадре.
struct Side<'record> {
    record: &'record Value,
    model: &'record Value,
    /// Внешний `None` — полей нет в журнале; внутренний — F на кадре не считался.
    f_ratio: Option<Option<f64>>,
    inliers: Option<f64>,
}

impl<'record> Side<'record> {
    fn of(record: &'record Value) -> Self {
        Self {
            record,
            model: &record[MODEL],
            f_ratio: record.get(RSS).map(|rss| rss.as_f64().and(record[F_RATIO].as_f64())),
            inliers: record["inlier_tiles"].as_f64(),
        }
    }

    fn verdict_differs(&self, other: &Self) -> bool {
        VERDICT_FIELDS
            .iter()
            .any(|field| self.record[*field] != other.record[*field])
    }

    /// Правило а: `true` — модель противоречит своему же F.
    fn contradicts_own_f(&self, threshold: f64) -> bool {
        self.f_ratio
            .is_some_and(|f| (self.model == PERSPECTIVE) != f.is_some_and(|f| f >= threshold))
    }

    /// F посчитан и не дальше `window` от порога.
    fn near(&self, threshold: f64, window: f64) -> bool {
        self.f_ratio.flatten().is_some_and(|f| (f - threshold).abs() <= window)
    }

    /// Отношение остатка аффинной подгонки к остатку гомографии, восстановленное из F:
    /// `F = ((RSS₆ − RSS₈)/2) / (RSS₈/(2n − 8))`. `None` — F не считался или степеней свободы нет.
    fn affine_to_perspective_rss(&self) -> Option<f64> {
        let f = self.f_ratio.flatten()?;
        let freedom = 2.0 * self.inliers? - HOMOGRAPHY_PARAMETERS;
        (freedom > 0.0).then(|| 1.0 + 2.0 * f / freedom)
    }

    fn words(&self) -> Value {
        Value::from(format!(
            "{} при F {}",
            self.model,
            self.f_ratio.flatten().map_or_else(|| "—".to_owned(), |f| f.to_string())
        ))
    }
}

impl ModelRule {
    /// Проходит кадры по порядку; `boundary` — первый кадр после разгона.
    pub(super) fn of<'record>(
        frames: impl IntoIterator<Item = ModelFrame<'record>>,
        phone_threshold: Threshold,
        port_threshold: Threshold,
        phone_sums: PhoneModelSums,
        boundary: usize,
        tolerances: &ModelRuleTolerances,
    ) -> Self {
        let mut report = ModelRuleReport {
            phone_threshold,
            port_threshold,
            ..ModelRuleReport::default()
        };
        let mut violations = Vec::new();
        // Идёт ли след расхождения до общего перезапуска памяти.
        let mut trace = false;
        for frame in frames {
            let number = frame.number;
            if frame.common_restart {
                trace = false;
            }
            let (phone, port) = (frame.phone_align.map(Side::of), frame.port_align.map(Side::of));
            let mut differs = frame.reset_decisions_differ || phone.is_some() != port.is_some();
            // Спор у порога: разная модель законна, но память после неё всё равно расходится.
            let mut dispute = false;
            // Нарушение правила а — своё расхождение, дефект телефона его не объясняет.
            let mut contradicts = false;
            if let Some((phone, port)) = phone.as_ref().zip(port.as_ref()) {
                let models_differ = phone.model != port.model;
                let broken: Vec<String> = [
                    ("телефона", phone, phone_threshold.value),
                    ("порта", port, port_threshold.value),
                ]
                .into_iter()
                .filter(|(_, side, threshold)| side.contradicts_own_f(*threshold))
                .map(|(name, _, threshold)| {
                    format!("сторона {name} выбрала модель вопреки своему F (порог {threshold})")
                })
                .collect();
                if let Some((left, right)) = phone.f_ratio.flatten().zip(port.f_ratio.flatten()) {
                    let difference = (left - right).abs();
                    report.max_f_difference =
                        Some(report.max_f_difference.map_or(difference, |max| max.max(difference)));
                }
                let judged = phone.f_ratio.is_some() && port.f_ratio.is_some();
                if models_differ && !judged {
                    report.unverified.push(number);
                }
                contradicts = !broken.is_empty();
                if contradicts {
                    report.violations.push(number);
                    violations.push((
                        number,
                        Mismatch {
                            field: format!("{ALIGN_KIND}.{F_RATIO}"),
                            phone: phone.words(),
                            port: port.words(),
                            allowed: broken.join("; "),
                            excess: f64::INFINITY,
                            explained_by: None,
                        },
                    ));
                }
                differs |= models_differ || phone.verdict_differs(port);
                dispute = models_differ
                    && !contradicts
                    && !frame.reset_decisions_differ
                    && !phone.verdict_differs(port)
                    && phone.near(phone_threshold.value, tolerances.dispute_f_window)
                    && port.near(port_threshold.value, tolerances.dispute_f_window);
                if dispute {
                    report.disputes.push(number);
                }
            }
            if differs && !trace {
                let phone_fit_broken = phone_sums == PhoneModelSums::KnownBroken
                    && phone
                        .as_ref()
                        .and_then(Side::affine_to_perspective_rss)
                        .is_some_and(|ratio| ratio < tolerances.broken_phone_fit.rss_ratio_floor);
                if phone_fit_broken && !contradicts {
                    report.broken_phone_fits.insert(number);
                } else if !dispute {
                    report.unexplained_starts.insert(number);
                }
                trace = true;
            }
            if trace {
                report.consequences.insert(number);
            }
            if number >= boundary {
                report.frames_after_warm_up += 1;
                report.clean_frames += usize::from(!trace);
            }
        }
        Self { report, violations }
    }
}
