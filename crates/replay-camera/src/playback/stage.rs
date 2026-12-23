//! Общее для всех сессий одного бэкенда: настройки, журнал, пометки, шкала времени, чтение и освобождение кадров.

use shell_contract::material_start::MaterialStart;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use camera_core::backend::BackendEventSink;
use camera_source::notice::NoticeChange;
use camera_source::{FrameMemory, Notice, NoticeBoard, NoticeKey, NoticeKind};

use super::reader::Readers;
use super::reaper::Reaper;
use super::transport::SceneTransport;
use crate::config::ReplayConfig;
use crate::journal::{Record, RunJournal};
use crate::scene_time::SceneTime;
use crate::timeline::PlaybackTimeline;

/// Пометки с записью изменений в журнал прогона.
#[derive(Clone)]
pub(crate) struct Notices {
    pub(crate) board: NoticeBoard,
    pub(crate) journal: RunJournal,
}

impl Notices {
    pub(crate) fn raise(&self, key: &str, kind: NoticeKind, text: impl Into<String>) {
        let notice = Notice {
            key: NoticeKey::new(key),
            kind,
            text: text.into(),
        };
        let line = Record::Notice {
            key: key.to_owned(),
            notice_kind: kind.name(),
            text: notice.text.clone(),
        };
        if self.board.raise(notice) == NoticeChange::Changed {
            self.journal.record(&line);
        }
    }

    /// Снимает все пометки, чей ключ начинается с `prefix`.
    pub(crate) fn clear_prefixed(&self, prefix: &str) {
        for notice in self.board.snapshot() {
            if notice.key.as_str().starts_with(prefix) {
                self.clear(notice.key.as_str());
            }
        }
    }

    pub(crate) fn clear(&self, key: &str) {
        if self.board.clear(&NoticeKey::new(key)) == NoticeChange::Changed {
            self.journal.record(&Record::NoticeCleared { key: key.to_owned() });
        }
    }
}

/// Общие части бэкенда.
pub(crate) struct Stage {
    pub(crate) config: ReplayConfig,
    pub(crate) notices: Notices,
    /// Часы сцены: все решения и метки подачи идут по ним.
    pub(crate) time: Arc<SceneTime>,
    pub(crate) timeline: PlaybackTimeline,
    pub(crate) transport: Arc<SceneTransport>,
    pub(crate) memory: Arc<dyn FrameMemory>,
    pub(crate) events: BackendEventSink,
    pub(super) readers: Readers,
    pub(crate) reaper: Reaper,
    /// Метка ПК последнего кадра основной камеры: вторая камера другой сцены выравнивается по ней.
    primary_last_ns: AtomicI64,
    /// Идут ли кадры основной камеры (есть повторяющийся запрос).
    primary_requested: AtomicBool,
    /// Срок ближайшего ещё не поданного кадра второй камеры, идущей за основной; `NO_FOLLOWER` — ждать некого.
    follower_due_ns: AtomicI64,
    /// Первый кадр материала основной камеры объявляется здесь, до того как отдан.
    pub(super) material_start: MaterialStart,
}

/// Значение `follower_due_ns`, когда второй камере нечего подавать.
const NO_FOLLOWER: i64 = i64::MAX;

impl Stage {
    /// Объявлять начало материала этому получателю (рендеру приложения).
    pub(crate) fn announcing(mut self, material_start: MaterialStart) -> Self {
        self.material_start = material_start;
        self
    }

    pub(crate) fn new(
        config: ReplayConfig,
        notices: Notices,
        time: Arc<SceneTime>,
        timeline: PlaybackTimeline,
        transport: Arc<SceneTransport>,
        memory: Arc<dyn FrameMemory>,
        events: BackendEventSink,
    ) -> std::io::Result<Self> {
        let readers = Readers::spawn(config.reader_threads, config.read_delay)?;
        let reaper = Reaper::spawn(config.wait_step, config.fence_drain_timeout)?;
        Ok(Self {
            config,
            notices,
            time,
            timeline,
            transport,
            memory,
            events,
            readers,
            reaper,
            primary_last_ns: AtomicI64::new(0),
            primary_requested: AtomicBool::new(false),
            follower_due_ns: AtomicI64::new(NO_FOLLOWER),
            material_start: MaterialStart::default(),
        })
    }

    pub(crate) fn journal(&self) -> &RunJournal {
        &self.notices.journal
    }

    pub(crate) fn set_primary_requested(&self, requested: bool) {
        self.primary_requested.store(requested, Ordering::Relaxed);
    }

    /// Основная запущена, но ещё не отдала ни кадра: выравниваться пока не по чему.
    pub(crate) fn primary_frame_expected(&self) -> bool {
        self.primary_requested.load(Ordering::Relaxed) && self.primary_last_ns.load(Ordering::Relaxed) == 0
    }

    pub(crate) fn set_follower_due(&self, deadline_ns: Option<i64>) {
        self.follower_due_ns
            .store(deadline_ns.unwrap_or(NO_FOLLOWER), Ordering::Release);
    }

    /// Есть ли у второй камеры кадр, чей срок уже наступил, а он ещё не подан.
    pub(crate) fn follower_behind(&self, now_ns: i64) -> bool {
        self.follower_due_ns.load(Ordering::Acquire) <= now_ns
    }

    pub(crate) fn note_primary_frame(&self, pc_ns: i64) {
        self.primary_last_ns.store(pc_ns, Ordering::Relaxed);
    }

    /// Ближайший не раньше `now_ns` момент в фазе кадров основной камеры с шагом `period_ns`.
    pub(crate) fn align_to_primary(&self, now_ns: i64, period_ns: i64) -> i64 {
        let base = self.primary_last_ns.load(Ordering::Relaxed);
        if base <= 0 || period_ns <= 0 || now_ns <= base {
            return now_ns.max(base);
        }
        let steps = (now_ns - base + period_ns - 1) / period_ns;
        base + steps * period_ns
    }
}
