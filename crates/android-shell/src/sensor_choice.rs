//! Выбор датчика производителя из списка платформы по строковому типу.
//!
//! У одного строкового типа в списке `ASensorManager_getSensorList` может быть несколько датчиков
//! (обычный и «будящий» — `ASensor_isWakeUpSensor`). Выбор детерминирован: обычный раньше будящего,
//! при равенстве — первый в списке платформы. Нейтральная часть: правило проверяется на ПК, а
//! обход списка через NDK — в `android::sensor_thread`.

/// Что о датчике из списка нужно для выбора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensorCandidate {
    pub string_type: String,
    pub is_wake_up: bool,
}

/// Индекс подходящего датчика в списке `candidates`; `None` — датчика с таким строковым типом нет.
pub fn pick_by_string_type(candidates: &[SensorCandidate], wanted_string_type: &str) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.string_type == wanted_string_type)
        // `false < true`: обычный (не будящий) идёт раньше; `min_by_key` оставляет первый из равных.
        .min_by_key(|(_, candidate)| candidate.is_wake_up)
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(string_type: &str, is_wake_up: bool) -> SensorCandidate {
        SensorCandidate {
            string_type: string_type.to_owned(),
            is_wake_up,
        }
    }

    #[test]
    fn finds_the_sensor_by_its_string_type() {
        let list = [
            candidate("android.sensor.accelerometer", false),
            candidate("qti.sensor.light_rear", false),
            candidate("qti.sensor.rgb_rear", false),
        ];
        assert_eq!(pick_by_string_type(&list, "qti.sensor.rgb_rear"), Some(2));
    }

    #[test]
    fn absent_type_gives_none_and_partial_names_do_not_match() {
        let list = [candidate("qti.sensor.light_rear", false)];
        assert_eq!(pick_by_string_type(&list, "qti.sensor.light"), None);
        assert_eq!(pick_by_string_type(&list, "qti.sensor.spectral_rear"), None);
        assert_eq!(pick_by_string_type(&[], "anything"), None);
    }

    #[test]
    fn a_normal_sensor_wins_over_a_wake_up_one_regardless_of_list_order() {
        let wake_first = [
            candidate("qti.sensor.light_rear", true),
            candidate("qti.sensor.light_rear", false),
        ];
        assert_eq!(pick_by_string_type(&wake_first, "qti.sensor.light_rear"), Some(1));
        let wake_last = [
            candidate("qti.sensor.light_rear", false),
            candidate("qti.sensor.light_rear", true),
        ];
        assert_eq!(pick_by_string_type(&wake_last, "qti.sensor.light_rear"), Some(0));
    }

    #[test]
    fn equal_candidates_resolve_to_the_first_in_the_platform_list() {
        let list = [candidate("x", false), candidate("y", false), candidate("x", false)];
        assert_eq!(pick_by_string_type(&list, "x"), Some(0));
        let only_wake_up = [candidate("x", true), candidate("x", true)];
        assert_eq!(pick_by_string_type(&only_wake_up, "x"), Some(0));
    }
}
