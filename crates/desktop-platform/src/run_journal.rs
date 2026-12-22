//! Журнал прогона заглушек (E156): каждое обращение приложения к службе Android, которой на ПК
//! нет, оставляет строку в `platform-calls.jsonl` папки прогона.
//!
//! Зачем: заглушка не должна молчать. Если приложение дёрнуло вибрацию, галерею или кодер, это
//! видно и владельцу, и агенту, и тестам. Строка — одна JSON-запись (JSON Lines), формат:
//! `{"seq":N,"t_ns":..,"service":"haptics","call":"play","detail":"..","outcome":"unsupported"}`.
//!
//! Инварианты:
//! * номер `seq` и запись строки выдаются под одним замком, поэтому порядок строк в файле
//!   всегда совпадает с порядком номеров, даже при записи из нескольких потоков;
//! * счётчики по службам живут в памяти и не зависят от файла: тесты и панель видят обращения,
//!   даже если запись на диск отказала;
//! * ошибка записи не глотается: она считается в [`RunJournal::write_failures`] и пишется
//!   в `tracing::warn!`.

use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::SharedTimeSource;

use crate::clock::MonotonicReader;

/// Имя файла журнала внутри папки прогона.
pub const JOURNAL_FILE_NAME: &str = "platform-calls.jsonl";

/// Служба Android, которую на ПК заменяет заглушка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StubService {
    /// Вибромотор (`HapticsService`).
    Haptics,
    /// Звук затвора и записи видео (`ShutterSoundService`).
    ShutterSound,
    /// Запросы разрешений камеры и микрофона.
    Permissions,
    /// Системная галерея.
    Gallery,
    /// Пожелание частоты обновления экрана.
    ScreenRefreshRate,
    /// Удержание экрана включённым.
    ScreenWake,
    /// Подсказки производительности системе (ADPF).
    PerformanceHints,
    /// Подсказки оператору на экране.
    OperatorPrompt,
    /// Запись видео (`VideoRecorderService`).
    VideoRecorder,
    /// Захват звука с микрофона.
    AudioCapture,
    /// Хранилище снимков (настоящий файловый склад ПК).
    MediaStore,
    /// Кодер HEIF.
    HeifEncoder,
    /// Сжатие JPEG платформой.
    JpegCompressor,
    /// Уборка брошенных черновиков снимков.
    DraftSweep,
    /// Гироскоп, ориентация и гравитация.
    Motion,
    /// Тепловой сервис.
    Thermal,
    /// Опрос питания (ток, заряд).
    Power,
    /// Состояние батареи.
    Battery,
    /// Датчики сцены (акселерометр 400 Гц, датчики производителя).
    SceneSensors,
    /// Ввод текста (окно ввода инструмента вместо системной клавиатуры).
    TextInput,
    /// Камера без источника кадров: бэкенд отказывает с названной причиной (FR115).
    Camera,
    /// Источник кадров настольной сборки (`sim-08`): что за источник, что он дал вместо заглушек и его пометки.
    Source,
}

impl StubService {
    /// Все службы — для полных таблиц и снимков.
    pub const ALL: [StubService; 22] = [
        StubService::Haptics,
        StubService::ShutterSound,
        StubService::Permissions,
        StubService::Gallery,
        StubService::ScreenRefreshRate,
        StubService::ScreenWake,
        StubService::PerformanceHints,
        StubService::OperatorPrompt,
        StubService::VideoRecorder,
        StubService::AudioCapture,
        StubService::MediaStore,
        StubService::HeifEncoder,
        StubService::JpegCompressor,
        StubService::DraftSweep,
        StubService::Motion,
        StubService::Thermal,
        StubService::Power,
        StubService::Battery,
        StubService::SceneSensors,
        StubService::TextInput,
        StubService::Camera,
        StubService::Source,
    ];

    /// Имя службы в журнале (snake_case, стабильно: его читают инструменты).
    pub fn name(self) -> &'static str {
        match self {
            StubService::Haptics => "haptics",
            StubService::ShutterSound => "shutter_sound",
            StubService::Permissions => "permissions",
            StubService::Gallery => "gallery",
            StubService::ScreenRefreshRate => "screen_refresh_rate",
            StubService::ScreenWake => "screen_wake",
            StubService::PerformanceHints => "performance_hints",
            StubService::OperatorPrompt => "operator_prompt",
            StubService::VideoRecorder => "video_recorder",
            StubService::AudioCapture => "audio_capture",
            StubService::MediaStore => "media_store",
            StubService::HeifEncoder => "heif_encoder",
            StubService::JpegCompressor => "jpeg_compressor",
            StubService::DraftSweep => "draft_sweep",
            StubService::Motion => "motion",
            StubService::Thermal => "thermal",
            StubService::Power => "power",
            StubService::Battery => "battery",
            StubService::SceneSensors => "scene_sensors",
            StubService::TextInput => "text_input",
            StubService::Camera => "camera",
            StubService::Source => "source",
        }
    }

    /// Номер службы в таблице счётчиков (порядок [`Self::ALL`]).
    fn index(self) -> usize {
        // Порядок `ALL` совпадает с порядком вариантов; тест `all_services_have_distinct_indexes`
        // это закрепляет, поэтому поиск не может промахнуться.
        Self::ALL.iter().position(|service| *service == self).unwrap_or(0)
    }
}

/// Чем кончилось обращение, глазами журнала (отдельно от исхода трейта: у `CommandOutcome`
/// нет слов «не поддерживается» и «сделано»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StubOutcome {
    /// На ПК такого нет: заглушка честно отказала.
    Unsupported,
    /// Разрешение выдано (по политике заглушки).
    Granted,
    /// Разрешение отклонено (по политике заглушки).
    Denied,
    /// Запрос принят и передан дальше по-настоящему (подсказка в журнал, окно ввода инструменту).
    Accepted,
    /// Работа сделана по-настоящему (файл записан, черновик удалён).
    Done,
    /// Настоящая работа не удалась (ошибка ввода-вывода, событие не доставлено).
    Failed,
}

impl StubOutcome {
    /// Имя исхода в журнале.
    pub fn name(self) -> &'static str {
        match self {
            StubOutcome::Unsupported => "unsupported",
            StubOutcome::Granted => "granted",
            StubOutcome::Denied => "denied",
            StubOutcome::Accepted => "accepted",
            StubOutcome::Done => "done",
            StubOutcome::Failed => "failed",
        }
    }
}

/// Журнал не открылся.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("не удалось открыть журнал прогона {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Одна строка файла. Собирается через serde: в `detail` бывают кавычки и переводы строк.
#[derive(Serialize)]
struct JournalLine<'a> {
    seq: u64,
    t_ns: i64,
    service: &'static str,
    call: &'a str,
    detail: &'a str,
    outcome: &'static str,
}

/// Снимок счётчиков журнала.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalSnapshot {
    counts: [u64; StubService::ALL.len()],
    write_failures: u64,
}

impl JournalSnapshot {
    /// Сколько обращений к службе записано.
    pub fn count(&self, service: StubService) -> u64 {
        self.counts[service.index()]
    }

    /// Всего обращений ко всем службам.
    pub fn total(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// Сколько строк не удалось записать в файл.
    pub fn write_failures(&self) -> u64 {
        self.write_failures
    }

    /// Службы, к которым были обращения, с числом обращений (порядок [`StubService::ALL`]).
    pub fn touched_services(&self) -> Vec<(StubService, u64)> {
        StubService::ALL
            .iter()
            .map(|service| (*service, self.count(*service)))
            .filter(|(_, count)| *count > 0)
            .collect()
    }
}

/// Состояние под замком: номер, счётчики и приёмник строк меняются вместе.
struct JournalState {
    sink: Box<dyn Write + Send>,
    next_seq: u64,
    counts: [u64; StubService::ALL.len()],
    write_failures: u64,
}

struct JournalShared {
    clock: MonotonicReader,
    state: Mutex<JournalState>,
}

/// Журнал прогона. Дёшево клонируется: все клоны пишут в один файл и делят счётчики.
#[derive(Clone)]
pub struct RunJournal {
    shared: Arc<JournalShared>,
}

impl fmt::Debug for RunJournal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let snapshot = self.snapshot();
        formatter
            .debug_struct("RunJournal")
            .field("total", &snapshot.total())
            .field("write_failures", &snapshot.write_failures())
            .finish()
    }
}

impl RunJournal {
    /// Открывает (создаёт или дописывает) `platform-calls.jsonl` в папке прогона `run_dir`.
    pub fn open(run_dir: &Path, time: SharedTimeSource) -> Result<Self, JournalError> {
        let path = run_dir.join(JOURNAL_FILE_NAME);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| JournalError::Open { path, source })?;
        Ok(Self::from_writer(Box::new(file), time))
    }

    /// Журнал поверх любого приёмника строк (тесты подставляют отказывающий).
    pub(crate) fn from_writer(sink: Box<dyn Write + Send>, time: SharedTimeSource) -> Self {
        Self {
            shared: Arc::new(JournalShared {
                clock: MonotonicReader::new(time),
                state: Mutex::new(JournalState {
                    sink,
                    next_seq: 1,
                    counts: [0; StubService::ALL.len()],
                    write_failures: 0,
                }),
            }),
        }
    }

    /// Записывает обращение к службе: строка в файл и +1 к счётчику службы.
    ///
    /// `call` — имя вызванного метода (`"play"`), `detail` — аргументы словами.
    pub fn record(&self, service: StubService, call: &str, detail: &str, outcome: StubOutcome) {
        // Время берём до замка: часы не должны ждать запись на диск.
        let time: MonotonicNanos = self.shared.clock.now();
        let mut state = self.lock_state();
        let seq = state.next_seq;
        state.next_seq += 1;
        state.counts[service.index()] += 1;
        let line = JournalLine {
            seq,
            t_ns: time.as_nanos(),
            service: service.name(),
            call,
            detail,
            outcome: outcome.name(),
        };
        if let Err(reason) = write_line(&mut *state.sink, &line) {
            state.write_failures += 1;
            tracing::warn!(
                target: "desktop_platform::journal",
                seq,
                service = service.name(),
                call,
                %reason,
                "строка журнала прогона не записана"
            );
        }
    }

    /// Сколько обращений к службе записано.
    pub fn count(&self, service: StubService) -> u64 {
        self.lock_state().counts[service.index()]
    }

    /// Сколько строк не удалось записать в файл.
    pub fn write_failures(&self) -> u64 {
        self.lock_state().write_failures
    }

    /// Все счётчики одним согласованным снимком.
    pub fn snapshot(&self) -> JournalSnapshot {
        let state = self.lock_state();
        JournalSnapshot {
            counts: state.counts,
            write_failures: state.write_failures,
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, JournalState> {
        // Состояние — числа и приёмник; паника другого потока не оставляет его «полуобновлённым».
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Одна строка JSON + перевод строки, сразу сбрасывается: панель и агент читают файл вживую.
fn write_line(sink: &mut dyn Write, line: &JournalLine<'_>) -> Result<(), String> {
    let mut text = serde_json::to_string(line).map_err(|error| format!("сериализация: {error}"))?;
    text.push('\n');
    sink.write_all(text.as_bytes())
        .and_then(|()| sink.flush())
        .map_err(|error| format!("запись: {error}"))
}

#[cfg(test)]
#[path = "run_journal_tests.rs"]
mod tests;
