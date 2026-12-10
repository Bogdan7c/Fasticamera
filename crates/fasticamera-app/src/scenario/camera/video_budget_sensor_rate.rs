//! Частота кадров сенсора ЗА ЗАПИСЬ для отчёта `video-budget` (сессия video 11a, пакет P3b).
//!
//! Раньше в отчёте стояла `measured_frames_per_second` движка: средняя частота по меткам сенсора за ВСЮ сессию
//! потока (с прогревом, превью до записи и паузами записи). Для записи это не то число: пауза и прогрев тянут его
//! вниз, а кадры, потерянные потоком рендера, он не видит вовсе. Теперь частота сенсора считается по окну записи.
//!
//! # Формула
//! * кадры сенсора записи = кадры файла − повторы (`front_doubled_frames`, `held_transition_frames`: в файле их
//!   больше, чем кадров сенсора) + потери кадров сенсора всех причин (`RecordingLosses::sensor_frames_lost`);
//!   заполнитель скрытого кадра стоит на метке настоящего кадра сенсора и в файле считается за него;
//! * окно записи = от метки сенсора первого кадра файла до метки ФАЙЛА (`pts`) последнего кадра, отданного кодеру.
//!   Метки файла уже без пауз (`pts = sensor_ts - paused_offset`), поэтому вычитать паузы второй раз нельзя: кадры
//!   паузы в файл и в потери не идут, и в окно они не входят сами;
//! * частота = `(кадры сенсора − 1) / окно`: N кадров покрывают N-1 интервалов.
//!
//! Кадры до границы старта (`before_start_frames`) в окно не входят по построению: окно начинается с первого кадра
//! файла. Настоящая частота потока 30 к/с даёт 30, а не 60 (кадры, которых камера не прислала, не прибавляются).
//! Потери рендера (кадр пришёл, но не попал в файл) частоту сенсора не снижают: они остаются в счётчиках потерь.
//! Потери вне окна (до первого кадра файла и после последнего) формула не отделяет: на длинной записи это доли кадра.

use super::video_budget_measurement::RecordingLosses;
use super::video_render_integrity::RenderRecordingIntegrity;

/// Частота кадров сенсора за запись, к/с. `None`: кадров меньше двух, меток нет или окно нулевое.
pub fn recording_sensor_fps(before: &RenderRecordingIntegrity, after: &RenderRecordingIntegrity) -> Option<f64> {
    let first_frame_ns = after.recording_start?.first_frame_sensor_ts_ns?;
    let last_frame_pts_ns = after.last_submitted_pts_ns?;
    let window_ns = last_frame_pts_ns
        .checked_sub(first_frame_ns)
        .filter(|window| *window > 0)?;
    let sensor_frames = RecordingLosses::between(before, after).sensor_frames_of_recording();
    let intervals = sensor_frames.checked_sub(1).filter(|intervals| *intervals > 0)?;
    Some(intervals as f64 / (window_ns as f64 / 1e9))
}

#[cfg(test)]
#[path = "video_budget_sensor_rate_tests.rs"]
mod tests;
