//! Общие проверки тестов стадий временного слоя.

use denoise_model::KnobRange;

use crate::knob::KnobSpec;

/// Диапазон ручки стенда — тот же, что у модели (число в число после сужения до `f32`), и края с умолчанием
/// проходят проверку ручки стенда.
pub(crate) fn assert_spec_matches_model(spec: &KnobSpec, range: KnobRange) {
    assert_eq!(spec.min as f32, range.min, "{}: нижняя граница", spec.id);
    assert_eq!(spec.max as f32, range.max, "{}: верхняя граница", spec.id);
    assert_eq!(spec.default as f32, range.default, "{}: умолчание", spec.id);
    for value in [spec.min, spec.max, spec.default] {
        assert!(spec.check(value).is_ok(), "{}: {value}", spec.id);
    }
    assert_eq!(spec.validate(), Ok(()), "{}", spec.id);
}
