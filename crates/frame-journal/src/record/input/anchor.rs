//! Привязка входа к кадру (E135) и причина записи входа (E136).

use serde::{Deserialize, Serialize};

/// Ключ кадра входа: кадр (или ответ камеры), который ВЛАДЕЛЕЦ входа последним обработал в момент приёма входа
/// (образец E41). Шкала — время сенсора. Ставит его владелец входа, а не журнал: только он знает, какой кадр успел
/// обработать.
///
/// У владельцев без кадров (настройки, вид картинки) привязки нет: их место среди кадров читается по сквозному номеру
/// `n` относительно записей `camera_frame`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameAnchor {
    /// Время сенсора кадра, нс (BOOTTIME).
    pub sensor_ns: i64,
    /// Наш порядковый номер принятого кадра, если владельцу он известен.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// Номер кадра Camera2, если владельцу он известен.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_number: Option<i64>,
}

/// Почему запись-вход оказалась в журнале.
///
/// Вход пишется, когда он случился (`Command`, значение по умолчанию, в строку не пишется), либо владелец повторяет
/// состояние, действующее на начало нового файла журнала (`JournalFileStart`, E136): иначе вход, случившийся до начала
/// файла, потерялся бы для читателя этого файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputCause {
    /// Вход случился в момент записи строки.
    #[default]
    Command,
    /// Состояние в силе повторено в начале файла журнала.
    JournalFileStart,
}

impl InputCause {
    /// Умолчание: поле `cause` в строку не пишется.
    pub fn is_command(&self) -> bool {
        *self == Self::Command
    }
}
