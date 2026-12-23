//! Что такое «система» сверки: какие записи в неё входят, как они привязываются к кадру и каким слоем журнала
//! пишутся. Новая запись порта добавляется сюда, а не в сравнение.

use std::collections::BTreeSet;

use super::journal::{SUMS_KIND_PREFIX, SideLog};
use super::stages::layer_of;

/// Как запись привязана к кадру.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Binding {
    /// Ключ кадра в самой записи.
    Frame,
    /// Ключ есть, но пишется только при смене: на кадре действует последняя запись не позже него.
    FrameState,
    /// Ключа нет, пишется при смене: действует последняя запись, отданная до прихода следующего кадра.
    OrderState,
    /// События, названные замером-источником (`source.measured_sensor_ns`): принадлежат кадру замера и внутри
    /// кадра упорядочены по линии камеры. Порядок отдачи у сторон разный — рендер отстаёт от камеры на разное число
    /// кадров. Записи начала журнала и включения слоя и записи без известного замера стоят по порядку отдачи.
    MeasuredEvents,
}

/// Вид записи и его привязка.
#[derive(Debug, Clone)]
pub(super) struct KindSpec {
    pub(super) kind: String,
    pub(super) binding: Binding,
}

/// Система сверки.
#[derive(Debug, Clone)]
pub(super) struct SystemSpec {
    /// Имя в отчёте и в файле допусков.
    pub(super) name: String,
    /// Слой журнала, без которого записей нет; `None` — основа или слой заранее неизвестен.
    pub(super) layer: Option<&'static str>,
    pub(super) kinds: Vec<KindSpec>,
}

/// Имя системы темпа: у неё свои правила (она сравнивает и кадры, обработанные одной стороной).
pub(super) const TEMPO: &str = "tempo";

fn system(name: &str, layer: Option<&'static str>, kinds: &[(&str, Binding)]) -> SystemSpec {
    SystemSpec {
        name: name.to_owned(),
        layer,
        kinds: kinds
            .iter()
            .map(|(kind, binding)| KindSpec {
                kind: (*kind).to_owned(),
                binding: *binding,
            })
            .collect(),
    }
}

/// Какие системы сверять.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemSelection {
    /// Все обязательные и всё, что ещё встретилось в журналах.
    All,
    /// Только названные (`--systems`). Темп сверяется всегда: кадры, обработанные одной стороной, остальные системы
    /// пропускают и называет их только он.
    Only(Vec<String>),
}

impl SystemSelection {
    fn includes(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(names) => name == TEMPO || names.iter().any(|named| named == name),
        }
    }

    /// Первое названное имя, которого нет среди обязательных `required`.
    pub(super) fn unknown_name<'name>(&'name self, required: &[String]) -> Option<&'name str> {
        match self {
            Self::All => None,
            Self::Only(names) => names.iter().find(|name| !required.contains(name)).map(String::as_str),
        }
    }

    /// Обязательные системы, которые этот выбор исключает.
    pub(super) fn excluded(&self, required: &[String]) -> Vec<String> {
        required.iter().filter(|name| !self.includes(name)).cloned().collect()
    }
}

/// Запись темпа об опоздании ответов видеокарты.
pub(super) const ANSWERS_TAKEN: &str = "answers_taken";

/// Все системы: постоянные, обязательные стадии сводок (даже если их никто не писал — тогда «нечем сверять») и
/// стадии, встреченные хотя бы у одной стороны.
pub(super) fn all_systems(
    phone: &SideLog,
    port: &SideLog,
    required: &[String],
    selection: &SystemSelection,
) -> Vec<SystemSpec> {
    use Binding::{Frame, FrameState, MeasuredEvents, OrderState};
    let mut systems = vec![
        system(TEMPO, None, &[("video_step", Frame), (ANSWERS_TAKEN, Frame)]),
        system(
            "stabilization",
            Some("stabilization"),
            &[
                ("stab_input", Frame),
                ("stab_frame", Frame),
                ("stabilization_degraded", Frame),
            ],
        ),
        system(
            "denoise",
            Some("denoise"),
            &[
                ("denoise_frame", Frame),
                ("denoise_align", Frame),
                ("denoise_reset", Frame),
                ("denoise_gpu_reset", Frame),
            ],
        ),
        system(
            "exposure",
            Some("exposure"),
            &[
                ("ae_metering", Frame),
                ("ae_frame", Frame),
                ("ae_proposal_review", Frame),
                ("ae_request", MeasuredEvents),
            ],
        ),
        system(
            "white",
            Some("white"),
            &[("white_frame", Frame), ("white_state", OrderState)],
        ),
        system(
            "focus",
            Some("focus"),
            &[("focus_frame", Frame), ("focus_state", OrderState)],
        ),
        system("zoom_plan", Some("processing_zoom"), &[("zoom_plan", Frame)]),
        system(
            "processing_params",
            Some("processing_zoom"),
            &[("processing_params", FrameState)],
        ),
    ];
    let stages: BTreeSet<&str> = phone
        .records
        .iter()
        .chain(&port.records)
        .map(|record| record.kind.as_str())
        .chain(required.iter().map(String::as_str))
        .filter(|kind| kind.starts_with(SUMS_KIND_PREFIX))
        .collect();
    systems.extend(stages.into_iter().map(|kind| {
        let layer = kind.strip_prefix(SUMS_KIND_PREFIX).and_then(layer_of);
        system(kind, layer, &[(kind, Frame)])
    }));
    systems.retain(|system| selection.includes(&system.name));
    systems
}

/// Имя вида в путях полей: у всех стадий сводок правила общие.
pub(super) fn field_root(kind: &str) -> &str {
    if kind.starts_with(SUMS_KIND_PREFIX) {
        "shader_summary"
    } else {
        kind
    }
}
