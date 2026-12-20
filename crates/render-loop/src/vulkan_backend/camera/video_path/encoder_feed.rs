//! Чистые правила кормления кодера кадрами камеры (D1 §3): какие выходы видеоцепочки идут в файл и с какой меткой.
//!
//! # Правила
//! * **Обычный кадр:** один выход цепочки → один кадр кодера, `pts = sensor_ts − paused_offset`.
//! * **Фронтальная камера в файле 50/60:** дубль того же кадра с `pts + период файла` (без ISP, только
//!   перекомпоновка). Дубль ОТКЛАДЫВАЕТСЯ до следующего живого кадра ([`super::front_duplicate`]): он пишется, только
//!   если его слот раньше метки следующего кадра не меньше чем на период файла ([`super::sample_gap`]). Если HAL
//!   выдал следующий кадр раньше (всплеск), слот отдан живому кадру, дубль считается и не пишется — живой кадр
//!   никогда не уступает копии, а копия никогда не стоит вплотную к соседу (иначе декодер с сеткой по частоте
//!   файла видит две одинаковые метки).
//! * **Старт:** первый записанный кадр — первый выход с `sensor_ts >= starts_at`.
//! * **Стоп:** после `request_stop(ends_at)` кадры пишутся, пока кадр с `sensor_ts >= ends_at` не ПОСТАВЛЕН в кодер
//!   (`commit` с исходом `Queued`; кадр, не дошедший до кодера — `Busy`, нет источника, немонотонная метка, — файл не
//!   закрывает, хвост дописывает следующий выход; естественный хвост look-ahead), затем [`EncoderFeed::is_finished`].
//!   Стоп внутри окна паузы закрывается первым выходом, попавшим в окно. Хвост дольше срока (базовые [`STOP_TAIL_STALL`] плюс задержка взгляда вперёд пути) —
//!   `stop_tail_timeouts`, кодер отключается по сроку; без часов рендера срок стартует с первого прочитанного «сейчас».
//! * **Пауза:** выходы с `sensor_ts` в окне `[pause.at, resume.at)` пропускаются; сдвиг возобновления действует только
//!   с `resume.at` (кадры до паузы, ещё сидящие в look-ahead, пишутся со старым сдвигом).
//! * **Скрытые кадры:** выход, который экран прячет (чёрный или удержание после переворота), в файл НЕ идёт: вместо
//!   него на ту же метку пишется размытый заполнитель ([`EncoderCopy::HiddenFrameFiller`]); он же закрывает граница
//!   стопа и считается как записанный кадр этой метки.
//! * **Монотонность:** `pts <= last_pts` не пишется и считается по причине (`Resume`, `Flip`, `LensSwitch`).
//! * **Занятый кодер:** `Busy` пропускает только этот кадр кодера (счётчик), экран не страдает.
//!
//! Часы рендера (`MonotonicNanos`) нужны только сроку хвоста и заполнителю переворота; сами метки — время сенсора.

use std::time::Duration;

use camera_contract::ids::LensFacing;
use video_contract::VideoFps;

mod filler_window;
mod stop_tail;

use super::front_duplicate::{DuplicateCounters, FrontDuplicates};
use super::sample_gap::min_copy_gap_ns;
use super::transition_filler::{FillerSlot, TransitionFiller};
use crate::viewfinder::{NonMonotonicCause, NonMonotonicDrops, PausedOffset, RecordBoundary, RecordingStartReport};

const NS_PER_SEC: i64 = 1_000_000_000;
/// Частота файла, начиная с которой фронтальная камера (≤ 30 к/с на OnePlus 11) удваивается.
const FRONT_DOUBLING_MIN_FILE_FPS: u32 = 50;
/// Наблюдаемый интервал источника меньше `3/2` периода файла — камера идёт на полной частоте, дубль не нужен.
const FULL_RATE_INTERVAL_NUMERATOR: i64 = 3;
const FULL_RATE_INTERVAL_DENOMINATOR: i64 = 2;
/// Базовый срок ожидания кадра границы стопа (дольше — хвост завис: кодер отключается по сроку, счётчик). Это нижний
/// предел: подключение кодера прибавляет к нему действующую задержку взгляда вперёд взведённого пути
/// ([`EncoderFeed::with_stop_tail_limit`]).
pub(in crate::vulkan_backend::camera) const STOP_TAIL_STALL: Duration = crate::viewfinder::VIDEO_STOP_TAIL_STALL;

/// Выход видеоцепочки, который можно записать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct FeedFrame {
    /// Метка сенсора (`CLOCK_BOOTTIME`), нс.
    pub sensor_ts_ns: i64,
    /// Сторона камеры кадра.
    pub facing: LensFacing,
    /// Поколение потока камеры (смена — переключение объектива или переворот).
    pub stream: u64,
}

/// Почему выход не пошёл в кодер (не потеря: так и задумано).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FeedSkip {
    /// Кадр снят раньше границы старта.
    BeforeStart,
    /// Кадр попал в окно паузы.
    PausedWindow,
    /// Кадр границы стопа уже запланирован: дальше файл закрыт.
    AfterStop,
}

/// Какая копия кадра пишется.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum EncoderCopy {
    /// Сам кадр камеры.
    Primary,
    /// Второй кадр фронтальной камеры (`pts + период файла`), записанный перед следующим живым кадром.
    FrontDuplicate,
    /// Кадр, который экран прячет (чёрный, удержание после переворота): в файл идёт размытый заполнитель на метке
    /// этого кадра, а не скрытая картинка.
    HiddenFrameFiller,
    /// Заполнитель переворота камеры (размытый удержанный кадр).
    TransitionFiller,
}

/// План записи одного выхода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct WritePlan {
    /// Метка основного кадра.
    pub primary_pts_ns: i64,
    /// Метка дубля ПРЕДЫДУЩЕГО кадра фронтальной камеры, который теперь можно записать: его слот раньше
    /// метки этого кадра не меньше чем на период файла. Пишется ДО этого кадра, из предыдущей картинки цепочки (`None` — дубля нет).
    pub owed_duplicate_pts_ns: Option<i64>,
}

/// Решение по одному выходу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FeedDecision {
    /// Записать.
    Write(WritePlan),
    /// Не писать (окно старта/паузы/стопа).
    Skip(FeedSkip),
    /// Не писать: метка не растёт.
    NonMonotonic(NonMonotonicCause),
}

/// Чем кончилась постановка кадра в кодер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum CopyOutcome {
    /// Кадр поставлен в очередь кодера.
    Queued,
    /// Кодер занят (`acquire` без ожидания не дал картинку): этот кадр кодера пропущен.
    Busy,
}

/// Отказ команды паузы/возобновления.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(in crate::vulkan_backend::camera) enum PauseCommandError {
    #[error("запись уже на паузе")]
    AlreadyPaused,
    #[error("запись не на паузе")]
    NotPaused,
    #[error("накопленный сдвиг пауз {requested} нс меньше прежнего {current} нс")]
    OffsetShrinks { requested: i64, current: i64 },
    #[error("граница {at} нс раньше начала паузы {paused_at} нс")]
    ResumeBeforePause { at: i64, paused_at: i64 },
}

/// Что решено с обещанным дублем кадра фронтальной камеры ([`EncoderFeed::settle_planned_duplicate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum DuplicateSettlement {
    /// Дубль кадру не обещан (задняя камера, файл 30, фронталка на полной частоте файла).
    NotOwed,
    /// Дубль остаётся обещанным: шаг пишет его второй картинкой кодера.
    Kept,
    /// Дубль отдан живому кадру, лежащему в очереди раньше его слота: не пишется, посчитан.
    GivenToLiveFrame,
}

/// Счётчики кормления за одно подключение кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vulkan_backend::camera) struct FeedCounters {
    pub front_doubled_frames: u64,
    pub held_transition_frames: u64,
    pub non_monotonic: NonMonotonicDrops,
    pub paused_window_frames: u64,
    pub encoder_busy: u64,
    pub encoder_busy_duplicate: u64,
    pub stop_tail_timeouts: u64,
    /// Выходы цепочки, у которых нет картинки для кодера (источник не готов): в файл не пошли, но учтены.
    pub source_unavailable: u64,
    /// Выходы до границы старта (так и задумано: файл начинается с первого кадра `>= starts_at`).
    pub before_start_frames: u64,
    /// Дубль фронтальной камеры не записан: следующий живой кадр пришёл раньше слота дубля.
    pub front_duplicate_collided: u64,
    /// Дубль фронтальной камеры не записан: следующего живого кадра в файле не было (стоп, переворот, пауза).
    pub front_duplicate_unwritten: u64,
    /// Скрытые экраном кадры, вместо которых записан размытый заполнитель на их метке.
    pub hidden_frame_fillers: u64,
    /// Скрытые экраном кадры, которым заполнять нечем (нет последнего видимого кадра): в файл не пошли, учтены.
    pub hidden_frames_unfilled: u64,
}

/// Одно окно паузы: `[paused_at, resumed_at)`; после `resumed_at` действует `offset_after`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PauseWindow {
    paused_at: i64,
    resumed: Option<(i64, PausedOffset)>,
}

/// Стоп, ожидающий кадра границы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingStop {
    ends_at: i64,
    /// Момент приёма стопа по часам рендера. `None` — часы не читались при команде: срок хвоста стартует с первого
    /// же прочитанного «сейчас» (явно, а не с нуля: ноль дал бы мгновенный таймаут).
    requested_mono_ns: Option<i64>,
}

/// Якорь последнего записанного живого кадра: от него заполнитель переворота оценивает «сейчас» на шкале меток.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveAnchor {
    pts_ns: i64,
    mono_ns: i64,
    /// Сдвиг пауз, действовавший для этого кадра: время рендера идёт и на паузе, а метки файла на ней стоят, поэтому
    /// «сейчас» на шкале меток надо уменьшить на паузы, наступившие после якоря (см. [`EncoderFeed::due_filler`]).
    paused_offset_ns: i64,
}

/// Владелец правил кормления одного подключения кодера (между `AttachEncoder` и отключением).
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct EncoderFeed {
    period_ns: i64,
    file_fps: u32,
    /// Граница старта, запрошенная приложением.
    requested_starts_at: i64,
    /// Действующая граница старта: не раньше первого выхода, который кодер ещё мог получить после подключения.
    starts_at: i64,
    /// Выходы цепочки с меткой `>= requested_starts_at`, ушедшие до подключения кодера (в файл не попали).
    start_gap_frames: u64,
    /// Метка сенсора первого записанного живого кадра (точка отсчёта звука).
    first_written_ts: Option<i64>,
    /// В открытое окно паузы уже попал выход (`true` — все кадры до паузы записаны).
    open_pause_saw_frame: bool,
    /// Сдвиг, действующий до первого окна паузы.
    base_offset: PausedOffset,
    windows: Vec<PauseWindow>,
    stop: Option<PendingStop>,
    /// Срок ожидания кадра границы стопа: базовые [`STOP_TAIL_STALL`] плюс задержка взгляда вперёд взведённого пути.
    stop_tail_limit: Duration,
    stop_reached: bool,
    last_pts: Option<i64>,
    last_written: Option<FeedFrame>,
    /// Метка предыдущего кадра того же потока (для оценки реальной частоты источника).
    previous_source: Option<FeedFrame>,
    anchor: Option<LiveAnchor>,
    filler: TransitionFiller,
    /// Поток камеры ушёл, пока запись стояла на паузе: окно заполнителя откроется, когда паузу снимут.
    stream_left_during_pause: bool,
    duplicates: FrontDuplicates,
    counters: FeedCounters,
}

impl EncoderFeed {
    /// Новое подключение: файл `file_fps`, первый кадр — с меткой `>= starts_at`.
    pub(in crate::vulkan_backend::camera) fn new(file_fps: VideoFps, starts_at: RecordBoundary) -> Self {
        let fps = file_fps.as_u32().max(1);
        Self {
            period_ns: NS_PER_SEC / i64::from(fps),
            file_fps: fps,
            requested_starts_at: starts_at.as_nanos(),
            starts_at: starts_at.as_nanos(),
            start_gap_frames: 0,
            first_written_ts: None,
            open_pause_saw_frame: false,
            base_offset: PausedOffset::ZERO,
            windows: Vec::new(),
            stop: None,
            stop_tail_limit: STOP_TAIL_STALL,
            stop_reached: false,
            last_pts: None,
            last_written: None,
            previous_source: None,
            anchor: None,
            filler: TransitionFiller::default(),
            stream_left_during_pause: false,
            duplicates: FrontDuplicates::default(),
            counters: FeedCounters::default(),
        }
    }

    /// Период файла, нс.
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn period_ns(&self) -> i64 {
        self.period_ns
    }

    /// Пауза: кадры с меткой `>= at` в файл не идут.
    pub(in crate::vulkan_backend::camera) fn pause(&mut self, at: RecordBoundary) -> Result<(), PauseCommandError> {
        if self.is_paused() {
            return Err(PauseCommandError::AlreadyPaused);
        }
        self.windows.push(PauseWindow {
            paused_at: at.as_nanos(),
            resumed: None,
        });
        self.open_pause_saw_frame = false;
        Ok(())
    }

    /// Возобновление: кадры с меткой `>= at` идут со сдвигом `offset` (сдвиг не уменьшается).
    pub(in crate::vulkan_backend::camera) fn resume(
        &mut self,
        at: RecordBoundary,
        offset: PausedOffset,
    ) -> Result<(), PauseCommandError> {
        let current = self.latest_offset();
        let Some(window) = self.windows.last_mut().filter(|window| window.resumed.is_none()) else {
            return Err(PauseCommandError::NotPaused);
        };
        if offset < current {
            return Err(PauseCommandError::OffsetShrinks {
                requested: offset.as_nanos(),
                current: current.as_nanos(),
            });
        }
        if at.as_nanos() < window.paused_at {
            return Err(PauseCommandError::ResumeBeforePause {
                at: at.as_nanos(),
                paused_at: window.paused_at,
            });
        }
        window.resumed = Some((at.as_nanos(), offset));
        Ok(())
    }

    /// Идёт ли сейчас пауза (последнее окно не закрыто).
    pub(in crate::vulkan_backend::camera) fn is_paused(&self) -> bool {
        self.windows.last().is_some_and(|window| window.resumed.is_none())
    }

    /// Последний принятый сдвиг пауз (для диагностики).
    pub(in crate::vulkan_backend::camera) fn latest_offset(&self) -> PausedOffset {
        self.windows
            .iter()
            .rev()
            .find_map(|window| window.resumed.map(|(_, offset)| offset))
            .unwrap_or(self.base_offset)
    }

    /// Стоп: писать до кадра с меткой `>= ends_at`. Повторный стоп сдвигает границу только раньше. Если кадр с
    /// такой меткой уже записан (граница в прошлом), хвост уже в файле — кодер можно отключать сразу.
    pub(in crate::vulkan_backend::camera) fn request_stop(&mut self, ends_at: RecordBoundary, now_mono_ns: i64) {
        self.request_stop_at(ends_at, Some(now_mono_ns));
    }

    /// То же, когда часы рендера не прочитались: срок хвоста стартует с первого прочитанного «сейчас».
    pub(in crate::vulkan_backend::camera) fn request_stop_without_clock(&mut self, ends_at: RecordBoundary) {
        self.request_stop_at(ends_at, None);
    }

    fn request_stop_at(&mut self, ends_at: RecordBoundary, now_mono_ns: Option<i64>) {
        let ends_at = ends_at.as_nanos();
        // Граница стопа не позже старта — файл пуст; кадр за границей уже записан — хвост уже в файле.
        if ends_at <= self.starts_at || self.last_written.is_some_and(|written| written.sensor_ts_ns >= ends_at) {
            self.stop_reached = true;
        }
        // Стоп во время паузы: граница лежит в окне паузы, кадров с такой меткой в файле не будет никогда. Хвост
        // до паузы дописывают кадры, ещё сидящие в look-ahead; как только в окно попал выход (все кадры до паузы
        // записаны) — границы достигнуто, ждать нечего.
        if self.open_pause_saw_frame
            && self
                .windows
                .last()
                .is_some_and(|window| window.resumed.is_none() && ends_at >= window.paused_at)
        {
            self.stop_reached = true;
        }
        self.stop = Some(match self.stop {
            Some(previous) if previous.ends_at <= ends_at => previous,
            _ => PendingStop {
                ends_at,
                requested_mono_ns: now_mono_ns,
            },
        });
    }

    /// Хвост стопа не дождаться (часы рендера недоступны, шаги не пойдут): отключение по сроку, один раз считается.
    /// Возвращает `true`, если срок засчитан именно сейчас (стоп был принят и файл ещё не закрыт), иначе вызов
    /// ничего не менял.
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn abandon_stop_tail(&mut self) -> bool {
        if self.stop.is_some() && !self.stop_reached {
            self.stop_reached = true;
            self.counters.stop_tail_timeouts += 1;
            self.duplicates.abandon_pending();
            return true;
        }
        false
    }

    /// Должен ли кадр с меткой сенсора `sensor_ts` попасть в файл: метка не раньше границы старта, не позже границы
    /// стопа (если он принят) и вне окна паузы. По этому правилу вытесненный из очереди кадр относят к записи
    /// (потеря файла) или к тому, что было до и после неё (потерей не считается).
    pub(in crate::vulkan_backend::camera) fn recording_includes(&self, sensor_ts: i64) -> bool {
        sensor_ts >= self.requested_starts_at
            && self.stop.is_none_or(|stop| sensor_ts <= stop.ends_at)
            && self.offset_for(sensor_ts).is_some()
    }

    /// Принят ли стоп (кодер ещё дописывает хвост или уже закончил).
    pub(in crate::vulkan_backend::camera) fn is_stopping(&self) -> bool {
        self.stop.is_some()
    }

    /// Кадр границы стопа запланирован: кодер можно отключать после его сабмита.
    pub(in crate::vulkan_backend::camera) fn is_finished(&self) -> bool {
        self.stop_reached
    }

    /// Хвост стопа ждёт дольше срока [`Self::with_stop_tail_limit`]: отключаем по сроку (один раз считается).
    pub(in crate::vulkan_backend::camera) fn stop_tail_timed_out(&mut self, now_mono_ns: i64) -> bool {
        let Some(stop) = self.stop.filter(|_| !self.stop_reached) else {
            return false;
        };
        let stall_ns = i64::try_from(self.stop_tail_limit.as_nanos()).unwrap_or(i64::MAX);
        let Some(requested_mono_ns) = stop.requested_mono_ns else {
            // Стоп принят без часов: отсчёт срока начинается сейчас.
            self.stop = Some(PendingStop {
                requested_mono_ns: Some(now_mono_ns),
                ..stop
            });
            return false;
        };
        if now_mono_ns.saturating_sub(requested_mono_ns) < stall_ns {
            return false;
        }
        self.stop_reached = true;
        self.counters.stop_tail_timeouts += 1;
        self.duplicates.abandon_pending();
        true
    }

    /// Решение по выходу цепочки. Состояние монотонности меняет только [`Self::commit`]. Выход, который не пойдёт в
    /// файл, решает и судьбу ждущего дубля: следующего живого кадра у него не будет (считается).
    pub(in crate::vulkan_backend::camera) fn plan(&mut self, frame: FeedFrame) -> FeedDecision {
        // `previous_source` — наблюдение за источником, а не состояние записи: двигается при любом исходе.
        let previous_source = self.previous_source.replace(frame);
        if self.stop_reached {
            self.duplicates.abandon_pending();
            return FeedDecision::Skip(FeedSkip::AfterStop);
        }
        if frame.sensor_ts_ns < self.starts_at {
            self.counters.before_start_frames += 1;
            self.duplicates.abandon_pending();
            return FeedDecision::Skip(FeedSkip::BeforeStart);
        }
        let Some(offset) = self.offset_for(frame.sensor_ts_ns) else {
            self.counters.paused_window_frames += 1;
            self.note_frame_in_pause_window(frame.sensor_ts_ns);
            self.duplicates.abandon_pending();
            return FeedDecision::Skip(FeedSkip::PausedWindow);
        };
        // Граница стопа закрывает файл НЕ здесь, а в [`Self::commit`], когда кадр границы реально поставлен в
        // кодер: кадр, который не дошёл до кодера (`Busy`, нет источника, немонотонная метка), файла не закрывает —
        // хвост дописывает следующий выход.
        let primary_pts_ns = frame.sensor_ts_ns.saturating_sub(offset.as_nanos());
        if let Some(last) = self.last_pts
            && primary_pts_ns <= last
        {
            let cause = self.non_monotonic_cause(frame);
            self.counters.non_monotonic.note(cause);
            self.duplicates.abandon_pending();
            return FeedDecision::NonMonotonic(cause);
        }
        // Дубль прошлого кадра: слот раньше метки этого кадра не меньше зазора — пишется до него; иначе слот отдан кадру.
        let owed_duplicate_pts_ns = self
            .duplicates
            .owed_before(primary_pts_ns, min_copy_gap_ns(self.period_ns));
        self.duplicates.plan(
            self.wants_front_duplicate(frame, previous_source)
                .then(|| primary_pts_ns.saturating_add(self.period_ns)),
        );
        FeedDecision::Write(WritePlan {
            primary_pts_ns,
            owed_duplicate_pts_ns,
        })
    }

    /// Обещан ли дубль кадру, план записи которого только что выдан [`Self::plan`]: прямой шаг пишет его второй
    /// картинкой кодера в том же проходе ISP (см. `claim_duplicate_write_target`).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn owes_front_duplicate_of_current_frame(&self) -> bool {
        self.duplicates.is_planned()
    }

    /// Решает судьбу обещанного дубля ТЕКУЩЕГО кадра по метке сенсора следующего живого кадра, который уже лежит в
    /// очереди (`None` — очередь пуста). Дубль встаёт в файл на `pts + период`; если следующий живой кадр ложится
    /// раньше слота дубля (меньше минимального зазора), охрана монотонности отбросила бы ЖИВОЙ кадр. Поэтому дубль
    /// отдаётся живому кадру: не пишется и считается (`front_duplicate_collided`), живой кадр идёт в файл.
    pub(in crate::vulkan_backend::camera) fn settle_planned_duplicate(
        &mut self,
        next_live_sensor_ts_ns: Option<i64>,
    ) -> DuplicateSettlement {
        let Some(planned_pts_ns) = self.duplicates.planned_pts_ns() else {
            return DuplicateSettlement::NotOwed;
        };
        let next_pts_ns = next_live_sensor_ts_ns.and_then(|sensor_ts| {
            self.offset_for(sensor_ts)
                .map(|offset| sensor_ts.saturating_sub(offset.as_nanos()))
        });
        match next_pts_ns {
            Some(next_pts_ns) if planned_pts_ns.saturating_add(min_copy_gap_ns(self.period_ns)) > next_pts_ns => {
                self.duplicates.give_planned_to_live_frame();
                DuplicateSettlement::GivenToLiveFrame
            }
            _ => DuplicateSettlement::Kept,
        }
    }

    /// Забирает метку дубля текущего кадра, чтобы записать его в этом же шаге (вторая картинка кодера): обещание
    /// снимается, и после основного кадра ждущего дубля не остаётся. `None` — дубль не обещан.
    pub(in crate::vulkan_backend::camera) fn take_planned_duplicate(&mut self) -> Option<i64> {
        self.duplicates.take_planned()
    }

    /// Итог постановки одной копии кадра. Только поставленные кадры двигают монотонность и якорь.
    pub(in crate::vulkan_backend::camera) fn commit(
        &mut self,
        frame: Option<FeedFrame>,
        copy: EncoderCopy,
        pts_ns: i64,
        outcome: CopyOutcome,
        now_mono_ns: i64,
    ) {
        match outcome {
            CopyOutcome::Busy => match copy {
                EncoderCopy::FrontDuplicate => self.counters.encoder_busy_duplicate += 1,
                EncoderCopy::Primary | EncoderCopy::TransitionFiller | EncoderCopy::HiddenFrameFiller => {
                    self.counters.encoder_busy += 1;
                    // Основной кадр не записан: его дубль не обещан.
                    self.duplicates.forget_planned();
                }
            },
            CopyOutcome::Queued => {
                self.last_pts = Some(self.last_pts.map_or(pts_ns, |last| last.max(pts_ns)));
                match copy {
                    EncoderCopy::Primary => {
                        self.note_live_slot_written(frame, pts_ns, now_mono_ns);
                        self.duplicates.remember_after_primary();
                        self.filler.end();
                    }
                    EncoderCopy::HiddenFrameFiller => {
                        // Метка кадра занята заполнителем: для границ файла это записанный кадр этой метки.
                        self.note_live_slot_written(frame, pts_ns, now_mono_ns);
                        self.counters.hidden_frame_fillers += 1;
                        self.duplicates.forget_planned();
                        self.filler.end();
                    }
                    EncoderCopy::FrontDuplicate => self.counters.front_doubled_frames += 1,
                    EncoderCopy::TransitionFiller => self.counters.held_transition_frames += 1,
                }
            }
        }
        if self.stop_reached {
            // Файл закрыт: дубль, которому не будет следующего живого кадра, считается.
            self.duplicates.abandon_pending();
        }
    }

    /// Кадр с живой меткой записан (сам или заполнителем на его месте): первая метка файла, граница стопа, якорь.
    fn note_live_slot_written(&mut self, frame: Option<FeedFrame>, pts_ns: i64, now_mono_ns: i64) {
        self.last_written = frame.or(self.last_written);
        if let Some(written) = frame {
            self.first_written_ts.get_or_insert(written.sensor_ts_ns);
            // Кадр границы стопа записан (естественный хвост): после него файл закрывается.
            if self.stop.is_some_and(|stop| written.sensor_ts_ns >= stop.ends_at) {
                self.stop_reached = true;
            }
        }
        self.anchor = Some(LiveAnchor {
            pts_ns,
            mono_ns: now_mono_ns,
            paused_offset_ns: frame
                .and_then(|written| self.offset_for(written.sensor_ts_ns))
                .map_or_else(|| self.latest_offset().as_nanos(), PausedOffset::as_nanos),
        });
    }

    /// Заполнитель переворота: какие слоты сетки файла пора записать (метки через период после последней; до первого живого кадра нового потока — не ближе зазора).
    /// Принятый стоп ограничивает слоты его границей: заполнитель не пишет метки за концом файла (пункт 12в).
    pub(in crate::vulkan_backend::camera) fn due_filler(&self, now_mono_ns: i64) -> Vec<FillerSlot> {
        let (Some(anchor), Some(last_pts)) = (self.anchor, self.last_pts) else {
            return Vec::new();
        };
        if self.stop_reached || self.is_paused() {
            return Vec::new();
        }
        // «Сейчас» на шкале меток: последняя живая метка плюс прошедшее время рендера БЕЗ пауз, наступивших после якоря
        // (метки файла на паузе стоят, а часы рендера идут: иначе заполнитель ушёл бы вперёд на длительность паузы, и
        // живые кадры потом отбрасывались бы как немонотонные).
        let paused_since_anchor_ns = self.latest_offset().as_nanos().saturating_sub(anchor.paused_offset_ns);
        let estimated_pts_now = anchor
            .pts_ns
            .saturating_add(now_mono_ns.saturating_sub(anchor.mono_ns))
            .saturating_sub(paused_since_anchor_ns);
        let slots = self.filler.due_slots(
            last_pts,
            estimated_pts_now,
            self.period_ns,
            min_copy_gap_ns(self.period_ns),
            self.recording_clock_ns(now_mono_ns),
        );
        self.within_stop_boundary(slots)
    }

    /// Подключение случилось позже запрошенной границы старта: выходы цепочки до подключения кодера уже ушли на
    /// экран и в файл попасть не могли. Действующая граница старта поднимается над самым новым из них
    /// (`newest_output_ts_ns`), а ушедшие выходы с меткой `>= starts_at` (`gap_frames`) учитываются, а не теряются
    /// молча. Точка отсчёта звука — [`Self::start_report`].
    pub(in crate::vulkan_backend::camera) fn note_attached_after_outputs(
        &mut self,
        newest_output_ts_ns: Option<i64>,
        gap_frames: u64,
    ) {
        self.start_gap_frames = gap_frames;
        if let Some(newest) = newest_output_ts_ns {
            self.starts_at = self.starts_at.max(newest.saturating_add(1));
        }
    }

    /// Открыто ли окно заполнителя переворота (поток ушёл, живой кадр новой камеры ещё не записан).
    pub(in crate::vulkan_backend::camera) fn filler_open(&self) -> bool {
        self.filler.is_open()
    }

    /// Пришёл первый кадр новой камеры: заполнитель дописывает все слоты, отстоящие от его метки не меньше зазора.
    /// `true` — граница объявлена сейчас (заполнителю есть что дописывать до этого кадра).
    pub(in crate::vulkan_backend::camera) fn announce_first_live_frame(&mut self, frame: FeedFrame) -> bool {
        if !self.filler_awaits_first_live_frame() {
            return false;
        }
        let Some(offset) = self.offset_for(frame.sensor_ts_ns) else {
            return false;
        };
        self.filler
            .announce_first_live(frame.sensor_ts_ns.saturating_sub(offset.as_nanos()));
        true
    }

    /// Выход цепочки без картинки для кодера (источник не готов): в файл не пошёл, учтён счётчиком.
    pub(in crate::vulkan_backend::camera) fn note_source_unavailable(&mut self) {
        self.counters.source_unavailable += 1;
    }

    /// Итог старта записи: запрошенная и действующая граница, потерянные до подключения выходы и метка первого
    /// записанного кадра. По нему приложение выравнивает начало звука с началом видео.
    pub(in crate::vulkan_backend::camera) fn start_report(&self) -> RecordingStartReport {
        RecordingStartReport {
            requested_ns: self.requested_starts_at,
            effective_ns: self.starts_at,
            gap_frames: self.start_gap_frames,
            first_frame_sensor_ts_ns: self.first_written_ts,
        }
    }

    /// Метка сенсора последнего кадра, записанного в файл (`None` — файл кадров не получил).
    pub(in crate::vulkan_backend::camera) fn last_written_sensor_ts_ns(&self) -> Option<i64> {
        self.last_written.map(|written| written.sensor_ts_ns)
    }

    /// Выход, который экран прячет, но заполнить его нечем (нет последнего видимого кадра): в файл не пошёл.
    pub(in crate::vulkan_backend::camera) fn note_hidden_frame_unfilled(&mut self) {
        self.counters.hidden_frames_unfilled += 1;
        self.duplicates.forget_planned();
    }

    /// Подключение закрывается: ждущий дубль, которому не будет следующего кадра, считается.
    pub(in crate::vulkan_backend::camera) fn finish(&mut self) {
        self.duplicates.abandon_pending();
    }

    /// Счётчики подключения.
    pub(in crate::vulkan_backend::camera) fn counters(&self) -> FeedCounters {
        let DuplicateCounters {
            collided_with_live_frame,
            unwritten_without_next_frame,
        } = self.duplicates.counters();
        FeedCounters {
            front_duplicate_collided: collided_with_live_frame,
            front_duplicate_unwritten: unwritten_without_next_frame,
            ..self.counters
        }
    }

    /// Выход попал в окно паузы. Если стоп уже принят и его граница лежит в этом окне, все кадры до паузы
    /// записаны (выходы идут по порядку меток) — граница достигнута.
    fn note_frame_in_pause_window(&mut self, sensor_ts: i64) {
        let Some(window) = self
            .windows
            .iter()
            .copied()
            .find(|window| sensor_ts >= window.paused_at && window.resumed.is_none_or(|(at, _)| sensor_ts < at))
        else {
            return;
        };
        if window.resumed.is_none() {
            self.open_pause_saw_frame = true;
        }
        if let Some(stop) = self.stop
            && stop.ends_at >= window.paused_at
            && window.resumed.is_none_or(|(at, _)| stop.ends_at < at)
        {
            self.stop_reached = true;
        }
    }

    /// Сдвиг для метки `sensor_ts`; `None` — метка в окне паузы.
    fn offset_for(&self, sensor_ts: i64) -> Option<PausedOffset> {
        let mut offset = self.base_offset;
        for window in &self.windows {
            if sensor_ts < window.paused_at {
                return Some(offset);
            }
            match window.resumed {
                Some((resumed_at, after)) if sensor_ts >= resumed_at => offset = after,
                _ => return None,
            }
        }
        Some(offset)
    }

    fn non_monotonic_cause(&self, frame: FeedFrame) -> NonMonotonicCause {
        if self.resumed_since_last_write() {
            return NonMonotonicCause::Resume;
        }
        // `Flip` — только когда сторона камеры сменилась. Тап на холодный объектив ТОЙ ЖЕ стороны и тёплый обмен камер
        // той же стороны — `LensSwitch`, даже если заполнитель перехода уже занял слоты сетки: заполнитель нужен любому
        // холодному зазору, но переворотом такой зазор не становится.
        match self.last_written {
            Some(previous) if previous.facing != frame.facing => NonMonotonicCause::Flip,
            _ => NonMonotonicCause::LensSwitch,
        }
    }

    /// Было ли возобновление после последнего записанного живого кадра.
    fn resumed_since_last_write(&self) -> bool {
        let Some(last) = self.last_written else {
            return false;
        };
        self.windows
            .iter()
            .any(|window| window.resumed.is_some_and(|(at, _)| at > last.sensor_ts_ns))
    }

    /// Нужен ли дубль: фронтальная камера в файле 50/60, если она не идёт на полной частоте файла.
    fn wants_front_duplicate(&self, frame: FeedFrame, previous: Option<FeedFrame>) -> bool {
        if frame.facing != LensFacing::Front || self.file_fps < FRONT_DOUBLING_MIN_FILE_FPS {
            return false;
        }
        match previous.filter(|previous| previous.stream == frame.stream) {
            Some(previous) => {
                let interval = frame.sensor_ts_ns.saturating_sub(previous.sensor_ts_ns);
                interval * FULL_RATE_INTERVAL_DENOMINATOR >= self.period_ns * FULL_RATE_INTERVAL_NUMERATOR
            }
            // Первый кадр потока: частота неизвестна, фронтальная камера на этом телефоне медленнее файла.
            None => true,
        }
    }
}

#[cfg(test)]
#[path = "encoder_feed_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "encoder_feed_cause_tests.rs"]
mod cause_tests;

#[cfg(test)]
#[path = "encoder_feed_stop_tail_tests.rs"]
mod stop_tail_tests;

#[cfg(test)]
#[path = "encoder_feed_sample_gap_tests.rs"]
mod sample_gap_tests;

#[cfg(test)]
#[path = "encoder_feed_duplicate_tests.rs"]
mod duplicate_tests;
