//! Позиция воспроизведения: что играть дальше, витки, смена отрезка, стоп-кадр, конец и «сначала».
//!
//! Чистый тип без потоков и часов: его держит под замком владелец (бэкенд и поток подачи), а он только отвечает на
//! вопросы и запоминает, что уже отдано.
//!
//! Стоп-кадр — это та же позиция и счёт повторов: пока нажата пауза (или материал кончился без повтора), следующим
//! «кадром» остаётся последний отданный.

use std::ops::Range;

use camera_contract::ids::CameraId;
use camera_source::{EndOfMaterial, WarmUpState};

use super::playlist::Playlist;

/// Впервые этот кадр или повтор стоп-кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    /// Следующий кадр материала: позиция после него идёт дальше.
    Advance,
    /// Ещё раз последний отданный: позиция стоит.
    Repeat,
}

/// Кадр, который надо подать следующим.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// Место в списке кадров.
    pub index: usize,
    /// Отрезок съёмки: смена отрезка — новый поток.
    pub run: usize,
    /// Растёт на каждое начало сначала (виток, «сначала»): смена числа — новый поток.
    pub generation: u64,
    pub take: Take,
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
    /// Нажата пауза.
    paused: bool,
    /// Вторая камера стоит, потому что стоит основная, за которой она идёт.
    follows_still: bool,
    /// Сколько ещё кадров подать на паузе, прежде чем снова встать (шаг стоп-кадра).
    steps_left: u32,
    /// Идёт точный шаг: следующий кадр отдаётся, даже если позиция стоит на паузе или вслед за основной.
    exact_step: bool,
    /// Кадры списка, которые играют; `None` — все.
    window: Option<Range<usize>>,
    /// Подготовка пошагового прогона: следующий кадр подаётся стоп-кадром, позиция не идёт.
    preparing: bool,
    /// Последний кадр, отданный в этом поколении: он и повторяется. `None` — повторять нечего.
    last: Option<usize>,
    /// Сколько раз он уже повторён.
    repeats: u64,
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
            paused: false,
            follows_still: false,
            steps_left: 0,
            exact_step: false,
            window: None,
            preparing: false,
            last: None,
            repeats: 0,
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

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Сколько раз повторён последний отданный кадр.
    pub fn repeats(&self) -> u64 {
        self.repeats
    }

    /// Ограничивает позицию кадрами `window` списка; ещё не игравшая позиция встаёт на начало отрезка.
    pub fn set_window(&mut self, window: Range<usize>) {
        if !self.played {
            self.next = window.start;
        }
        self.window = Some(window);
    }

    /// Начало подготовки: пока она идёт, следующий кадр повторяется стоп-кадром.
    pub fn hold_before_material(&mut self) {
        self.preparing = true;
    }

    /// Конец подготовки: материал идёт с начала отрезка новым поколением (значит, новым потоком).
    pub fn begin_material(&mut self) {
        // Игравшая или готовившаяся позиция обязана начать поток заново; нетронутая и так стоит в начале.
        if self.preparing || self.played {
            self.back_to_start();
        }
        self.preparing = false;
    }

    fn start_index(&self) -> usize {
        self.window.as_ref().map_or(0, |window| window.start)
    }

    fn end_index(&self) -> usize {
        let total = self.playlist.shots.len();
        self.window.as_ref().map_or(total, |window| window.end.min(total))
    }

    /// Первый кадр камеры не раньше `from` внутри отрезка.
    fn next_of_camera(&self, camera: &CameraId, from: usize) -> Option<usize> {
        self.playlist
            .next_of_camera(camera, from)
            .filter(|&index| index < self.end_index())
    }

    /// Нажать или отпустить паузу. Отпускание отменяет и невыполненные шаги.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if !paused {
            self.steps_left = 0;
        }
    }

    /// Шаг стоп-кадра: подать ещё `frames` кадров и снова встать.
    pub fn add_steps(&mut self, frames: u32) {
        self.paused = true;
        self.steps_left = self.steps_left.saturating_add(frames);
    }

    /// Точный шаг на стоящих часах: пока он не отдан, позиция не стоит. Паузу это не снимает — после кадра позиция
    /// стоит уже на нём. Снимается самим отданным кадром.
    pub fn set_exact_step(&mut self, pending: bool) {
        self.exact_step = pending;
    }

    /// Вторая камера: стоять вместе с основной.
    pub fn set_follows_still(&mut self, stands: bool) {
        self.follows_still = stands;
    }

    /// Просят ли стоять на кадре (не считая конца материала).
    fn wants_still(&self) -> bool {
        !self.exact_step && ((self.paused && self.steps_left == 0) || self.follows_still)
    }

    fn repeat_of(&self, index: usize) -> Option<Position> {
        let shot = self.playlist.shots.get(index)?;
        Some(Position {
            index,
            run: shot.run,
            generation: self.generation,
            take: Take::Repeat,
        })
    }

    /// Что подавать сейчас; `None` — подавать нечего (список пуст или позиция за концом без отданного кадра).
    ///
    /// Конец списка обрабатывается здесь: при повторе начинается следующий виток, иначе последний кадр повторяется.
    pub fn peek(&mut self) -> Option<Position> {
        if self.preparing {
            return (self.next < self.end_index())
                .then(|| self.repeat_of(self.next))
                .flatten();
        }
        if self.wants_still()
            && let Some(last) = self.last
        {
            return self.repeat_of(last);
        }
        if self.next >= self.end_index() {
            match self.at_end {
                EndOfMaterial::Repeat if self.start_index() < self.end_index() => self.rewind(),
                EndOfMaterial::Repeat | EndOfMaterial::HoldLastFrame => {
                    self.holding = true;
                    return self.last.and_then(|last| self.repeat_of(last));
                }
            }
        }
        if self.next >= self.end_index() {
            return None;
        }
        let shot = self.playlist.shots.get(self.next)?;
        Some(Position {
            index: self.next,
            run: shot.run,
            generation: self.generation,
            take: Take::Advance,
        })
    }

    /// Кадры, которые будут поданы следом, чтобы читать их вперёд (на стоп-кадре — один и тот же). Заглядывает и за
    /// конец витка, позицию не двигает.
    pub fn upcoming(&self, count: usize) -> Vec<usize> {
        let (start, end) = (self.start_index(), self.end_index());
        let total = end.saturating_sub(start);
        if self.preparing {
            return if self.next < end {
                vec![self.next; count]
            } else {
                Vec::new()
            };
        }
        if self.wants_still()
            && let Some(last) = self.last
        {
            return vec![last; count];
        }
        let mut limit = match self.at_end {
            EndOfMaterial::Repeat => count.min(total),
            EndOfMaterial::HoldLastFrame => count.min(end.saturating_sub(self.next)),
        };
        if self.paused {
            limit = limit.min(usize::try_from(self.steps_left.max(1)).unwrap_or(usize::MAX));
        }
        let from_start = self.next.saturating_sub(start);
        let mut upcoming: Vec<usize> = (0..limit)
            .map(|offset| start + (from_start + offset) % total.max(1))
            .collect();
        // За последним из них позиция встанет: дальше подаётся он же.
        let stands_after = self.paused || self.at_end == EndOfMaterial::HoldLastFrame;
        if stands_after && let Some(last) = upcoming.last().copied().or(self.last) {
            upcoming.resize(count, last);
        }
        upcoming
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
            match position.take {
                Take::Advance => {
                    self.next = position.index + 1;
                    self.last = Some(position.index);
                    self.repeats = 0;
                    self.steps_left = self.steps_left.saturating_sub(1);
                    self.exact_step = false;
                }
                Take::Repeat => self.repeats += 1,
            }
        }
        self.played = true;
    }

    /// Кадр `position` не прочитался: позиция и номера идут дальше, но повторять стоп-кадром его нечем.
    pub fn skipped(&mut self, position: Position) {
        let shown = self.last;
        self.emitted(position);
        if position.take == Take::Advance {
            self.last = shown;
        }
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
    /// Первый поток и поток после конца — с начала; перенастройка — с текущего места (на стоп-кадре — с него же);
    /// другая камера — с ближайшего следующего её отрезка, а если дальше она не снимала — с первого.
    pub fn would_open(&self, camera: &CameraId) -> Opening {
        if let Some(standing) = self.standing_on(camera) {
            return Opening::At(standing);
        }
        let from = if self.holding || self.next >= self.end_index() {
            self.start_index()
        } else {
            self.next
        };
        self.next_of_camera(camera, from)
            .or_else(|| self.next_of_camera(camera, self.start_index()))
            .map_or(Opening::NoSuchCamera, Opening::At)
    }

    /// Кадр этой камеры, на котором материал сейчас стоит.
    fn standing_on(&self, camera: &CameraId) -> Option<usize> {
        let last = self.last?;
        let stands = self.wants_still() || self.holding;
        (stands && self.playlist.camera_of(last) == Some(camera)).then_some(last)
    }

    /// Движок открыл поток камеры `camera`: переставляет позицию туда, откуда она должна играть.
    pub fn open_camera(&mut self, camera: &CameraId) -> Opening {
        let opening = self.would_open(camera);
        // Стоп-кадр переживает перенастройку той же камеры: позиция не трогается.
        if self.standing_on(camera).is_some() {
            return opening;
        }
        if self.holding || self.next >= self.end_index() {
            self.restart();
        }
        if let Opening::At(index) = opening {
            self.next = index;
        }
        // Кадр другой камеры повторять нельзя: сначала будет подан кадр открытой.
        if self
            .last
            .is_some_and(|last| self.playlist.camera_of(last) != Some(camera))
        {
            self.last = None;
        }
        opening
    }

    /// Кадр, который пойдёт следующим.
    pub fn next_index(&self) -> usize {
        self.next
    }

    /// Поставить позицию на кадр `index` (вторая камера идёт за основной по времени).
    pub fn seek(&mut self, index: usize) {
        let index = index.max(self.start_index());
        if index != self.next {
            self.last = None;
        }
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
        self.lap += 1;
        self.back_to_start();
    }

    /// На начало отрезка новым поколением; номер витка не меняется.
    fn back_to_start(&mut self) {
        self.next = self.start_index();
        self.generation += 1;
        self.holding = false;
        self.last = None;
        self.repeats = 0;
    }
}

#[cfg(test)]
#[path = "director_tests.rs"]
mod tests;
