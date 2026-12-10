//! Чистые правила синхронизации кадров `Dual-Cam` (пакет P3): какой кадр фронталки ложится в пару к выходу задней.
//!
//! # Правила (решение владельца 09.12.2026: Dual-Cam только 24/30 к/с, обе камеры на одной частоте)
//! * **Ведущая — задняя.** Каждый выход задней камеры (уже после look-ahead стабилизатора) берёт из кольца
//!   обработанных кадров фронталки тот, у которого `|t_f − t_r|` минимален и не больше половины периода.
//!   Каждый кадр фронталки идёт в пару не больше одного раза — повторов и «досэмплирования» внутри Dual-Cam нет.
//! * **Поздняя пара.** Две сессии камер не синхронизированы аппаратно: примерно половину времени фронталка снимает
//!   чуть ПОЗЖЕ задней, и её кадр к выходу задней ещё не пришёл. Ждать его рендер не может, поэтому выход берёт
//!   самый свежий ещё не использованный кадр не старше одного периода (`late_pairs`, входит в `pairs`). Это
//!   единственное ослабление правила «±полпериода»: сдвиг постоянен и меньше периода, каждый кадр фронталки —
//!   по-прежнему ровно один раз (иначе карточка навсегда замерла бы на повторе, а все кадры фронталки ушли бы в
//!   пропуск).
//! * **Нет пары** (фронталка проскальзывает или стоит): карточка показывает последний использованный кадр —
//!   `front_reused`; если свежего кадра фронталки нет дольше [`FRONT_STALL_PERIODS`] периодов, это ещё и
//!   `front_stalled_frames` (карточка заморожена, учтено).
//! * **Кадр фронталки, который уже не может войти в пару** (старше периода от текущего выхода задней, вытеснен
//!   из кольца или поток фронталки ушёл), — `front_skipped`. Ни один кадр не исчезает без счётчика (инвариант #4
//!   `user/video/README.md`).
//! * **Простой задней** (холодная смена `.6 ↔ 1`, ~0,35 с, поток задней ушёл, её look-ahead сброшен): ведущей
//!   становится фронталка. Кадры фронталки, ждавшие выходов задней, которых уже не будет, и все новые кадры встают
//!   в очередь ведения и идут в файл по порядку меток сенсора (`front_master_frames`), а задняя удерживается
//!   размытой (как принято в 09). Когда поток задней вернулся, её выходы появятся только через глубину look-ahead,
//!   поэтому ведение передаётся не сразу, а по метке: кадры фронталки СТРОГО раньше метки первого кадра задней
//!   по-прежнему ведут файл (в том числе дошедшие до рендера позже кадра задней), первый кадр не раньше этой метки
//!   закрывает передачу, и дальше фронталка снова ждёт пары. Так в метках файла нет дыры и нет дубля. Выходы
//!   задней, чьи метки не новее последнего ведущего кадра, — `rear_superseded`.
//!
//! Модуль не знает ни Vulkan, ни лизингов: он работает с метками сенсора (`CLOCK_BOOTTIME`, нс) и номерами ячеек
//! кольца выходов фронталки, которыми владеет вызывающий.

use std::collections::VecDeque;

use video_contract::VideoFps;

const NS_PER_SEC: i64 = 1_000_000_000;

/// Сколько периодов без свежего кадра фронталки считается её простоем (карточка заморожена).
pub(in crate::vulkan_backend::camera) const FRONT_STALL_PERIODS: i64 = 2;

/// Номер ячейки кольца обработанных кадров фронталки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::vulkan_backend::camera) struct FrontSlot(pub usize);

/// Счётчики синхронизации пар за жизнь взведённого пути.
///
/// Каждый выход задней попадает ровно в один из `pairs / front_reused / rear_without_front / rear_superseded`;
/// `late_pairs` — подмножество `pairs`, `front_stalled_frames` — подмножество `front_reused`. Каждый кадр
/// фронталки — ровно в один из `pairs / front_master_frames / front_skipped` (или ещё ждёт пары/ведения).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vulkan_backend::camera) struct PairingCounters {
    /// Выходов задней, получивших свой кадр фронталки.
    pub pairs: u64,
    /// Из `pairs`: кадр фронталки снят позже полупериода до задней (фронталка отстаёт по фазе).
    pub late_pairs: u64,
    /// Выходов задней, повторивших прошлый кадр фронталки (проскальзывание или простой фронталки).
    pub front_reused: u64,
    /// Из `front_reused`: свежего кадра фронталки не было дольше `FRONT_STALL_PERIODS` периодов.
    pub front_stalled_frames: u64,
    /// Кадров фронталки, так и не попавших в пару (старше окна, вытеснены из кольца или поток ушёл).
    pub front_skipped: u64,
    /// Кадров фронталки, записанных в файл ведущими на время простоя задней (считаются по факту записи в кодер,
    /// а не по моменту выдачи кадра шагу; в превью без записи не считаются вовсе).
    pub front_master_frames: u64,
    /// Кадров фронталки, которые вели файл, но в кодер не попали (занят, окно паузы, до старта/после стопа,
    /// сбой кодера, отказ сабмита). Учтены отдельно от `front_master_frames`: файл их не содержит.
    pub lead_frames_unwritten: u64,
    /// Выходов задней, для которых кадра фронталки ещё не было вовсе (карточка не показывается).
    pub rear_without_front: u64,
    /// Выходов задней после простоя, чьи метки уже заняты кадрами фронталки (в файл не идут).
    pub rear_superseded: u64,
}

/// Что делать выходу задней камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum RearPairing {
    /// Свежая пара: кадр фронталки из ячейки `slot`.
    Paired { slot: FrontSlot, front_ts_ns: i64 },
    /// Пары нет: повторяется прошлый кадр фронталки (`stalled` — фронталка стоит дольше порога).
    Reused { slot: FrontSlot, stalled: FrontStall },
    /// Кадров фронталки ещё не было: выход идёт без карточки.
    NoFrontYet,
    /// Метка выхода уже занята кадрами фронталки, писавшимися во время простоя задней: в файл не идёт.
    Superseded,
}

/// Стоит ли фронталка дольше порога.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FrontStall {
    /// Фронталка просто проскользнула (не дольше порога).
    Slipped,
    /// Свежего кадра нет дольше `FRONT_STALL_PERIODS` периодов: карточка заморожена.
    Stalled,
}

/// Роль только что обработанного кадра фронталки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FrontOutputRole {
    /// Ждёт своего выхода задней в кольце.
    AwaitsRear,
    /// Задняя стоит: кадр встал в очередь ведения (идёт в файл сам, с меткой своего сенсора).
    QueuedToLead,
}

/// Кадр фронталки, который сейчас идёт в файл ведущим.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct LeadFrame {
    /// Ячейка кольца.
    pub slot: FrontSlot,
    /// Метка сенсора фронталки (она же метка кадра файла).
    pub front_ts_ns: i64,
}

/// Кто ведёт поток кадров файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leader {
    /// Обычный режим: задняя.
    Rear,
    /// Простой задней (её поток ушёл): фронталка.
    Front,
    /// Поток задней вернулся, но её выходы ещё не наступили (look-ahead стабилизатора набирает окно, до 8 кадров):
    /// фронталка дописывает файл ДО метки первого кадра задней (`first_rear_ts_ns`), а кадры не раньше неё ждут
    /// своих выходов задней. Передача ведения закрывается первым кадром фронталки не раньше этой метки.
    HandingOver { first_rear_ts_ns: i64 },
}

/// Куда идут кадры очереди ведения на этом шаге.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum LeadDestination {
    /// В файл (кодер подключён): кадры возвращаются шагу, исход записи сообщается
    /// [`FrontPairing::note_lead_written`] / [`FrontPairing::note_lead_unwritten`].
    File,
    /// Превью без записи: писать некуда. Кадры освобождают очередь и ячейки, но не считаются записанными ведущими
    /// и не занимают метки выходов задней.
    PreviewOnly,
}

/// Состояние ячейки кольца.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryState {
    /// Ждёт пары с выходом задней.
    AwaitingRear,
    /// Стоит в очереди ведения (ячейку нельзя перезаписать, пока кадр не записан).
    QueuedToLead,
    /// Использован (в паре, записан ведущим или пропущен).
    Consumed,
}

/// Ячейка кольца: обработанный кадр фронталки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrontEntry {
    ts_ns: i64,
    state: EntryState,
}

/// Владелец правил пар `Dual-Cam` одного взведённого пути.
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct FrontPairing {
    period_ns: i64,
    entries: Vec<Option<FrontEntry>>,
    /// Ячейка, которую сейчас показывает карточка (последняя использованная).
    shown: Option<FrontSlot>,
    newest_front_ts_ns: Option<i64>,
    leader: Leader,
    /// Очередь ведения по возрастанию меток.
    lead_queue: VecDeque<LeadFrame>,
    /// Метка последнего кадра, записанного фронталкой ведущей: выходы задней не новее неё уже заняты.
    last_led_ts_ns: Option<i64>,
    counters: PairingCounters,
}

impl FrontPairing {
    /// Новые правила для файла `fps` с кольцом из `ring_slots` ячеек.
    pub(in crate::vulkan_backend::camera) fn new(fps: VideoFps, ring_slots: usize) -> Self {
        Self {
            period_ns: NS_PER_SEC / i64::from(fps.as_u32().max(1)),
            entries: vec![None; ring_slots.max(1)],
            shown: None,
            newest_front_ts_ns: None,
            leader: Leader::Rear,
            lead_queue: VecDeque::new(),
            last_led_ts_ns: None,
            counters: PairingCounters::default(),
        }
    }

    /// Счётчики.
    pub(in crate::vulkan_backend::camera) fn counters(&self) -> PairingCounters {
        self.counters
    }

    /// Ячейка, которую показывает карточка (`None` — кадров фронталки ещё не было).
    pub(in crate::vulkan_backend::camera) fn shown_slot(&self) -> Option<FrontSlot> {
        self.shown
    }

    /// Ведёт ли сейчас фронталка: задняя стоит, ведение ещё не передано ей или очередь ведения не дописана.
    pub(in crate::vulkan_backend::camera) fn front_leads(&self) -> bool {
        self.leader != Leader::Rear || !self.lead_queue.is_empty()
    }

    /// В какую ячейку писать следующий кадр фронталки: свободная; иначе самая старая использованная; иначе самая
    /// старая ждущая пары (её вытеснение — `front_skipped`). Никогда — показываемая (её читают экран и кодер) и
    /// стоящая в очереди ведения. `None` — свободной ячейки нет (кольцо занято очередью ведения).
    pub(in crate::vulkan_backend::camera) fn slot_for_next_front(&self) -> Option<FrontSlot> {
        if let Some(free) = self.entries.iter().position(Option::is_none) {
            return Some(FrontSlot(free));
        }
        let oldest_in = |wanted: EntryState| {
            self.entries
                .iter()
                .enumerate()
                .filter(|(index, _)| self.shown != Some(FrontSlot(*index)))
                .filter_map(|(index, entry)| entry.filter(|entry| entry.state == wanted).map(|e| (index, e.ts_ns)))
                .min_by_key(|(_, ts_ns)| *ts_ns)
                .map(|(index, _)| FrontSlot(index))
        };
        oldest_in(EntryState::Consumed).or_else(|| oldest_in(EntryState::AwaitingRear))
    }

    /// Поток задней ушёл (холодная смена объектива, look-ahead сброшен): ведущей становится фронталка, а кадры,
    /// ждавшие выходов задней, встают в очередь ведения — этих выходов уже не будет.
    pub(in crate::vulkan_backend::camera) fn note_rear_stream_inactive(&mut self) {
        self.leader = Leader::Front;
        let mut orphaned: Vec<LeadFrame> = Vec::new();
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Some(entry) = entry.as_mut()
                && entry.state == EntryState::AwaitingRear
            {
                entry.state = EntryState::QueuedToLead;
                orphaned.push(LeadFrame {
                    slot: FrontSlot(index),
                    front_ts_ns: entry.ts_ns,
                });
            }
        }
        orphaned.sort_by_key(|frame| frame.front_ts_ns);
        self.lead_queue.extend(orphaned);
    }

    /// Поток задней вернулся, её первый кадр имеет метку `first_rear_ts_ns`. Ведение НЕ возвращается задней сразу:
    /// её выходы появятся только через глубину look-ahead стабилизатора, и пока фронталка не дописала файл до метки
    /// первого кадра задней, в метках файла дыра. Поэтому кадры фронталки строго раньше этой метки по-прежнему идут
    /// в файл ведущими (в том числе те, что дошли до рендера позже кадра задней: у фронталки задержка больше), а
    /// кадры не раньше неё ждут пары с выходами задней. Не-ведущие кадры, уже стоявшие в очереди ведения, возвращаются
    /// в ожидание пары: этот отрезок файла закроет задняя. Повторный вызов (на каждом кадре задней) — no-op.
    ///
    /// Нельзя ждать «первого записанного выхода задней» и до него вести всё подряд: ведущая фронталка пишет кадры с
    /// метками ЗА look-ahead впереди выходов задней, все выходы задней оказались бы вытесненными (`rear_superseded`)
    /// и ведение не вернулось бы никогда.
    pub(in crate::vulkan_backend::camera) fn note_rear_stream_active(&mut self, first_rear_ts_ns: i64) {
        if self.leader != Leader::Front {
            return;
        }
        self.leader = Leader::HandingOver { first_rear_ts_ns };
        let entries = &mut self.entries;
        self.lead_queue.retain(|frame| {
            if frame.front_ts_ns < first_rear_ts_ns {
                return true;
            }
            if let Some(Some(entry)) = entries.get_mut(frame.slot.0) {
                entry.state = EntryState::AwaitingRear;
            }
            false
        });
    }

    /// Поток фронталки ушёл: её кадры в кольце — чужие. Ждавшие пары или ведения — пропуск, карточка пустеет.
    pub(in crate::vulkan_backend::camera) fn note_front_stream_ended(&mut self) {
        for entry in self.entries.iter_mut() {
            if entry.is_some_and(|entry| entry.state != EntryState::Consumed) {
                self.counters.front_skipped += 1;
            }
            *entry = None;
        }
        self.lead_queue.clear();
        self.shown = None;
        self.newest_front_ts_ns = None;
    }

    /// Кадр фронталки с меткой `ts_ns` записан в ячейку `slot` (до сабмита: при отказе сабмита —
    /// [`Self::forget_unsubmitted_front`]).
    pub(in crate::vulkan_backend::camera) fn note_front_output(
        &mut self,
        slot: FrontSlot,
        ts_ns: i64,
    ) -> FrontOutputRole {
        let Some(cell) = self.entries.get_mut(slot.0) else {
            // Ячейки нет — кадр не может войти в пару: учитывается как пропуск, не теряется молча.
            self.counters.front_skipped += 1;
            return FrontOutputRole::AwaitsRear;
        };
        if cell.is_some_and(|evicted| evicted.state != EntryState::Consumed) {
            self.counters.front_skipped += 1;
        }
        self.newest_front_ts_ns = Some(self.newest_front_ts_ns.map_or(ts_ns, |newest| newest.max(ts_ns)));
        let leads = match self.leader {
            Leader::Rear => false,
            Leader::Front => true,
            Leader::HandingOver { first_rear_ts_ns } if ts_ns < first_rear_ts_ns => true,
            Leader::HandingOver { .. } => {
                // Первый кадр фронталки не раньше метки первого кадра задней: дальше метки только растут, отрезок
                // до неё дописан, ведение у задней.
                self.leader = Leader::Rear;
                false
            }
        };
        if leads {
            *cell = Some(FrontEntry {
                ts_ns,
                state: EntryState::QueuedToLead,
            });
            self.lead_queue.push_back(LeadFrame {
                slot,
                front_ts_ns: ts_ns,
            });
            FrontOutputRole::QueuedToLead
        } else {
            *cell = Some(FrontEntry {
                ts_ns,
                state: EntryState::AwaitingRear,
            });
            FrontOutputRole::AwaitsRear
        }
    }

    /// Сабмит шага с кадром в ячейке `slot` не принят: GPU его не записал, кадр — пропуск.
    pub(in crate::vulkan_backend::camera) fn forget_unsubmitted_front(&mut self, slot: FrontSlot) {
        if let Some(cell) = self.entries.get_mut(slot.0)
            && cell.take().is_some_and(|entry| entry.state != EntryState::Consumed)
        {
            self.counters.front_skipped += 1;
        }
        self.lead_queue.retain(|frame| frame.slot != slot);
        if self.shown == Some(slot) {
            self.shown = None;
        }
    }

    /// Следующие (не больше `max_frames`) кадры очереди ведения по возрастанию меток. Ячейки сразу помечаются
    /// использованными (кольцо не должно застрять), экран показывает последний кадр. Счёт ведущих кадров и метки,
    /// занятые для выходов задней, двигаются ТОЛЬКО по факту записи в кодер:
    /// [`Self::note_lead_written`] / [`Self::note_lead_unwritten`]. При `PreviewOnly` писать некуда — кадры только
    /// освобождают очередь, возвращается пустой список.
    pub(in crate::vulkan_backend::camera) fn take_lead_frames(
        &mut self,
        max_frames: usize,
        destination: LeadDestination,
    ) -> Vec<LeadFrame> {
        let count = max_frames.min(self.lead_queue.len());
        let frames: Vec<LeadFrame> = self.lead_queue.drain(..count).collect();
        for frame in &frames {
            if let Some(Some(entry)) = self.entries.get_mut(frame.slot.0) {
                entry.state = EntryState::Consumed;
            }
            self.shown = Some(frame.slot);
        }
        match destination {
            LeadDestination::File => frames,
            LeadDestination::PreviewOnly => Vec::new(),
        }
    }

    /// Ведущий кадр фронталки поставлен в кодер: считается записанным, его метка занята для выходов задней.
    pub(in crate::vulkan_backend::camera) fn note_lead_written(&mut self, frame: LeadFrame) {
        self.counters.front_master_frames += 1;
        self.last_led_ts_ns = Some(
            self.last_led_ts_ns
                .map_or(frame.front_ts_ns, |led| led.max(frame.front_ts_ns)),
        );
    }

    /// Ведущий кадр фронталки в кодер не попал: учтён отдельно, метки выходов задней он не занимает.
    pub(in crate::vulkan_backend::camera) fn note_lead_unwritten(&mut self, _frame: LeadFrame) {
        self.counters.lead_frames_unwritten += 1;
    }

    /// Метка выхода задней уже занята кадрами фронталки, писавшимися на простое задней (`RearPairing::Superseded`).
    /// Чистый вопрос без побочных эффектов: шаг задаёт его ДО записи ISP, чтобы не писать в картинку кодера кадр, который
    /// в файл не пойдёт; ответ совпадает с последующим [`Self::pair_for_rear`] того же шага.
    pub(in crate::vulkan_backend::camera) fn is_rear_superseded(&self, rear_ts_ns: i64) -> bool {
        self.last_led_ts_ns.is_some_and(|led| rear_ts_ns <= led)
    }

    /// Пара для выхода задней с меткой `rear_ts_ns`.
    pub(in crate::vulkan_backend::camera) fn pair_for_rear(&mut self, rear_ts_ns: i64) -> RearPairing {
        if self.is_rear_superseded(rear_ts_ns) {
            self.counters.rear_superseded += 1;
            return RearPairing::Superseded;
        }
        let half_period = self.period_ns / 2;
        self.skip_unreachable(rear_ts_ns - self.period_ns);
        let awaiting = || {
            self.entries.iter().enumerate().filter_map(|(index, entry)| {
                entry
                    .filter(|entry| entry.state == EntryState::AwaitingRear)
                    .map(|entry| (index, entry.ts_ns))
            })
        };
        let in_phase = awaiting()
            .filter(|(_, ts_ns)| (ts_ns - rear_ts_ns).abs() <= half_period)
            .min_by_key(|(_, ts_ns)| (ts_ns - rear_ts_ns).abs());
        // Фронталка отстаёт по фазе: свежайший неиспользованный кадр не старше периода.
        let late = || {
            awaiting()
                .filter(|(_, ts_ns)| *ts_ns >= rear_ts_ns - self.period_ns && *ts_ns < rear_ts_ns - half_period)
                .max_by_key(|(_, ts_ns)| *ts_ns)
        };
        let (chosen, is_late) = match in_phase {
            Some(found) => (Some(found), false),
            None => (late(), true),
        };
        if let Some((index, front_ts_ns)) = chosen {
            if let Some(Some(entry)) = self.entries.get_mut(index) {
                entry.state = EntryState::Consumed;
            }
            self.shown = Some(FrontSlot(index));
            self.counters.pairs += 1;
            if is_late {
                self.counters.late_pairs += 1;
            }
            return RearPairing::Paired {
                slot: FrontSlot(index),
                front_ts_ns,
            };
        }
        let Some(shown) = self.shown else {
            self.counters.rear_without_front += 1;
            return RearPairing::NoFrontYet;
        };
        self.counters.front_reused += 1;
        let stall_ns = self.period_ns * FRONT_STALL_PERIODS;
        let stalled = match self.newest_front_ts_ns {
            Some(newest) if rear_ts_ns - newest <= stall_ns => FrontStall::Slipped,
            _ => {
                self.counters.front_stalled_frames += 1;
                FrontStall::Stalled
            }
        };
        RearPairing::Reused { slot: shown, stalled }
    }

    /// Кадры фронталки старше `oldest_reachable_ts_ns` больше не войдут ни в одну пару (метки задней растут):
    /// они помечаются использованными и учитываются как пропуск.
    fn skip_unreachable(&mut self, oldest_reachable_ts_ns: i64) {
        for entry in self.entries.iter_mut().flatten() {
            if entry.state == EntryState::AwaitingRear && entry.ts_ns < oldest_reachable_ts_ns {
                entry.state = EntryState::Consumed;
                self.counters.front_skipped += 1;
            }
        }
    }

    /// Сколько кадров фронталки ещё ждут пары или ведения (для сверки счётчиков).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn awaiting(&self) -> u64 {
        self.entries
            .iter()
            .flatten()
            .filter(|entry| entry.state != EntryState::Consumed)
            .count() as u64
    }
}

#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;
