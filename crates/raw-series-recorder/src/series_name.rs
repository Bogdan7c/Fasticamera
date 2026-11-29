//! Имя каталога серии: «ГГГГММДД-ЧЧММСС_cam<id>». Заметку о сцене владелец дописывает дома.

use std::path::{Path, PathBuf};

use camera_contract::ids::CameraId;
use raw_series::SeriesId;

use crate::ports::LocalDateTime;

/// Сколько серий в одну секунду на одну камеру различимо суффиксом «-2», «-3»… Больше — ошибка:
/// столько серий за секунду не снимают, это признак сломанных часов.
const MAX_SAME_SECOND_SERIES: u32 = 100;

/// Имя серии без проверки занятости.
pub(crate) fn series_name(moment: &LocalDateTime, camera: &CameraId) -> String {
    // В имени каталога только буквы, цифры и «_»: ID камеры — строка платформы.
    let camera_part: String = camera
        .as_str()
        .chars()
        .map(|symbol| if symbol.is_ascii_alphanumeric() { symbol } else { '_' })
        .collect();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}_cam{camera_part}",
        moment.year, moment.month, moment.day, moment.hour, moment.minute, moment.second
    )
}

/// Свободное имя в `root`: при совпадении (две серии в одну секунду) добавляет «-2», «-3»…
pub(crate) fn unused_series_location(root: &Path, base_name: &str) -> Option<(SeriesId, PathBuf)> {
    (1..=MAX_SAME_SECOND_SERIES).find_map(|attempt| {
        let name = if attempt == 1 {
            base_name.to_owned()
        } else {
            format!("{base_name}-{attempt}")
        };
        let directory = root.join(&name);
        (!directory.exists()).then_some((SeriesId(name), directory))
    })
}

#[cfg(test)]
mod tests {
    use camera_contract::fixtures::camera_id;

    use super::*;

    const MOMENT: LocalDateTime = LocalDateTime {
        year: 2026,
        month: 11,
        day: 29,
        hour: 9,
        minute: 5,
        second: 7,
    };

    #[test]
    fn name_has_date_time_and_camera() {
        assert_eq!(series_name(&MOMENT, &camera_id("2")), "20261129-090507_cam2");
    }

    #[test]
    fn camera_id_is_made_filesystem_safe() {
        assert_eq!(series_name(&MOMENT, &camera_id("a/b c")), "20261129-090507_cama_b_c");
    }

    #[test]
    fn taken_name_gets_a_numeric_suffix() {
        let root = std::env::temp_dir().join(format!("series-name-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("s")).expect("каталог");
        std::fs::create_dir_all(root.join("s-2")).expect("каталог");
        let (id, directory) = unused_series_location(&root, "s").expect("свободное имя есть");
        assert_eq!(id, SeriesId("s-3".to_owned()));
        assert_eq!(directory, root.join("s-3"));
        std::fs::remove_dir_all(&root).expect("уборка");
    }
}
