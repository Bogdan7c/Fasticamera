//! Что попросили выгрузить: разбор флагов и перевод времени в номера кадров материала.

use std::collections::BTreeSet;
use std::time::Duration;

use replay_camera::playback::playlist::Playlist;

/// Слово «выгрузить всё, что ушло в кодер».
const ALL: &str = "all";

/// В каком виде выгружать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    /// Только PNG 16 бит.
    Png,
    /// Только сырые байты картинки кодера.
    Raw,
    /// И то и другое.
    #[default]
    Both,
}

impl ExportFormat {
    /// Разбирает значение `--export-format`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "png" => Some(Self::Png),
            "raw" => Some(Self::Raw),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    pub(super) const fn writes_png(self) -> bool {
        matches!(self, Self::Png | Self::Both)
    }

    pub(super) const fn writes_raw(self) -> bool {
        matches!(self, Self::Raw | Self::Both)
    }
}

/// Один пункт просьбы, как он написан в командной строке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePick {
    /// Всё, что ушло в кодер.
    All,
    /// Номера кадров материала с `first` по `last` включительно.
    Frames {
        /// Первый номер.
        first: u64,
        /// Последний номер.
        last: u64,
    },
    /// Кадр, ближайший к моменту от начала материала.
    Moment(Duration),
    /// Кадры не раньше `from` и раньше `to` (как `--time`).
    Span {
        /// Начало отрезка.
        from: Duration,
        /// Конец отрезка (не входит).
        to: Duration,
    },
}

/// Просьба о выгрузке.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ExportRequest {
    /// Ничего не выгружать.
    #[default]
    Off,
    /// Выгрузить названные кадры.
    Frames {
        /// Что выгружать.
        picks: Vec<FramePick>,
        /// В каком виде.
        format: ExportFormat,
    },
}

/// Разбирает список `--export-frames`: `120`, `10..20`, `all` через запятую.
pub fn parse_frame_list(text: &str) -> Option<Vec<FramePick>> {
    text.split(',')
        .map(|word| match word.trim() {
            ALL => Some(FramePick::All),
            word => {
                let (first, last) = word.split_once("..").unwrap_or((word, word));
                let (first, last) = (first.parse().ok()?, last.parse().ok()?);
                (first <= last).then_some(FramePick::Frames { first, last })
            }
        })
        .collect()
}

/// Разбирает список `--export-time`: секунды материала `1.5` или отрезки `ОТ..ДО` через запятую.
pub fn parse_time_list(text: &str) -> Option<Vec<FramePick>> {
    let seconds = |text: &str| Duration::try_from_secs_f64(text.trim().parse().ok()?).ok();
    text.split(',')
        .map(|word| match word.split_once("..") {
            Some((from, to)) => {
                let (from, to) = (seconds(from)?, seconds(to)?);
                (from < to).then_some(FramePick::Span { from, to })
            }
            None => seconds(word).map(FramePick::Moment),
        })
        .collect()
}

/// Почему просьбу нельзя выполнить на этом материале.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SelectionError {
    /// Номер за концом материала.
    #[error("кадра {frame} в материале нет: в нём {frames} кадров, номера с 0")]
    NoSuchFrame {
        /// Первый номер за концом из просимых.
        frame: u64,
        /// Кадров в материале.
        frames: u64,
    },
    /// Момент за концом материала.
    #[error("момента {at:?} в материале нет: последний кадр снят через {length:?} от начала")]
    NoSuchMoment {
        /// Просимый момент.
        at: Duration,
        /// Момент последнего кадра.
        length: Duration,
    },
    /// В отрезке нет ни одного кадра.
    #[error("между {from:?} и {to:?} от начала материала нет ни одного кадра")]
    EmptySpan {
        /// Начало отрезка.
        from: Duration,
        /// Конец отрезка.
        to: Duration,
    },
}

/// Просьба, переведённая в номера кадров.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExportSelection {
    All,
    Listed(BTreeSet<u64>),
}

impl ExportSelection {
    /// Переводит пункты в номера кадров списка материала `playlist`.
    pub(super) fn resolve(picks: &[FramePick], playlist: &Playlist) -> Result<Self, SelectionError> {
        if picks.contains(&FramePick::All) {
            return Ok(Self::All);
        }
        let shots = &playlist.shots;
        let count = shots.len() as u64;
        let first_ns = shots.first().map_or(0, |shot| shot.scene_ns);
        let length = Duration::from_nanos(
            shots
                .last()
                .map_or(0, |shot| u64::try_from(shot.scene_ns - first_ns).unwrap_or(0)),
        );
        let scene_ns = |since: Duration| first_ns.saturating_add(i64::try_from(since.as_nanos()).unwrap_or(i64::MAX));
        let mut frames = BTreeSet::new();
        for pick in picks {
            match *pick {
                FramePick::All => {}
                FramePick::Frames { first, last } => {
                    if last >= count {
                        return Err(SelectionError::NoSuchFrame {
                            frame: first.max(count),
                            frames: count,
                        });
                    }
                    frames.extend(first..=last);
                }
                FramePick::Moment(at) => {
                    if at > length || shots.is_empty() {
                        return Err(SelectionError::NoSuchMoment { at, length });
                    }
                    let wanted = scene_ns(at);
                    let after = playlist.first_at_or_after(wanted);
                    // Ближайший из двух соседей; ровно посередине — более ранний.
                    let nearest = [after.checked_sub(1), Some(after)]
                        .into_iter()
                        .flatten()
                        .filter(|&index| index < shots.len())
                        .min_by_key(|&index| shots[index].scene_ns.abs_diff(wanted));
                    frames.extend(nearest.map(|index| index as u64));
                }
                FramePick::Span { from, to } => {
                    let start = playlist.first_at_or_after(scene_ns(from));
                    let end = playlist.first_at_or_after(scene_ns(to));
                    if start >= end {
                        return Err(SelectionError::EmptySpan { from, to });
                    }
                    frames.extend(start as u64..end as u64);
                }
            }
        }
        Ok(Self::Listed(frames))
    }

    /// Есть ли просимые номера среди `first..=last`.
    pub(super) fn wants_any(&self, first: u64, last: u64) -> bool {
        match self {
            Self::All => true,
            Self::Listed(frames) => frames.range(first..=last).next().is_some(),
        }
    }

    /// Просят ли этот номер.
    pub(super) fn wants(&self, frame: u64) -> bool {
        self.wants_any(frame, frame)
    }
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
