//! Заголовок журнала (`k = "header"`): первая строка файла.

use serde::Serialize;

use crate::config::JournalConfig;
use crate::record::ThermalLevel;
use crate::recording::{AppInfo, DeviceInfo, PerformanceHintMode, PowerAtStart, SettingsSnapshot, VideoInfo};
use crate::summary::JournalSummaryGrid;

/// Версия схемы файла. Менять нельзя без решения владельца плана.
///
/// Схема 2 (sim-04): заголовок получил вид записи `mode = "scene"` с блоком `scene` вместо `video`, а словарь — события
/// сцены (`scene_started`, `scene_warm_up_ended`, `scene_frame_not_recorded`, `scene_frames_discarded`, `scene_ended`,
/// `memory_reset`) и причину
/// сброса шумодава `scene_start`. Новые ВИДЫ событий версию не растят (так же добавлялись записи слоёв): в sim-04c —
/// `scene_stream_changed`, `scene_stream_ended` и действие `camera_stream_restart`. Записи видео остались прежними; инструмент на ПК читает схемы 1 и 2.
pub(crate) const SCHEMA_VERSION: u32 = 2;

/// Вид записи в заголовке (`header.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HeaderMode {
    Video,
    Scene,
}

/// Блок `header.scene`: только у записи сцены.
#[derive(Debug, Serialize)]
pub(crate) struct SceneHeader<'a> {
    pub scene_id: &'a str,
}

#[derive(Debug, Serialize)]
pub(crate) struct Header<'a> {
    pub k: &'static str,
    pub schema: u32,
    pub app: &'a AppInfo,
    pub device: &'a DeviceInfo,
    pub mode: HeaderMode,
    /// Описание видеофайла; только у записи видео (место и порядок ключа у видео прежние).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<&'a VideoInfo>,
    /// Описание сцены; только у записи сцены.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneHeader<'a>>,
    /// Имена слоёв, включённых на эту запись (E14); основа не числится.
    pub layers: Vec<&'static str>,
    /// Сетка зон сводок шейдеров, зафиксированная на эту запись (дополнение схемы 1: версия не меняется).
    pub summary_grid: JournalSummaryGrid,
    /// Пишется ли полная сетка искажения стабилизатора (`stab_grid`, FR30, E14). Действующее значение, а не
    /// сырое желание: `true` только если на эту запись включён и слой `stabilization`, и полная сетка. Инструмент на
    /// ПК по нему знает, что строки `stab_grid` ожидаются, а их отсутствие — потеря.
    pub stab_full_grid: bool,
    pub config: &'a JournalConfig,
    pub started_ns: u64,
    /// Время по настенным часам; нет, если часы показывают время до 1970 года.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_unix_ms: Option<u64>,
    /// Сколько первых строк после заголовка пришло из предыстории.
    pub prehistory_records: u64,
    pub settings: &'a SettingsSnapshot,
    /// Уровень нагрева на старте записи; нет — показаний ещё не было, поле не пишется.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_at_start: Option<ThermalLevel>,
    /// Питание на старте записи; нет — показаний ещё не было, поле не пишется.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_at_start: Option<PowerAtStart>,
    /// Режим подсказки системе на эту запись; нет — приложение не сообщило, поле не пишется.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub performance_hint: Option<PerformanceHintMode>,
}
