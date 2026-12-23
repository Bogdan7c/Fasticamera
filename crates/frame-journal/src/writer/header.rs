//! Заголовок журнала (`k = "header"`): первая строка файла.

use serde::Serialize;

use crate::config::JournalConfig;
use crate::record::ThermalLevel;
use crate::recording::{
    AppInfo, DeviceInfo, PerformanceHintMode, PowerAtStart, SettingsSnapshot, SimulatorRun, VideoInfo,
};
use crate::summary::JournalSummaryGrid;

/// Версия схемы файла. Менять нельзя без решения владельца плана.
///
/// Схема 3 (sim-05, E134): у каждой строки, кроме `header` и `footer`, появилось поле `n` — сквозной номер записи
/// (атомарный счётчик приёмника, общий для всех полос и файлов), и дыра в номерах внутри файла стала потерянной записью.
/// Вместе с ним в схему вошли поля потерь (`journal_records_lost` называет номера и кадры потерянных записей), `app.revision` в заголовке и
/// записи-входы с привязкой к кадру (`after`, `cause`). Новые ВИДЫ записей-входов (`settings_change`, `settings_state`,
/// `look_recipe`, `sensor_delivery`, действие `lens_intent`) версию не растят — как и раньше новые виды не росли ею.
///
/// Схема 2 (sim-04): заголовок получил вид записи `mode = "scene"` с блоком `scene` вместо `video`, а словарь — события
/// сцены (`scene_started`, `scene_warm_up_ended`, `scene_frame_not_recorded`, `scene_frames_discarded`, `scene_ended`,
/// `memory_reset`) и причину
/// сброса шумодава `scene_start`. Новые ВИДЫ событий версию не растят (так же добавлялись записи слоёв): в sim-04c —
/// `scene_stream_changed`, `scene_stream_ended` и действие `camera_stream_restart`. Записи видео остались прежними; инструмент на ПК читает схемы 1 и 2.
pub const SCHEMA_VERSION: u32 = 3;

/// Вид записи в заголовке (`header.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HeaderMode {
    Video,
    Scene,
    /// Прогон на ПК без видео (`sim-10`): на телефоне не бывает, версия схемы та же.
    Run,
}

/// Блок `header.scene`: только у записи сцены.
#[derive(Debug, Serialize)]
pub(crate) struct SceneHeader<'a> {
    pub scene_id: &'a str,
}

/// Блок `header.app`: версия и тип сборки, а с схемы 3 ещё и ревизия сборки (git), если она известна.
#[derive(Debug, Serialize)]
pub(crate) struct HeaderApp<'a> {
    pub version: &'a str,
    pub build_type: &'a str,
    /// Ревизия сборки; приложение собрано без неё — поле не пишется.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<&'a str>,
}

impl<'a> HeaderApp<'a> {
    pub(crate) fn new(app: &'a AppInfo, revision: Option<&'a str>) -> Self {
        Self {
            version: &app.version,
            build_type: &app.build_type,
            revision,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Header<'a> {
    pub k: &'static str,
    pub schema: u32,
    pub app: HeaderApp<'a>,
    /// Прогон симулятора; на телефоне ключа нет (схема не меняется).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulator: Option<&'a SimulatorRun>,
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
    /// Версия набора «время железа» (sim-11, [`crate::record::PACE_RECORDS_VERSION`]): схему не меняет, читатели
    /// терпят отсутствие.
    pub pace_records: u32,
}
