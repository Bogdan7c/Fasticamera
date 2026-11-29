//! Проигрывание серии: пуск, пауза, шаг, перемотка, петля, темп. Чистая логика без GPU и без времени.
//!
//! Автомат решает только «какой кадр обработать следующим и можно ли продолжать память стадий». Каждый кадр
//! серии обрабатывается честно, по порядку (решение сессии 02: «каждый кадр, медленнее»): кадры ради темпа не
//! пропускаются, иначе временная стадия видела бы не ту последовательность, что увидит продукт.
//!
//! # Память стадий
//! * Следующий кадр по порядку — память продолжается, в том числе через названный пропуск записи: продукт тоже
//!   получает кадры не строго подряд (видоискатель берёт самый свежий), и временная стадия обязана справляться с
//!   дырой сама — по номеру кадра и, с сессии 04, по движению камеры. Пропуск показывается в окне.
//! * Перемотка, шаг назад, переход петли с конца на начало — память сбрасывается (`MemoryReset::Seek`): следующий
//!   кадр не сосед прошлому. Продукт так же сбросит её при смене потока.
//! * Пересчёт текущего кадра на паузе (сменились ручки) — память сбрасывается, и стадии «разбегаются» по
//!   нескольким кадрам перед текущим ([`FrameWork::Rerender`]), чтобы картинка на паузе была как при игре.

/// Играет или стоит.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    /// Стоит на кадре.
    Paused,
    /// Играет.
    Playing,
}

/// Что делать в конце серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopMode {
    /// С конца — на начало (со сбросом памяти).
    Loop,
    /// Остановиться на последнем кадре.
    StopAtEnd,
}

/// Темп: доля скорости съёмки. Быстрее, чем считает GPU, всё равно не будет — каждый кадр обрабатывается.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tempo(f64);

impl Tempo {
    /// Как снято (1×).
    pub const REAL_TIME: Self = Self(1.0);
    /// Темпы на выбор в окне.
    pub const CHOICES: [Self; 4] = [Self(1.0), Self(0.5), Self(0.25), Self(0.1)];

    /// Доля скорости съёмки (0 < доля ≤ 1).
    pub fn fraction(self) -> f64 {
        self.0
    }

    /// Темп из доли; вне (0, 1] — ближайшая граница.
    pub fn from_fraction(fraction: f64) -> Self {
        if fraction.is_finite() && fraction > 0.0 {
            Self(fraction.min(1.0))
        } else {
            Self(Self::CHOICES[Self::CHOICES.len() - 1].0)
        }
    }
}

/// Продолжать ли память стадий на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryContinuity {
    /// Кадр — следующий по порядку: память продолжается.
    Continue,
    /// Кадр не сосед прошлому: память сбросить до него.
    ResetBefore,
}

/// Что движку сделать дальше.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameWork {
    /// Ничего: стоим на обработанном кадре.
    Idle,
    /// Обработать кадр `index`.
    Process {
        /// Номер кадра в серии (среди записанных).
        index: u64,
        /// Память стадий.
        memory: MemoryContinuity,
    },
    /// Пересчитать кадр `index` на паузе: сбросить память, прогнать стадии по кадрам `warmup_from..index`
    /// без показа, затем показать `index`.
    Rerender {
        /// Первый кадр разбега.
        warmup_from: u64,
        /// Кадр, который показать.
        index: u64,
    },
}

/// Команда проигрывания из окна.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackCommand {
    /// Играть.
    Play,
    /// Пауза.
    Pause,
    /// Кадр вперёд (на паузе).
    StepForward,
    /// Кадр назад (на паузе; память сбрасывается).
    StepBackward,
    /// Перейти к кадру.
    Seek(u64),
    /// Петля или остановка в конце.
    SetLoop(LoopMode),
    /// Темп.
    SetTempo(Tempo),
}

/// Автомат проигрывания (см. модуль).
#[derive(Debug, Clone, PartialEq)]
pub struct Playback {
    frame_count: u64,
    /// Последний обработанный кадр (`None` — ещё ни одного).
    shown: Option<u64>,
    /// Кадр, который просили, но ещё не обработали.
    pending: Option<FrameWork>,
    state: PlayState,
    loop_mode: LoopMode,
    tempo: Tempo,
    /// Сколько кадров разбега перед кадром пересчёта на паузе.
    pause_warmup_frames: u64,
}

impl Playback {
    /// Автомат для серии из `frame_count` записанных кадров; стоит на паузе и просит показать кадр 0.
    pub fn new(frame_count: u64, pause_warmup_frames: u64) -> Self {
        Self {
            frame_count,
            shown: None,
            pending: (frame_count > 0).then_some(FrameWork::Process {
                index: 0,
                memory: MemoryContinuity::ResetBefore,
            }),
            state: PlayState::Paused,
            loop_mode: LoopMode::Loop,
            tempo: Tempo::REAL_TIME,
            pause_warmup_frames,
        }
    }

    /// Играет или стоит.
    pub fn state(&self) -> PlayState {
        self.state
    }

    /// Петля.
    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    /// Темп.
    pub fn tempo(&self) -> Tempo {
        self.tempo
    }

    /// Последний обработанный кадр.
    pub fn shown(&self) -> Option<u64> {
        self.shown
    }

    /// Кадров в серии.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Принимает команду окна.
    pub fn command(&mut self, command: PlaybackCommand) {
        match command {
            PlaybackCommand::Play => {
                // На последнем кадре без петли «играть» начинает сначала: иначе кнопка ничего бы не делала.
                if self.loop_mode == LoopMode::StopAtEnd && self.shown == Some(self.last_index()) {
                    self.request(0, MemoryContinuity::ResetBefore);
                }
                self.state = PlayState::Playing;
            }
            PlaybackCommand::Pause => self.state = PlayState::Paused,
            PlaybackCommand::StepForward => {
                self.state = PlayState::Paused;
                if let Some(next) = self.next_in_order() {
                    self.pending = Some(next);
                }
            }
            PlaybackCommand::StepBackward => {
                self.state = PlayState::Paused;
                let current = self.shown.unwrap_or(0);
                if current > 0 {
                    self.pending = Some(self.rerender_of(current - 1));
                }
            }
            PlaybackCommand::Seek(index) => {
                let index = index.min(self.last_index());
                self.pending = Some(match self.state {
                    PlayState::Playing => FrameWork::Process {
                        index,
                        memory: MemoryContinuity::ResetBefore,
                    },
                    PlayState::Paused => self.rerender_of(index),
                });
            }
            PlaybackCommand::SetLoop(mode) => self.loop_mode = mode,
            PlaybackCommand::SetTempo(tempo) => self.tempo = tempo,
        }
    }

    /// Ручки сменились: на паузе текущий кадр пересчитывается с разбегом; при игре новые ручки идут со
    /// следующего кадра, пересчитывать нечего. Ни один кадр ещё не показан (первый кадр сорвался) — снова
    /// просится первый кадр.
    pub fn settings_changed(&mut self) {
        if self.state != PlayState::Paused || self.pending.is_some() {
            return;
        }
        match self.shown {
            Some(current) => self.pending = Some(self.rerender_of(current)),
            None if self.frame_count > 0 => self.request(0, MemoryContinuity::ResetBefore),
            None => {}
        }
    }

    /// Что сделать дальше. Звать, когда движок свободен; итог надо подтвердить [`Self::done`].
    pub fn next_work(&self) -> FrameWork {
        if let Some(work) = self.pending {
            return work;
        }
        match self.state {
            PlayState::Paused => FrameWork::Idle,
            PlayState::Playing => self.next_in_order().unwrap_or(FrameWork::Idle),
        }
    }

    /// Движок обработал работу `work` (её вернул [`Self::next_work`]).
    pub fn done(&mut self, work: FrameWork) {
        if self.pending == Some(work) {
            self.pending = None;
        }
        match work {
            FrameWork::Idle => {}
            FrameWork::Process { index, .. } | FrameWork::Rerender { index, .. } => self.shown = Some(index),
        }
        if self.state == PlayState::Playing
            && self.loop_mode == LoopMode::StopAtEnd
            && self.shown == Some(self.last_index())
        {
            self.state = PlayState::Paused;
        }
    }

    /// Движок не смог обработать работу `work`: показанный кадр остаётся прежним, просьба снимается, игра
    /// встаёт (повторять тот же сбой на каждом кадре бессмысленно).
    pub fn abandon(&mut self, work: FrameWork) {
        if self.pending == Some(work) {
            self.pending = None;
        }
        self.state = PlayState::Paused;
    }

    /// Следующий кадр по порядку при игре или шаге: сосед — память продолжается; переход петли — сброс.
    fn next_in_order(&self) -> Option<FrameWork> {
        if self.frame_count == 0 {
            return None;
        }
        match self.shown {
            None => Some(FrameWork::Process {
                index: 0,
                memory: MemoryContinuity::ResetBefore,
            }),
            Some(current) if current + 1 < self.frame_count => Some(FrameWork::Process {
                index: current + 1,
                memory: MemoryContinuity::Continue,
            }),
            Some(_) => match self.loop_mode {
                LoopMode::Loop => Some(FrameWork::Process {
                    index: 0,
                    memory: MemoryContinuity::ResetBefore,
                }),
                LoopMode::StopAtEnd => None,
            },
        }
    }

    fn rerender_of(&self, index: u64) -> FrameWork {
        FrameWork::Rerender {
            warmup_from: index.saturating_sub(self.pause_warmup_frames),
            index,
        }
    }

    fn request(&mut self, index: u64, memory: MemoryContinuity) {
        self.pending = Some(FrameWork::Process { index, memory });
    }

    fn last_index(&self) -> u64 {
        self.frame_count.saturating_sub(1)
    }
}

#[cfg(test)]
#[path = "playback_tests.rs"]
mod tests;
