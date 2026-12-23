//! Кадры-эталоны (FR124): готовая картинка телефона против картинки порта того же кадра сцены, точка в точку.
//!
//! Пара находится по ключу кадра СЦЕНЫ (порт кладёт свои кадры с ним же). Вердикт — по кадрам после разгона и до дыры
//! рекордера. Разные размер, формат или цвет — «сверить нельзя», а не «разошлось»: сравнивать такие числа нечем.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use raw_series::reference::compare::{ChannelDifference, PictureDifference, ReferencePicture, compare_references};
use raw_series::reference::{ReferenceFrameEntry, ReferenceKey, ReferenceReader};
use serde::Serialize;

use super::tolerances::ReferenceTolerances;

/// Вердикт по эталонам.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ReferencesVerdict {
    /// Расхождений нет, но не всем эталонам телефона после разгона нашлась пара у порта.
    Partial {
        /// Чего не хватило.
        reason: String,
    },
    /// Все сравненные кадры в допуске.
    Matched,
    /// Хотя бы один кадр вне допуска.
    Diverged,
    /// Сверять нечего.
    NothingToCompare {
        /// Почему.
        reason: String,
    },
    /// Сверить нельзя.
    Incomparable {
        /// Почему.
        reason: String,
    },
}

/// Разница одного канала в единицах 10-битного кода.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ChannelReport {
    /// Наибольшая.
    pub max_code: u16,
    /// Средняя.
    pub mean_code: f64,
    /// 99,9-й процентиль.
    pub p999_code: u16,
    /// PSNR, дБ; `null` — картинки равны.
    pub psnr_db: Option<f64>,
    /// Энергия мелкой текстуры порта к телефону; `null` — у телефона её нет.
    pub detail_energy_ratio: Option<f64>,
}

impl From<ChannelDifference> for ChannelReport {
    fn from(difference: ChannelDifference) -> Self {
        Self {
            max_code: difference.max_code,
            mean_code: difference.mean_code,
            p999_code: difference.p999_code,
            psnr_db: difference.psnr_db,
            detail_energy_ratio: difference.detail_energy_ratio,
        }
    }
}

/// Чем кончилась сверка одного эталона.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ReferenceStatus {
    /// Сравнён.
    Compared {
        /// Что вышло за допуск; пусто — кадр сошёлся.
        exceeded: Vec<String>,
        /// Красный, зелёный, синий.
        channels: [ChannelReport; 3],
    },
    /// Кадр «следствия разной модели»: числа показаны, в вердикт не входят.
    ModelConsequence {
        /// Что вышло за допуск.
        exceeded: Vec<String>,
        /// Красный, зелёный, синий.
        channels: [ChannelReport; 3],
    },
    /// Не сравнивался: разгон или дыра рекордера.
    Outside {
        /// Почему.
        reason: String,
    },
    /// Телефон эталон сцены сохранил, а порт картинку этого кадра не снял.
    PortMissing {
        /// Почему.
        reason: String,
    },
    /// Телефон эталон этого кадра не сохранил: сверять нечего, вердикт это не портит.
    PhoneSkipped {
        /// Почему.
        reason: String,
    },
    /// Пара есть, а сравнить её нельзя.
    Unusable {
        /// Почему.
        reason: String,
    },
}

/// Один эталон сцены.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReferenceFrameReport {
    /// Место кадра в сцене, с нуля; `null` — такого кадра в ленте сцены нет.
    pub frame: Option<usize>,
    /// Номер кадра телефона.
    pub sequence: u64,
    /// Итог.
    #[serde(flatten)]
    pub status: ReferenceStatus,
}

/// Раздел отчёта о кадрах-эталонах.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReferencesReport {
    /// Вердикт.
    #[serde(flatten)]
    pub verdict: ReferencesVerdict,
    /// Сравненных кадров.
    pub compared: usize,
    /// Из них вне допуска.
    pub diverged: usize,
    /// Эталонов телефона после разгона без картинки порта.
    pub port_missing: usize,
    /// Эталонов, которые телефон не сохранил.
    pub phone_skipped: usize,
    /// Эталонов на кадрах «следствия разной модели».
    pub model_consequences: usize,
    /// Худшее по всем сравненным кадрам и каналам.
    pub worst: Option<ChannelReport>,
    /// Эталоны по порядку кадров.
    pub frames: Vec<ReferenceFrameReport>,
}

/// Что известно о кадрах сцены для границ сравнимости.
pub(super) struct ComparableFrames<'scene> {
    /// Метки кадров сцены по порядку.
    pub(super) sensor_ns: &'scene [i64],
    /// Первый кадр после разгона; `None` — вся сцена разгон.
    pub(super) first_useful: Option<usize>,
    /// Первый кадр после дыры рекордера.
    pub(super) hole_from: Option<usize>,
    /// Кадры «следствия разной модели».
    pub(super) model_consequences: &'scene BTreeSet<usize>,
}

impl ComparableFrames<'_> {
    fn frame_of(&self, key: ReferenceKey) -> Option<usize> {
        self.sensor_ns.iter().position(|sensor_ns| *sensor_ns == key.sensor_ns)
    }

    /// Почему кадр не входит в вердикт; `None` — входит.
    fn outside(&self, frame: usize) -> Option<&'static str> {
        if self.first_useful.is_none_or(|first| frame < first) {
            Some("кадр разгона")
        } else if self.hole_from.is_some_and(|hole| frame >= hole) {
            Some("после дыры рекордера")
        } else {
            None
        }
    }
}

/// Сверяет эталоны сцены с кадрами прогона.
pub(super) fn compare_reference_frames(
    scene_dir: &Path,
    run_dir: &Path,
    frames: &ComparableFrames<'_>,
    tolerances: &ReferenceTolerances,
) -> ReferencesReport {
    let empty = |verdict| ReferencesReport {
        verdict,
        compared: 0,
        diverged: 0,
        port_missing: 0,
        phone_skipped: 0,
        model_consequences: 0,
        worst: None,
        frames: Vec::new(),
    };
    let nothing = |reason: &str| {
        empty(ReferencesVerdict::NothingToCompare {
            reason: reason.to_owned(),
        })
    };
    let unreadable = |side: &str, error: String| {
        empty(ReferencesVerdict::Incomparable {
            reason: format!("эталоны {side} не читаются: {error}"),
        })
    };
    let phone = match ReferenceReader::open(scene_dir) {
        Ok(Some(phone)) => phone,
        Ok(None) => return nothing("в сцене нет кадров-эталонов"),
        Err(error) => return unreadable("сцены", error.to_string()),
    };
    // Прогон без файлов эталонов не снял ни одного: каждый эталон телефона после разгона остаётся без пары.
    let (port, absent_reason) = match ReferenceReader::open(run_dir) {
        Ok(Some(port)) => (
            Some(port),
            "порт картинку этого кадра не снял: не вывел на экран или копия не удалась",
        ),
        Ok(None) => (None, "прогон кадров-эталонов не снимал (--reference-frames like-scene)"),
        Err(error) => return unreadable("прогона", error.to_string()),
    };
    let port_frames: BTreeMap<i64, &ReferenceFrameEntry> = port
        .iter()
        .flat_map(ReferenceReader::frames)
        .map(|entry| (entry.info.key.sensor_ns, entry))
        .collect();
    let mut reports = Vec::new();
    for entry in phone.frames() {
        let key = entry.info.key;
        let frame = frames.frame_of(key);
        let status = match frame {
            None => ReferenceStatus::Unusable {
                reason: "такого кадра в ленте сцены нет".to_owned(),
            },
            Some(frame) => match (
                frames.outside(frame),
                port.as_ref().zip(port_frames.get(&key.sensor_ns)),
            ) {
                (Some(reason), _) => ReferenceStatus::Outside {
                    reason: reason.to_owned(),
                },
                (None, None) => ReferenceStatus::PortMissing {
                    reason: absent_reason.to_owned(),
                },
                (None, Some((port, candidate))) => match compare_one((&phone, entry), (port, candidate), tolerances) {
                    ReferenceStatus::Compared { exceeded, channels } if frames.model_consequences.contains(&frame) => {
                        ReferenceStatus::ModelConsequence { exceeded, channels }
                    }
                    status => status,
                },
            },
        };
        reports.push(ReferenceFrameReport {
            frame,
            sequence: key.sequence,
            status,
        });
    }
    reports.extend(phone.skipped().iter().map(|skip| ReferenceFrameReport {
        frame: frames.frame_of(skip.key),
        sequence: skip.key.sequence,
        status: ReferenceStatus::PhoneSkipped {
            reason: format!("телефон эталон не сохранил: {:?}", skip.reason),
        },
    }));
    reports.sort_by_key(|report| (report.frame, report.sequence));
    summarize(reports)
}

/// Сравнивает пару кадров и судит по допускам.
fn compare_one(
    (phone, reference): (&ReferenceReader, &ReferenceFrameEntry),
    (port, candidate): (&ReferenceReader, &ReferenceFrameEntry),
    tolerances: &ReferenceTolerances,
) -> ReferenceStatus {
    let unusable = |reason: String| ReferenceStatus::Unusable { reason };
    let pixels = |reader: &ReferenceReader, entry, side: &str| {
        reader
            .read_pixels(entry)
            .map_err(|error| format!("пиксели {side} не читаются: {error}"))
    };
    let (phone_pixels, port_pixels) = match (pixels(phone, reference, "телефона"), pixels(port, candidate, "порта"))
    {
        (Ok(phone_pixels), Ok(port_pixels)) => (phone_pixels, port_pixels),
        (Err(reason), _) | (_, Err(reason)) => return unusable(reason),
    };
    let difference = compare_references(
        ReferencePicture {
            info: reference.info,
            pixels: &phone_pixels,
        },
        ReferencePicture {
            info: candidate.info,
            pixels: &port_pixels,
        },
    );
    match difference {
        Ok(PictureDifference { red, green, blue }) => {
            let channels = [red, green, blue].map(ChannelReport::from);
            ReferenceStatus::Compared {
                exceeded: exceeded(&channels, tolerances),
                channels,
            }
        }
        Err(mismatch) => unusable(format!(
            "{mismatch:?}: телефон {:?} {}x{} {:?}/{:?}, порт {:?} {}x{} {:?}/{:?}",
            reference.info.format,
            reference.info.width,
            reference.info.height,
            reference.info.gamut,
            reference.info.transfer,
            candidate.info.format,
            candidate.info.width,
            candidate.info.height,
            candidate.info.gamut,
            candidate.info.transfer,
        )),
    }
}

/// Какие числа кадра вышли за допуск, словами с числом и пределом.
fn exceeded(channels: &[ChannelReport; 3], tolerances: &ReferenceTolerances) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, channel) in ["красный", "зелёный", "синий"].into_iter().zip(channels) {
        if channel.mean_code > tolerances.mean_code.limit {
            lines.push(format!(
                "{name}: средняя разница {:.3} кода при пределе {}",
                channel.mean_code, tolerances.mean_code.limit
            ));
        }
        if f64::from(channel.p999_code) > tolerances.p999_code.limit {
            lines.push(format!(
                "{name}: p99,9 разницы {} кодов при пределе {}",
                channel.p999_code, tolerances.p999_code.limit
            ));
        }
        let range = &tolerances.detail_energy_ratio;
        if let Some(ratio) = channel.detail_energy_ratio
            && !(range.min..=range.max).contains(&ratio)
        {
            lines.push(format!(
                "{name}: мелкая текстура {ratio:.3} от телефонной при допуске {}…{}",
                range.min, range.max
            ));
        }
    }
    lines
}

/// Считает итоги и выносит вердикт.
fn summarize(frames: Vec<ReferenceFrameReport>) -> ReferencesReport {
    let (mut compared, mut diverged, mut port_missing, mut phone_skipped) = (0, 0, 0, 0);
    let mut model_consequences = 0;
    let mut worst: Option<ChannelReport> = None;
    let mut unusable_reason = None;
    for report in &frames {
        match &report.status {
            ReferenceStatus::Compared { exceeded, channels } => {
                compared += 1;
                diverged += usize::from(!exceeded.is_empty());
                for channel in channels {
                    worst = Some(worst.map_or(*channel, |worst| worse(worst, *channel)));
                }
            }
            ReferenceStatus::ModelConsequence { .. } => model_consequences += 1,
            ReferenceStatus::Outside { .. } => {}
            ReferenceStatus::PortMissing { .. } => port_missing += 1,
            ReferenceStatus::PhoneSkipped { .. } => phone_skipped += 1,
            ReferenceStatus::Unusable { reason } => unusable_reason = Some(reason.clone()),
        }
    }
    let verdict = if diverged > 0 {
        ReferencesVerdict::Diverged
    } else if let Some(reason) = unusable_reason {
        ReferencesVerdict::Incomparable { reason }
    } else if port_missing > 0 {
        ReferencesVerdict::Partial {
            reason: format!("без пары у порта {port_missing} из {}", compared + port_missing),
        }
    } else if compared > 0 {
        ReferencesVerdict::Matched
    } else {
        ReferencesVerdict::NothingToCompare {
            reason: format!(
                "сравнимых эталонов нет: все в разгоне, после дыры рекордера, не сохранены телефоном или на кадрах \
                 следствия разной модели ({model_consequences})"
            ),
        }
    };
    ReferencesReport {
        verdict,
        compared,
        diverged,
        port_missing,
        phone_skipped,
        model_consequences,
        worst,
        frames,
    }
}

/// Худшее из двух по каждому числу.
fn worse(one: ChannelReport, other: ChannelReport) -> ChannelReport {
    let further_from_one = |ratio: f64, other: f64| {
        if (other - 1.0).abs() > (ratio - 1.0).abs() {
            other
        } else {
            ratio
        }
    };
    ChannelReport {
        max_code: one.max_code.max(other.max_code),
        mean_code: one.mean_code.max(other.mean_code),
        p999_code: one.p999_code.max(other.p999_code),
        // `null` — равные картинки, то есть бесконечный PSNR: худший — меньший из названных.
        psnr_db: match (one.psnr_db, other.psnr_db) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        },
        detail_energy_ratio: match (one.detail_energy_ratio, other.detail_energy_ratio) {
            (Some(one), Some(other)) => Some(further_from_one(one, other)),
            (one, other) => one.or(other),
        },
    }
}

#[cfg(test)]
#[path = "references_tests.rs"]
mod tests;
