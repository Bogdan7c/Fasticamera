//! Долгая память стабилизатора ([`StabilizerLongMemory`]) и её плоская запись числами ([`LongMemoryWords`]).
//!
//! # Зачем
//! Журнал хранит всего пару секунд до записи, а часть памяти стабилизатора живёт сколь угодно долго: смещение
//! ограничителя после упора в край не затухает само, автозум и оценка вертикали сглаживаются секундами.
//! Повтор на ПК, начатый с середины, без этой памяти разойдётся с телефоном (решение FR31).
//!
//! # Что считается долгой памятью
//! Всё, что стабилизатор переносит между кадрами и что **не восстанавливается** повтором тех же вызовов за
//! время коротких окон: смещения ограничителя, автозум, вертикаль и включение горизонта, модель OIS,
//! ориентация ролика, накопленная поза планировщика и метки времени прошлых кадров. Короткая память —
//! очередь `look-ahead`, прошлые позы окна фильтра (`0.6 с`) и лента гироскопа — сюда не входит: повтор
//! наполняет её сам, подавая те же кадры и отсчёты.
//!
//! Конфигурация (`stab_config`), поле обработки (`set_active_source_rect`), центр кадрирования и ключ потока
//! — входы, а не память: их повтор получает из журнала отдельно.
//!
//! # Раскладка слов (версия [`LONG_MEMORY_LAYOUT_VERSION`])
//! Всего [`LONG_MEMORY_WORDS`] слов `f64`; `NaN` и `∞` не бывают. «Отсутствует» — бит в слове признаков `0`,
//! а слова значения при этом равны `0.0`.
//!
//! | слова | содержимое |
//! |---|---|
//! | `0` | признаки (см. ниже) |
//! | `1`, `2` | опорное время `time_base_ns` (старшая и младшая половины `i64`, обе точные в `f64`): наибольшая из имеющихся меток времени |
//! | `3`, `4`, `5` | ограничитель: смещение сдвига `x`, `y`, смещение крена, радианы |
//! | `6..=9` | ограничитель: поза прошлого кадра `w, x, y, z` (бит `LIMITER_LAST_FRAME`) |
//! | `10` | ограничитель: время прошлого кадра (тот же бит) |
//! | `11` | автозум |
//! | `12` | автозум: время прошлого кадра (бит `AUTO_ZOOM_TIME`) |
//! | `13..=15` | вертикаль «вверх» в осях устройства (бит `WORLD_UP`) |
//! | `16` | горизонт: время прошлого обновления (бит `HORIZON_TIME`) |
//! | `17` | горизонт: время последнего принятого показания гравитации (бит `GRAVITY_TIME`) |
//! | `18` | включение горизонта: момент начала (есть только при коде состояния `2`) |
//! | `19`, `20` | OIS: смещение линзы `x`, `y` |
//! | `21` | OIS: время прошлого кадра (бит `OIS_TIME`) |
//! | `22` | ориентация: «развёрнутый» угол цели, радианы |
//! | `23` | ориентация: угол начала переезда, радианы (бит `TRANSITION`) |
//! | `24` | ориентация: время начала переезда (тот же бит) |
//! | `25` | ориентация: время последнего выданного кадра (бит `ORIENTATION_FRAME_TIME`) |
//! | `26` | время центра прошлого поданного кадра, нс, как есть (бит `FRAME_CENTER`) |
//! | `27..=30` | планировщик: накопленная поза корпуса `w, x, y, z` (всегда есть) |
//! | `31` | планировщик: время прошлого кадра (бит `PLANNER_TIME`) |
//!
//! Слово признаков `0` — целое число из битов: `0..=9` — «значение есть» у перечисленных выше опциональных
//! полей (порядок констант `FLAG_*` в коде), `10–11` — состояние включения горизонта (`0` нет кадров,
//! `1` без вертикали, `2` включается, `3` включён), `12–13` — четверть оборота ориентации ролика
//! (`0/90/180/270°`), `14` — ориентация заморожена на запись. Остальные биты обязаны быть нулевыми.
//!
//! Все метки времени (кроме слова `26`) записаны как разность `время − time_base_ns`, поэтому точны при любом
//! времени с загрузки: разность в `f64` точна, пока меньше `2^53` нс (104 суток), а метки одной памяти лежат
//! в пределах секунд.

use crate::bounds::AutoZoomMemory;
use crate::bounds_limiter::BoundsLimiterMemory;
#[cfg(feature = "replay")]
use crate::bounds_limiter::LimiterLastFrame;
use crate::config::VideoOrientationHint;
use crate::horizon::{HorizonEngagementMemory, HorizonTrackerMemory};
use crate::ois::OisMemory;
#[cfg(feature = "replay")]
use crate::orientation::UpTransitionMemory;
use crate::orientation::{OrientationLockMemory, OrientationMemory};
#[cfg(feature = "replay")]
use crate::rotation::UnitQuat;
use crate::trajectory::PlannerMemory;

/// Версия раскладки слов долгой памяти. Растёт при любом изменении состава или порядка слов.
pub const LONG_MEMORY_LAYOUT_VERSION: u32 = 1;

/// Число слов долгой памяти.
pub const LONG_MEMORY_WORDS: usize = 32;

/// Версия алгоритма стабилизатора, которую журнал пишет в `stab_config`.
///
/// **Правило:** увеличивать при любом изменении поведения стабилизатора — всего, что может изменить числа
/// на выходе при тех же входах (формулы, константы, порядок отступления ограничителя, окно фильтра,
/// умолчания конфигурации). Повтор на ПК сверяет эту версию с записанной и не обещает совпадения на разных
/// версиях. Изменения, не меняющие чисел (рефакторинг, диагностика, новые факты), версию не трогают.
pub const ALGORITHM_VERSION: u32 = 1;

/// Допуск отклонения длины кватерниона от единицы при чтении слов.
#[cfg(feature = "replay")]
const UNIT_QUATERNION_TOLERANCE: f64 = 1e-9;

/// Долгая память стабилизатора: снимок состояния, которое живёт дольше коротких окон фильтра.
///
/// Снимается [`crate::VideoStabilizer::long_memory`]; в числа переводится [`Self::to_words`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizerLongMemory {
    /// Ограничитель границ сенсора: смещения и поза прошлого кадра.
    pub limiter: BoundsLimiterMemory,
    /// Страховочный автозум.
    pub auto_zoom: AutoZoomMemory,
    /// Оценка вертикали по гравитации.
    pub horizon: HorizonTrackerMemory,
    /// Плавное включение удержания горизонта.
    pub horizon_engagement: HorizonEngagementMemory,
    /// Модель оптостаба.
    pub ois: OisMemory,
    /// Живая ориентация ролика.
    pub orientation: OrientationMemory,
    /// Накопленная поза планировщика и время прошлого кадра.
    pub planner: PlannerMemory,
    /// Время центра прошлого поданного кадра, нс (как есть, нецелое).
    pub last_frame_center_ns: Option<f64>,
}

/// Долгая память числами: фиксированный массив и версия раскладки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LongMemoryWords {
    /// Версия раскладки ([`LONG_MEMORY_LAYOUT_VERSION`]).
    pub layout_version: u32,
    /// Слова памяти; раскладка — в описании модуля.
    pub words: [f64; LONG_MEMORY_WORDS],
}

/// Почему слова нельзя прочитать как долгую память.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum LongMemoryError {
    /// Раскладка записана другой версией кода.
    #[error("версия раскладки долгой памяти {found} не поддерживается (эта сборка читает {supported})")]
    UnsupportedLayoutVersion {
        /// Версия в записи.
        found: u32,
        /// Версия, которую читает эта сборка.
        supported: u32,
    },
    /// Слов не столько, сколько в раскладке.
    #[error("слов долгой памяти {found}, раскладка требует {expected}")]
    WrongWordCount {
        /// Слов в записи.
        found: usize,
        /// Слов в раскладке.
        expected: usize,
    },
    /// В записи нечисловое слово.
    #[error("слово {index} долгой памяти не число (NaN или бесконечность)")]
    NonFiniteWord {
        /// Номер слова.
        index: usize,
    },
    /// Слово признаков не целое, отрицательное или содержит неизвестные биты.
    #[error("слово признаков долгой памяти недопустимо: {value}")]
    InvalidFlags {
        /// Значение слова.
        value: f64,
    },
    /// Слово метки времени не целое или не укладывается в `i64`.
    #[error("слово {index} долгой памяти не годится как метка времени")]
    InvalidTimeWord {
        /// Номер слова.
        index: usize,
    },
    /// Слово отсутствующего значения не равно нулю.
    #[error("слово {index} долгой памяти описывает отсутствующее значение, но не равно нулю")]
    NonZeroAbsentWord {
        /// Номер слова.
        index: usize,
    },
    /// Слова позы не образуют единичный кватернион.
    #[error("слова {index}..{end} долгой памяти — не единичный кватернион", end = .index + 4)]
    NotUnitQuaternion {
        /// Номер первого слова позы.
        index: usize,
    },
}

impl StabilizerLongMemory {
    /// Кодирует память в плоский массив чисел (раскладка — в описании модуля).
    ///
    /// Внутреннее состояние стабилизатора всегда конечно (отсчёты гироскопа и гравитации проверяются на входе),
    /// поэтому `NaN`/`∞` сюда не попадают; на случай ошибки нечисловое слово записывается нулём, чтобы
    /// кодирование для журнала не могло уронить стабилизатор.
    #[must_use]
    pub fn to_words(&self) -> LongMemoryWords {
        let limiter_last = self.limiter.last_frame;
        let (engagement_code, engagement_start_ns) = match self.horizon_engagement {
            HorizonEngagementMemory::NoFramesYet => (0, None),
            HorizonEngagementMemory::WithoutReference => (1, None),
            HorizonEngagementMemory::Engaging { start_ns } => (2, Some(start_ns)),
            HorizonEngagementMemory::Engaged => (3, None),
        };
        let transition = self.orientation.transition;

        // Опорное время — наибольшая из имеющихся меток: остальные записываются разностью от неё.
        let time_base_ns = [
            limiter_last.map(|last| last.time_ns),
            self.auto_zoom.last_time_ns,
            self.horizon.last_time_ns,
            self.horizon.last_gravity_sample_ns,
            engagement_start_ns,
            self.ois.last_time_ns,
            transition.map(|transition| transition.start_ns),
            self.orientation.last_frame_ns,
            self.planner.last_time_ns,
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(0);

        let mut flags = 0_u32;
        let mut set_flag = |bit: u32, present: bool| flags |= u32::from(present) * bit;
        set_flag(FLAG_LIMITER_LAST_FRAME, limiter_last.is_some());
        set_flag(FLAG_AUTO_ZOOM_TIME, self.auto_zoom.last_time_ns.is_some());
        set_flag(FLAG_WORLD_UP, self.horizon.world_up_in_device.is_some());
        set_flag(FLAG_HORIZON_TIME, self.horizon.last_time_ns.is_some());
        set_flag(FLAG_GRAVITY_TIME, self.horizon.last_gravity_sample_ns.is_some());
        set_flag(FLAG_OIS_TIME, self.ois.last_time_ns.is_some());
        set_flag(FLAG_TRANSITION, transition.is_some());
        set_flag(FLAG_ORIENTATION_FRAME_TIME, self.orientation.last_frame_ns.is_some());
        set_flag(FLAG_FRAME_CENTER, self.last_frame_center_ns.is_some());
        set_flag(FLAG_PLANNER_TIME, self.planner.last_time_ns.is_some());
        flags |= engagement_code << ENGAGEMENT_SHIFT;
        flags |= quarter_code_of(self.orientation.target) << QUARTER_SHIFT;
        flags |= u32::from(self.orientation.lock == OrientationLockMemory::FrozenForRecording) * FLAG_FROZEN;

        let mut encoder = Encoder::new(time_base_ns);
        encoder.value(f64::from(flags));
        encoder.time_base(time_base_ns);
        encoder.values(&[
            self.limiter.swing_offset_rad[0],
            self.limiter.swing_offset_rad[1],
            self.limiter.roll_offset_rad,
        ]);
        encoder.values(&limiter_last.map_or([0.0; 4], |last| last.virtual_pose_wxyz));
        encoder.time(limiter_last.map(|last| last.time_ns));
        encoder.value(self.auto_zoom.current_zoom);
        encoder.time(self.auto_zoom.last_time_ns);
        encoder.values(&self.horizon.world_up_in_device.unwrap_or([0.0; 3]));
        encoder.time(self.horizon.last_time_ns);
        encoder.time(self.horizon.last_gravity_sample_ns);
        encoder.time(engagement_start_ns);
        encoder.values(&self.ois.estimated_lens_offset_rad);
        encoder.time(self.ois.last_time_ns);
        encoder.value(self.orientation.target_rad);
        encoder.value(transition.map_or(0.0, |transition| transition.from_rad));
        encoder.time(transition.map(|transition| transition.start_ns));
        encoder.time(self.orientation.last_frame_ns);
        encoder.value(self.last_frame_center_ns.unwrap_or(0.0));
        encoder.values(&self.planner.current_pose.components());
        encoder.time(self.planner.last_time_ns);
        encoder.finish()
    }
}

#[cfg(feature = "replay")]
impl StabilizerLongMemory {
    /// Читает память из слов, записанных [`Self::to_words`]. Только для повтора на ПК.
    ///
    /// Отвергает чужую версию раскладки, неверное число слов, нечисловые слова, неизвестные биты признаков,
    /// метки времени не из целых чисел, ненулевые слова отсутствующих значений и неединичные позы: память из
    /// журнала — внешний вход, молча «чинить» её нельзя.
    pub fn from_words(layout_version: u32, words: &[f64]) -> Result<Self, LongMemoryError> {
        if layout_version != LONG_MEMORY_LAYOUT_VERSION {
            return Err(LongMemoryError::UnsupportedLayoutVersion {
                found: layout_version,
                supported: LONG_MEMORY_LAYOUT_VERSION,
            });
        }
        let words: &[f64; LONG_MEMORY_WORDS] = words.try_into().map_err(|_| LongMemoryError::WrongWordCount {
            found: words.len(),
            expected: LONG_MEMORY_WORDS,
        })?;
        if let Some(index) = words.iter().position(|word| !word.is_finite()) {
            return Err(LongMemoryError::NonFiniteWord { index });
        }
        let mut decoder = Decoder::new(words)?;
        let flags = decoder.flags;
        let has = |bit: u32| flags & bit != 0;

        let swing_offset_rad = [decoder.value(), decoder.value()];
        let roll_offset_rad = decoder.value();
        let limiter_pose = decoder.quaternion(has(FLAG_LIMITER_LAST_FRAME))?;
        let limiter_time = decoder.time(has(FLAG_LIMITER_LAST_FRAME))?;
        let limiter = BoundsLimiterMemory {
            swing_offset_rad,
            roll_offset_rad,
            last_frame: limiter_pose
                .zip(limiter_time)
                .map(|(virtual_pose_wxyz, time_ns)| LimiterLastFrame {
                    virtual_pose_wxyz,
                    time_ns,
                }),
        };
        let auto_zoom = AutoZoomMemory {
            current_zoom: decoder.value(),
            last_time_ns: decoder.time(has(FLAG_AUTO_ZOOM_TIME))?,
        };
        let horizon = HorizonTrackerMemory {
            world_up_in_device: decoder.vector(has(FLAG_WORLD_UP))?,
            last_time_ns: decoder.time(has(FLAG_HORIZON_TIME))?,
            last_gravity_sample_ns: decoder.time(has(FLAG_GRAVITY_TIME))?,
        };
        let engagement_code = (flags >> ENGAGEMENT_SHIFT) & TWO_BIT_MASK;
        let engagement_start_ns = decoder.time(engagement_code == 2)?;
        let horizon_engagement = match (engagement_code, engagement_start_ns) {
            (0, _) => HorizonEngagementMemory::NoFramesYet,
            (1, _) => HorizonEngagementMemory::WithoutReference,
            (2, Some(start_ns)) => HorizonEngagementMemory::Engaging { start_ns },
            _ => HorizonEngagementMemory::Engaged,
        };
        let ois = OisMemory {
            estimated_lens_offset_rad: [decoder.value(), decoder.value()],
            last_time_ns: decoder.time(has(FLAG_OIS_TIME))?,
        };
        let target_rad = decoder.value();
        let transition_from_rad = decoder.value();
        let transition_start_ns = decoder.time(has(FLAG_TRANSITION))?;
        let orientation = OrientationMemory {
            target: quarter_of_code((flags >> QUARTER_SHIFT) & TWO_BIT_MASK),
            target_rad,
            transition: transition_start_ns.map(|start_ns| UpTransitionMemory {
                from_rad: transition_from_rad,
                start_ns,
            }),
            lock: if has(FLAG_FROZEN) {
                OrientationLockMemory::FrozenForRecording
            } else {
                OrientationLockMemory::Live
            },
            last_frame_ns: decoder.time(has(FLAG_ORIENTATION_FRAME_TIME))?,
        };
        let last_frame_center_ns = decoder.optional_value(has(FLAG_FRAME_CENTER))?;
        let planner = PlannerMemory {
            current_pose: UnitQuat::from_wxyz(decoder.quaternion(true)?.unwrap_or([1.0, 0.0, 0.0, 0.0])),
            last_time_ns: decoder.time(has(FLAG_PLANNER_TIME))?,
        };
        Ok(Self {
            limiter,
            auto_zoom,
            horizon,
            horizon_engagement,
            ois,
            orientation,
            planner,
            last_frame_center_ns,
        })
    }
}

// Биты слова признаков (слово `0`).
const FLAG_LIMITER_LAST_FRAME: u32 = 1 << 0;
const FLAG_AUTO_ZOOM_TIME: u32 = 1 << 1;
const FLAG_WORLD_UP: u32 = 1 << 2;
const FLAG_HORIZON_TIME: u32 = 1 << 3;
const FLAG_GRAVITY_TIME: u32 = 1 << 4;
const FLAG_OIS_TIME: u32 = 1 << 5;
const FLAG_TRANSITION: u32 = 1 << 6;
const FLAG_ORIENTATION_FRAME_TIME: u32 = 1 << 7;
const FLAG_FRAME_CENTER: u32 = 1 << 8;
const FLAG_PLANNER_TIME: u32 = 1 << 9;
/// Сдвиг двухбитного кода состояния включения горизонта.
const ENGAGEMENT_SHIFT: u32 = 10;
/// Сдвиг двухбитного кода четверти оборота ориентации.
const QUARTER_SHIFT: u32 = 12;
const FLAG_FROZEN: u32 = 1 << 14;
/// Маска двухбитного кода.
#[cfg(feature = "replay")]
const TWO_BIT_MASK: u32 = 0b11;
/// Все используемые биты слова признаков.
#[cfg(feature = "replay")]
const ALL_FLAG_BITS: u32 = (1 << 15) - 1;

/// Номер четверти оборота (`0/90/180/270°`) для слова признаков.
const fn quarter_code_of(orientation: VideoOrientationHint) -> u32 {
    match orientation {
        VideoOrientationHint::Landscape0 => 0,
        VideoOrientationHint::Portrait90 => 1,
        VideoOrientationHint::ReverseLandscape180 => 2,
        VideoOrientationHint::ReversePortrait270 => 3,
    }
}

/// Четверть оборота по двухбитному коду из слова признаков.
#[cfg(feature = "replay")]
const fn quarter_of_code(code: u32) -> VideoOrientationHint {
    match code {
        0 => VideoOrientationHint::Landscape0,
        1 => VideoOrientationHint::Portrait90,
        2 => VideoOrientationHint::ReverseLandscape180,
        _ => VideoOrientationHint::ReversePortrait270,
    }
}

/// Последовательная запись слов в фиксированный массив.
struct Encoder {
    words: [f64; LONG_MEMORY_WORDS],
    next: usize,
    time_base_ns: i64,
}

impl Encoder {
    fn new(time_base_ns: i64) -> Self {
        Self {
            words: [0.0; LONG_MEMORY_WORDS],
            next: 0,
            time_base_ns,
        }
    }

    fn value(&mut self, value: f64) {
        // Кодирование — служебная работа журнала и не должна ронять стабилизатор (даже в отладочной сборке),
        // поэтому нечисловое значение, которого в состоянии быть не может, записывается нулём.
        self.words[self.next] = if value.is_finite() { value } else { 0.0 };
        self.next += 1;
    }

    fn values(&mut self, values: &[f64]) {
        for &value in values {
            self.value(value);
        }
    }

    /// Опорное время двумя точными половинами `i64`.
    fn time_base(&mut self, time_base_ns: i64) {
        self.value((time_base_ns >> 32) as f64);
        self.value((time_base_ns & 0xFFFF_FFFF) as f64);
    }

    /// Метка времени разностью от опорного времени; отсутствующая — нулём.
    fn time(&mut self, time_ns: Option<i64>) {
        let delta_ns = time_ns.map_or(0, |time_ns| time_ns.saturating_sub(self.time_base_ns));
        self.value(delta_ns as f64);
    }

    fn finish(self) -> LongMemoryWords {
        debug_assert_eq!(
            self.next, LONG_MEMORY_WORDS,
            "раскладка долгой памяти заполнена не целиком"
        );
        LongMemoryWords {
            layout_version: LONG_MEMORY_LAYOUT_VERSION,
            words: self.words,
        }
    }
}

/// Последовательное чтение слов из проверенного массива.
#[cfg(feature = "replay")]
struct Decoder<'a> {
    words: &'a [f64; LONG_MEMORY_WORDS],
    next: usize,
    flags: u32,
    time_base_ns: i64,
}

#[cfg(feature = "replay")]
impl<'a> Decoder<'a> {
    /// Читает слово признаков и опорное время, остальное оставляет читать по порядку.
    fn new(words: &'a [f64; LONG_MEMORY_WORDS]) -> Result<Self, LongMemoryError> {
        let flag_word = words[0];
        let flags = flag_word as u32;
        if flag_word < 0.0 || flag_word.fract() != 0.0 || f64::from(flags) != flag_word || flags & !ALL_FLAG_BITS != 0 {
            return Err(LongMemoryError::InvalidFlags { value: flag_word });
        }
        let (high, low) = (words[1], words[2]);
        let is_half = |word: f64, min: f64, max: f64| word.fract() == 0.0 && word >= min && word <= max;
        if !is_half(high, -2_147_483_648.0, 2_147_483_647.0) {
            return Err(LongMemoryError::InvalidTimeWord { index: 1 });
        }
        if !is_half(low, 0.0, 4_294_967_295.0) {
            return Err(LongMemoryError::InvalidTimeWord { index: 2 });
        }
        Ok(Self {
            words,
            next: 3,
            flags,
            time_base_ns: ((high as i64) << 32) | (low as i64),
        })
    }

    fn take(&mut self) -> (usize, f64) {
        let index = self.next;
        self.next += 1;
        (index, self.words[index])
    }

    fn value(&mut self) -> f64 {
        self.take().1
    }

    /// Значение, которого может не быть: при `present == false` слово обязано быть нулём.
    fn optional_value(&mut self, present: bool) -> Result<Option<f64>, LongMemoryError> {
        let (index, word) = self.take();
        match (present, word == 0.0) {
            (true, _) => Ok(Some(word)),
            (false, true) => Ok(None),
            (false, false) => Err(LongMemoryError::NonZeroAbsentWord { index }),
        }
    }

    fn time(&mut self, present: bool) -> Result<Option<i64>, LongMemoryError> {
        let (index, word) = self.take();
        if !present {
            return if word == 0.0 {
                Ok(None)
            } else {
                Err(LongMemoryError::NonZeroAbsentWord { index })
            };
        }
        // Разность — целое число нс, помещающееся в `i64` с запасом.
        if word.fract() != 0.0 || word.abs() >= 4.0e18 {
            return Err(LongMemoryError::InvalidTimeWord { index });
        }
        self.time_base_ns
            .checked_add(word as i64)
            .map(Some)
            .ok_or(LongMemoryError::InvalidTimeWord { index })
    }

    fn vector(&mut self, present: bool) -> Result<Option<[f64; 3]>, LongMemoryError> {
        let first = self.next;
        let components = [self.value(), self.value(), self.value()];
        if present {
            Ok(Some(components))
        } else if components.iter().all(|component| *component == 0.0) {
            Ok(None)
        } else {
            Err(LongMemoryError::NonZeroAbsentWord { index: first })
        }
    }

    fn quaternion(&mut self, present: bool) -> Result<Option<[f64; 4]>, LongMemoryError> {
        let first = self.next;
        let components = [self.value(), self.value(), self.value(), self.value()];
        if !present {
            return if components.iter().all(|component| *component == 0.0) {
                Ok(None)
            } else {
                Err(LongMemoryError::NonZeroAbsentWord { index: first })
            };
        }
        let norm = components
            .iter()
            .map(|component| component * component)
            .sum::<f64>()
            .sqrt();
        if (norm - 1.0).abs() > UNIT_QUATERNION_TOLERANCE {
            return Err(LongMemoryError::NotUnitQuaternion { index: first });
        }
        Ok(Some(components))
    }
}
