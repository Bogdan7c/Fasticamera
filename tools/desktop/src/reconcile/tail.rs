//! Хвост сцены: записи последних кадров, которых у другой стороны не могло быть. Чистые функции. Это не
//! расхождение и не пробел. Обе стороны правила строгие: берутся только из порядка записей и числа обработанных
//! кадров, а потолок глубины — «взгляд вперёд» стабилизатора (`stab_frame.look_ahead`) плюс кольцо слотов видеокарты
//! (число разных `video_step.slot`), в ОБРАБОТАННЫХ кадрах (потерянные номера не в счёт).
//!
//! * **Есть у телефона, нет у порта** (`video_step`, `answers_taken`). Шаг кадра ждёт «взгляда вперёд», ответ слота
//!   учитывается на более позднем шаге, перегруженный телефон ещё и отстаёт; камера телефона после конца сцены шла
//!   дальше, у прогона кадров больше нет. Признак: запись отдана ПОСЛЕ `camera_frame` кадра, которого в сцене нет,
//!   телефон после её кадра обработал не больше глубины, и порт до этого шага сам не дошёл (дыра в середине его
//!   прогона остаётся расхождением).
//! * **Шаг телефона начат, а записи `video_step` нет** (`stab_frame`, `ae_frame`, `white_frame`, `zoom_plan`).
//!   Журнал сцены закрылся посреди шага последнего кадра: камера телефона дала ему «взгляд вперёд» за концом сцены.
//!   Признак: запись отдана после `camera_frame` кадра за концом сцены, порт до кадра не дошёл, и дойти не мог —
//!   кадры «взгляда вперёд» этого кадра лежат за концом сцены.
//! * **Ответы, взятые на кадре, до которого порт не дошёл.** Порядок их сбора за концом прогона порту повторить не по
//!   чему, а от него зависит вердикт замера (`ae_metering.verdict`). Внутри сцены порядок повторяется по записи.
//! * **Есть у порта, нет у телефона** (записи с ключом кадра). Журнал сцены телефона закрылся раньше, чем он дошёл
//!   до кадра. Признак: у телефона нет записей этого вида ни на этом кадре, ни позже (дыра в середине расходится);
//!   после кадра он обработал не больше глубины, и порт ушёл за последнюю такую запись телефона не дальше глубины.

use std::collections::{BTreeSet, HashMap};

use super::journal::SideLog;
use super::systems::ANSWERS_TAKEN;

/// Вид записи шага.
pub(super) const VIDEO_STEP: &str = "video_step";

/// Записи, которые шаг кадра пишет до своего `video_step`.
pub(super) const STEP_KINDS: [&str; 4] = ["stab_frame", "ae_frame", "white_frame", "zoom_plan"];

/// Из чего выводится хвост.
pub(super) struct TailInput<'data> {
    /// Метки всех кадров сцены по порядку.
    pub(super) scene_ns: &'data [i64],
    pub(super) phone: &'data SideLog,
    pub(super) port: &'data SideLog,
    /// Номера кадров сцены, которые порт обработал.
    pub(super) port_stepped: &'data BTreeSet<usize>,
}

/// Кадры, записи темпа которых порт не мог получить.
#[derive(Debug, Default)]
pub(super) struct Tail {
    steps: BTreeSet<usize>,
    answers: BTreeSet<usize>,
    /// Кадры, чьи ответы телефон забрал на кадре, до которого порт не дошёл.
    answered_beyond: BTreeSet<usize>,
    /// Вид из [`STEP_KINDS`] и кадр.
    step_records: BTreeSet<(&'static str, usize)>,
    /// Где кончился журнал телефона.
    phone_end: PhoneEnd,
}

impl Tail {
    /// Выводит хвост из журналов.
    pub(super) fn of(input: &TailInput<'_>) -> Self {
        let numbers: HashMap<i64, usize> = input.scene_ns.iter().copied().zip(0..).collect();
        let look_ahead = look_ahead_frames(input.phone, &numbers)
            .or_else(|| look_ahead_frames_of_any(input.port))
            .unwrap_or(0);
        let phone_end = PhoneEnd::of(input, &numbers, look_ahead + ring_slots(input.phone));
        let (mut steps, mut answers) = (BTreeSet::new(), BTreeSet::new());
        let mut step_records = BTreeSet::new();
        // Без кадра за концом сцены телефону нечего было «дожидаться»: записей только у него конец не объясняет.
        let scene_end = input.scene_ns.last().copied();
        let answered_beyond = answered_beyond_port(input, &numbers);
        let scene_over = scene_end.and_then(|last_ns| first_order_after(input.phone, last_ns));
        let (Some(last_ns), Some(scene_over)) = (scene_end, scene_over) else {
            return Self {
                steps,
                answers,
                answered_beyond,
                step_records,
                phone_end,
            };
        };
        let reached = input.port_stepped.last().copied();
        let beyond_port = |frame: usize| reached.is_none_or(|reached| frame > reached);
        // Кадры «взгляда вперёд» лежат за концом сцены: порту этот шаг взять неоткуда.
        let lacks_look_ahead = |frame: usize| frame + look_ahead >= input.scene_ns.len();
        for record in input.phone.records.iter().filter(|record| record.order > scene_over) {
            let Some(&frame) = record.sensor_ns.and_then(|ns| numbers.get(&ns)) else {
                continue;
            };
            if !phone_end.near(frame) {
                continue;
            }
            match record.kind.as_str() {
                VIDEO_STEP if beyond_port(frame) => {
                    steps.insert(frame);
                }
                ANSWERS_TAKEN => {
                    // Порт не дошёл и до шага, на котором телефон этот ответ учёл.
                    let taken_ns = record.body["taken_on"]["sensor_ns"].as_i64();
                    let taker_missing = taken_ns.is_some_and(|ns| match numbers.get(&ns) {
                        Some(&taker) => beyond_port(taker),
                        None => ns > last_ns,
                    });
                    if taker_missing {
                        answers.insert(frame);
                    }
                }
                kind => {
                    if let Some(&step_kind) = STEP_KINDS.iter().find(|one| **one == kind)
                        && beyond_port(frame)
                        && lacks_look_ahead(frame)
                    {
                        step_records.insert((step_kind, frame));
                    }
                }
            }
        }
        Self {
            steps,
            answers,
            answered_beyond,
            step_records,
            phone_end,
        }
    }

    /// Забрал ли телефон ответы кадра `frame` там, куда порт не дошёл.
    pub(super) fn answered_beyond(&self, frame: usize) -> bool {
        self.answered_beyond.contains(&frame)
    }

    /// Входит ли отсутствие у ТЕЛЕФОНА записи вида `kind` на кадре `frame` в хвост его журнала.
    pub(super) fn excuses_port(&self, kind: &str, frame: usize) -> bool {
        self.phone_end.excuses(kind, frame)
    }

    /// Входит ли отсутствие у порта записи вида `kind` на кадре `frame` в хвост.
    pub(super) fn excuses(&self, kind: &str, frame: usize) -> bool {
        match kind {
            VIDEO_STEP => self.steps.contains(&frame),
            ANSWERS_TAKEN => self.answers.contains(&frame),
            _ => self
                .step_records
                .iter()
                .any(|&(one, number)| one == kind && number == frame),
        }
    }
}

/// Кадры, ответы которых телефон забрал позже последнего шага порта.
fn answered_beyond_port(input: &TailInput<'_>, numbers: &HashMap<i64, usize>) -> BTreeSet<usize> {
    let (Some(&reached), Some(&last_ns)) = (input.port_stepped.last(), input.scene_ns.last()) else {
        return BTreeSet::new();
    };
    input
        .phone
        .records
        .iter()
        .filter(|record| record.kind == ANSWERS_TAKEN)
        .filter(|record| {
            record.body["taken_on"]["sensor_ns"]
                .as_i64()
                .is_some_and(|taken| numbers.get(&taken).map_or(taken > last_ns, |&taker| taker > reached))
        })
        .filter_map(|record| record.sensor_ns.and_then(|ns| numbers.get(&ns).copied()))
        .collect()
}

/// Место в порядке записей телефона, с которого камера отдала кадр позже `last_ns`.
fn first_order_after(log: &SideLog, last_ns: i64) -> Option<u64> {
    log.records
        .iter()
        .find(|record| record.kind == "camera_frame" && record.sensor_ns.is_some_and(|ns| ns > last_ns))
        .map(|record| record.order)
}

/// Где кончился журнал телефона: докуда он дошёл по каждому виду записей.
#[derive(Debug, Default)]
struct PhoneEnd {
    /// Последний кадр сцены, на котором есть запись вида.
    last_of_kind: HashMap<String, usize>,
    phone_stepped: BTreeSet<usize>,
    port_stepped: BTreeSet<usize>,
    /// Потолок хвоста в обработанных кадрах.
    depth: usize,
}

impl PhoneEnd {
    fn of(input: &TailInput<'_>, numbers: &HashMap<i64, usize>, depth: usize) -> Self {
        let mut end = Self {
            port_stepped: input.port_stepped.clone(),
            depth,
            ..Self::default()
        };
        for record in &input.phone.records {
            let Some(&frame) = record.sensor_ns.and_then(|ns| numbers.get(&ns)) else {
                continue;
            };
            if record.kind == VIDEO_STEP {
                end.phone_stepped.insert(frame);
            }
            let last = end.last_of_kind.entry(record.kind.clone()).or_insert(frame);
            *last = (*last).max(frame);
        }
        end
    }

    /// Телефон после этого кадра обработал не больше глубины.
    fn near(&self, frame: usize) -> bool {
        self.phone_stepped.range(frame + 1..).count() <= self.depth
    }

    /// Вид, которого телефон не писал вовсе, концом журнала не объяснить.
    fn excuses(&self, kind: &str, frame: usize) -> bool {
        self.last_of_kind.get(kind).is_some_and(|&last| {
            frame > last && self.near(frame) && self.port_stepped.range(last + 1..=frame).count() <= self.depth
        })
    }
}

/// Наибольший «взгляд вперёд» на кадрах сцены; `None` — стабилизатор его не записал.
fn look_ahead_frames(log: &SideLog, numbers: &HashMap<i64, usize>) -> Option<usize> {
    max_look_ahead(log, |sensor_ns| sensor_ns.is_some_and(|ns| numbers.contains_key(&ns)))
}

/// То же по всему журналу: у порта метки в своих часах.
fn look_ahead_frames_of_any(log: &SideLog) -> Option<usize> {
    max_look_ahead(log, |_| true)
}

fn max_look_ahead(log: &SideLog, counted: impl Fn(Option<i64>) -> bool) -> Option<usize> {
    log.records
        .iter()
        .filter(|record| record.kind == "stab_frame" && counted(record.sensor_ns))
        .filter_map(|record| record.body["look_ahead"]["future_frames"].as_u64())
        .filter_map(|frames| usize::try_from(frames).ok())
        .max()
}

/// Сколько слотов в кольце видеокарты телефона.
fn ring_slots(log: &SideLog) -> usize {
    log.records
        .iter()
        .filter(|record| record.kind == VIDEO_STEP)
        .filter_map(|record| record.body["slot"].as_u64())
        .collect::<BTreeSet<u64>>()
        .len()
}
