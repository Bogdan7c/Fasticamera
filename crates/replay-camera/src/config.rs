//! Настройки проигрывателя. Все числа здесь, а не по коду.

use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::Duration;

use camera_source::EndOfMaterial;

use crate::services::ServicesConfig;

/// Настройки прогона камеры симулятора.
#[derive(Debug, Clone)]
pub struct ReplayConfig {
    /// Куда писать журнал прогона (`replay.jsonl`).
    pub run_journal_path: PathBuf,
    /// Ревизия сборки в заголовке журнала; `None` — сборка её не знает.
    pub build_revision: Option<String>,
    /// Через сколько после момента экспозиции кадр доходит до приложения. На телефоне это считывание плюс конвейер
    /// HAL; гироскоп за это время должен успеть прийти раньше своего кадра.
    pub delivery_delay: Duration,
    /// Потоки чтения кадров с диска.
    pub reader_threads: usize,
    /// На сколько кадров вперёд читать: чтобы медленный диск не срывал темп.
    pub read_ahead_frames: usize,
    /// Буферы сверх плана потока и упреждения: кадр, ждущий fence, и читаемый прямо сейчас.
    pub spare_buffers: usize,
    /// Подача отстаёт, если кадр опоздал больше чем на столько периодов кадра.
    pub lag_threshold_frames: u32,
    /// Сколько отставать подряд, прежде чем поставить пометку темпа.
    pub lag_notice_after: Duration,
    /// Приложение не забирает кадры дольше этого — поток начинается заново с того же места (пометка «темп»).
    pub stall_restart: Duration,
    /// Сколько раз подряд пробовать начать новый поток кадров, прежде чем объявить камеру сломанной (не меньше 1).
    pub restart_attempts: u32,
    /// Шаг ожидания, когда ждать приходится не сигнала, а состояния (место в очереди, буфер, fence).
    pub wait_step: Duration,
    /// Сколько ждать fence-ов при остановке бэкенда, прежде чем оставить буфер утёкшим.
    pub fence_drain_timeout: Duration,
    /// Сколько строк журнала может ждать потока записи; сверх этого строки теряются со счётом.
    pub journal_queue_lines: usize,
    /// Сколько тёплых камер держать одновременно (у телефона — одна).
    pub standby_capacity: usize,
    /// Что делать в конце сцены (решение владельца: по умолчанию повтор).
    pub at_end: EndOfMaterial,
    /// Шаги датчиков и звука сцены.
    pub services: ServicesConfig,
    /// За сколько до первой метки сцены начинаются часы: время на сборку приложения. Если запуск займёт дольше, сдвиг
    /// меток станет положительным (виден в журнале: `pc_ns` больше `scene_ns`).
    pub clock_lead_in: Duration,
    /// Самый долгий настоящий сон ждущего срока по часам сцены: за это время замечается смена темпа и заморозка.
    pub clock_recheck_step: Duration,
    /// Искусственная задержка чтения каждого кадра: режим помех проверки детерминизма. Обычно ноль.
    pub read_delay: Duration,
    /// Пошаговый прогон: сколько настоящего времени ждать возврата буферов по fence, прежде чем назвать прогон
    /// несравнимым. Страховка от зависания, на исправный прогон не влияет.
    pub stepped_wait_limit: Duration,
    /// Пределы множителя скорости: медленнее — кадров не дождаться, быстрее — диск и видеокарта всё равно не успеют
    /// (для «как можно быстрее» есть предельный темп).
    pub speed_limits: RangeInclusive<f64>,
}

impl ReplayConfig {
    /// Настройки по умолчанию с журналом по этому пути.
    pub fn new(run_journal_path: impl Into<PathBuf>) -> Self {
        Self {
            run_journal_path: run_journal_path.into(),
            build_revision: None,
            delivery_delay: Duration::from_millis(40),
            reader_threads: 4,
            read_ahead_frames: 8,
            spare_buffers: 2,
            lag_threshold_frames: 1,
            lag_notice_after: Duration::from_millis(500),
            stall_restart: Duration::from_secs(1),
            restart_attempts: 3,
            wait_step: Duration::from_millis(2),
            fence_drain_timeout: Duration::from_millis(500),
            journal_queue_lines: 8192,
            standby_capacity: 1,
            at_end: EndOfMaterial::Repeat,
            services: ServicesConfig::default(),
            clock_lead_in: Duration::from_secs(5),
            clock_recheck_step: Duration::from_millis(5),
            read_delay: Duration::ZERO,
            stepped_wait_limit: Duration::from_secs(10),
            speed_limits: 0.05..=16.0,
        }
    }
}
