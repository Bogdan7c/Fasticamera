//! Какие поля строки журнала — замеры настоящего времени и между двумя прогонами одной сцены совпадать не обязаны
//! (`sim-10`).
//!
//! # Инвариант
//! Всё, чего нет в [`MEASURED_FIELDS`], обязано совпасть побитово, включая `t` и `n`: в пошаговом режиме часы двигает
//! водитель и работает один поток, поэтому метки и номера одинаковы. Таблица живёт рядом со словарём записей: новое
//! поле-замер добавляется здесь же, где добавляется само поле.
//!
//! # Чего здесь нет нарочно
//! Всё, что может быть решением: `slot`, `present_id`, `queue_depth`, `queued_frames`, `*_in_flight`, `*_held`,
//! `target_ns`, `desired_ns`, счётчики, `instance`, исходы. Замер не скрывает и факта измерения: значение заменяется
//! меткой, а присутствие поля по-прежнему сравнивается (например, «шумодав в этом шаге не работал»).

use serde_json::Value;

/// Чем [`mask_measured`] заменяет значение замера: в настоящем журнале такой строки нет.
pub const MEASURED_PLACEHOLDER: &str = "<замер>";

/// Одно поле-замер: в какой строке оно лежит и почему не обязано совпадать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredField {
    /// Значение поля `k` строки.
    pub kind: &'static str,
    /// Значение поля `event`, если поле принадлежит одному событию.
    pub event: Option<&'static str>,
    /// Путь к полю; вложенность — через точку.
    pub path: &'static str,
    /// Почему значение зависит от настоящего времени.
    pub reason: &'static str,
}

const STEP_CPU: &str = "длительность на процессоре ПК, меряется по настоящим часам";
const STEP_GPU: &str = "длительность на видеокарте по её собственным меткам времени";
const HINT: &str = "фактическая длительность шага, ушедшая в подсказку системе";
const ENCODER: &str = "ожидание или длительность в потоке кодера, настоящее время";
const ENCODER_MOMENT: &str = "момент, который поток кодера или записи читает по настоящим часам";
const MUXER: &str = "ожидание замка или длительность записи на диск";
const WALL: &str = "настенные часы на момент старта записи";
const WALL_NAME: &str = "имя, составленное из даты и времени настенных часов";

const fn field(kind: &'static str, path: &'static str, reason: &'static str) -> MeasuredField {
    MeasuredField {
        kind,
        event: None,
        path,
        reason,
    }
}

/// Все поля-замеры журнала.
pub const MEASURED_FIELDS: &[MeasuredField] = &[
    field("header", "started_unix_ms", WALL),
    field("header", "video.file_name", WALL_NAME),
    field("header", "scene.scene_id", WALL_NAME),
    MeasuredField {
        kind: "event",
        event: Some("scene_started"),
        path: "scene_id",
        reason: WALL_NAME,
    },
    field("video_step", "wait_ns", STEP_CPU),
    field("video_step", "cpu_ns", STEP_CPU),
    field("video_step_gpu", "gpu_total_ns", STEP_GPU),
    field("video_step_gpu", "denoise_align_ns", STEP_GPU),
    field("video_step_gpu", "isp_warp_ns", STEP_GPU),
    field("video_step_gpu", "encoder_compose_ns", STEP_GPU),
    field("video_step_cpu", "collect_ns", STEP_CPU),
    field("video_step_cpu", "prepare_ns", STEP_CPU),
    field("video_step_cpu", "record_ns", STEP_CPU),
    field("video_step_cpu", "encoder_ns", STEP_CPU),
    field("video_step_cpu", "submit_ns", STEP_CPU),
    field("video_step_cpu", "finish_ns", STEP_CPU),
    field("performance_hint", "actual_ns", HINT),
    field("performance_hint", "cpu_ns", HINT),
    field("performance_hint", "gpu_ns", HINT),
    field("encoder_present", "present_call_ns", ENCODER),
    field("encoder_output", "dequeued_ns", ENCODER_MOMENT),
    field("encoder_output", "dequeue_wait_ns", ENCODER),
    field("encoder_output", "busy_ns", ENCODER),
    field("encoder_output", "release_ns", ENCODER),
    field("encoder_output", "handoff_wait_ns", ENCODER),
    field("muxer_write", "lock_wait_ns", MUXER),
    field("muxer_write", "write_start_ns", ENCODER_MOMENT),
    field("muxer_write", "write_ns", MUXER),
    field(
        "screen_presented",
        "actual_ns",
        "реальный момент показа, который сообщает оконная система",
    ),
];

/// Заменяет значения замеров строки журнала на [`MEASURED_PLACEHOLDER`]. Отсутствующее поле не появляется.
pub fn mask_measured(line: &mut Value) {
    let Some(kind) = line.get("k").and_then(Value::as_str) else {
        return;
    };
    let event = line.get("event").and_then(Value::as_str);
    // Сначала отбираются записи таблицы: `kind` и `event` заимствуют строку, которую дальше меняем.
    let matching: Vec<&MeasuredField> = MEASURED_FIELDS
        .iter()
        .filter(|entry| entry.kind == kind && (entry.event.is_none() || entry.event == event))
        .collect();
    for entry in matching {
        let found = entry
            .path
            .split('.')
            .try_fold(&mut *line, |node, key| node.get_mut(key));
        if let Some(value) = found {
            *value = Value::from(MEASURED_PLACEHOLDER);
        }
    }
}
