//! Позиция воспроизведения: что играть дальше, витки, смена отрезка, конец и «сначала».
//!
//! Чистый тип без потоков и часов: его держит под замком владелец (бэкенд и поток подачи), а он только отвечает на
//! вопросы и запоминает, что уже отдано.

use camera_contract::ids::CameraId;
use camera_source::{EndOfMaterial, WarmUpState};

use super::playlist::Playlist;

/// Кадр, который надо подать следующим.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// Место в списке кадров.
    pub index: usize,
    /// Отрезок съёмки: смена отрезка — новый поток.
    pub run: usize,
    /// Растёт на каждое начало сначала (виток, «сначала»): смена числа — новый поток.
    pub generation: u64,
}

/// Откуда камера начинает поток.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    /// С этого кадра.
    At(usize),
    /// Эта камера в списке не снимала.
    NoSuchCamera,
}

/// Позиция в одном списке кадров.
#[derive(Debug, Clone)]
pub struct Director {
    playlist: std::sync::Arc<Playlist>,
    next: usize,
    lap: u32,
    generation: u64,
    at_end: EndOfMaterial,
    /// Материал доиграл и стоит на последнем кадре.
    holding: bool,
    /// Хоть один кадр уже отдан.
    played: bool,
    /// Прибавка к записанному номеру кадра: номера растут и через витки, и через возвраты к прежним отрезкам.
    number_shift: i64,
    last_number: Option<i64>,
}

impl Director {
    pub fn new(playlist: std::sync::Arc<Playlist>, at_end: EndOfMaterial) -> Self {
        Self {
            playlist,
            next: 0,
            lap: 1,
            generation: 0,
            at_end,
            holding: false,
            played: false,
            number_shift: 0,
            last_number: None,
        }
    }

    pub fn playlist(&self) -> &std::sync::Arc<Playlist> {
        &self.playlist
    }

    pub fn lap(&self) -> u32 {
        self.lap
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn at_end(&self) -> EndOfMaterial {
        self.at_end
    }

    pub fn is_holding(&self) -> bool {
        self.holding
    }

    /// Что подавать сейчас; `None` — материал замер на последнем кадре (или список пуст).
    ///
    /// Конец списка обрабатывается здесь: при повторе начинается следующий виток, иначе позиция замирает.
    pub fn peek(&mut self) -> Option<Position> {
        if self.next >= self.playlist.shots.len() {
            match self.at_end {
                EndOfMaterial::Repeat if !self.playlist.shots.is_empty() => self.rewind(),
                EndOfMaterial::Repeat | EndOfMaterial::HoldLastFrame => {
                    self.holding = true;
                    return None;
                }
            }
        }
        let shot = self.playlist.shots.get(self.next)?;
        Some(Position {
            index: self.next,
            run: shot.run,
            generation: self.generation,
        })
    }

    /// Кадры за текущим, чтобы читать их вперёд. Заглядывает и за конец витка, позицию не двигает.
    pub fn upcoming(&self, count: usize) -> Vec<usize> {
        let total = self.playlist.shots.len();
        let limit = match self.at_end {
            EndOfMaterial::Repeat => count.min(total),
            EndOfMaterial::HoldLastFrame => count.min(total.saturating_sub(self.next)),
        };
        (0..limit).map(|offset| (self.next + offset) % total.max(1)).collect()
    }

    /// Номер кадра камеры, под которым кадр `index` уйдёт, если отдать его сейчас (`None` — у кадра нет ответа).
    /// Позицию и счёт не меняет.
    pub fn number_for(&self, index: usize) -> Option<i64> {
        let recorded = self.playlist.shots.get(index)?.recorded_frame_number?;
        let shifted = recorded.saturating_add(self.number_shift);
        Some(match self.last_number {
            Some(last) if shifted <= last => last + 1,
            _ => shifted,
        })
    }

    /// Кадр `position` отдан приложению под номером [`Self::number_for`].
    ///
    /// Позиция из прошлого поколения (пока кадр подавался, нажали «сначала») позицию не двигает, но номер учтён.
    pub fn emitted(&mut self, position: Position) {
        let number = self.number_for(position.index);
        if let (Some(number), Some(recorded)) = (
            number,
            self.playlist
                .shots
                .get(position.index)
                .and_then(|shot| shot.recorded_frame_number),
        ) {
            self.number_shift = number.saturating_sub(recorded);
            self.last_number = Some(number);
        }
        if position.generation == self.generation {
            self.next = position.index + 1;
        }
        self.played = true;
    }

    /// Начать сначала: и посреди материала, и с последнего кадра.
    pub fn restart(&mut self) {
        // Ещё не игравший материал уже в начале: лишний виток не нужен.
        if self.played {
            self.rewind();
        }
    }

    pub fn set_at_end(&mut self, at_end: EndOfMaterial) {
        self.at_end = at_end;
        // Замерший материал, которому велели повторяться, идёт с начала (`peek` начнёт виток сам).
        if at_end == EndOfMaterial::Repeat {
            self.holding = false;
        }
    }

    /// С какого кадра начался бы поток камеры `camera`; позицию не меняет.
    ///
    /// Первый поток и поток после конца — с начала; перенастройка — с текущего места; другая камера — с ближайшего
    /// следующего её отрезка, а если дальше она не снимала — с первого.
    pub fn would_open(&self, camera: &CameraId) -> Opening {
        let from = if self.holding || self.next >= self.playlist.shots.len() {
            0
        } else {
            self.next
        };
        self.playlist
            .next_of_camera(camera, from)
            .or_else(|| self.playlist.next_of_camera(camera, 0))
            .map_or(Opening::NoSuchCamera, Opening::At)
    }

    /// Движок открыл поток камеры `camera`: переставляет позицию туда, откуда она должна играть.
    pub fn open_camera(&mut self, camera: &CameraId) -> Opening {
        let opening = self.would_open(camera);
        if self.holding || self.next >= self.playlist.shots.len() {
            self.restart();
        }
        if let Opening::At(index) = opening {
            self.next = index;
        }
        opening
    }

    /// Кадр, который пойдёт следующим.
    pub fn next_index(&self) -> usize {
        self.next
    }

    /// Поставить позицию на кадр `index` (вторая камера идёт за основной по времени).
    pub fn seek(&mut self, index: usize) {
        self.next = index;
        self.holding = false;
    }

    /// Разгон для потока, начинающегося с кадра `index`, когда подаётся кадр `current`.
    pub fn warm_up(&self, stream_began_at: usize, current: usize) -> WarmUpState {
        if stream_began_at > 0 {
            return WarmUpState::StartedMidway;
        }
        match (self.playlist.first_useful_ns, self.playlist.shots.get(current)) {
            (Some(first_useful), Some(shot)) if shot.scene_ns >= first_useful => WarmUpState::Passed,
            (Some(_), _) => WarmUpState::WarmingUp,
            (None, _) => WarmUpState::Unknown,
        }
    }

    fn rewind(&mut self) {
        self.next = 0;
        self.lap += 1;
        self.generation += 1;
        self.holding = false;
    }
}

#[cfg(test)]
#[path = "director_tests.rs"]
mod tests;
