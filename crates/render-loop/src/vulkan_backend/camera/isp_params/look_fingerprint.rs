//! Отпечаток вида, в силе у кэша параметров, — для записи `processing_params` «чёрного ящика».
//!
//! Владелец вида и модели основы — кэш (`recipe`), поэтому отпечаток считает он: журнал не лезёт в его поля. Это тот же
//! отпечаток `LookRecipe::fingerprint()`, что пишут строки лога вида (сессия 14o) и снимок, значит запись журнала
//! сверяется с логом текстом. Считается ТОЛЬКО по требованию (журнал зовёт его внутри `make` включённого слоя): копия
//! настроек вида и хеш на кадр не делаются.

use look_contract::LookRecipe;

use super::IspParamsCache;

impl IspParamsCache {
    /// Отпечаток рецепта вида (модель основы тона и все ручки), под который кэш считает параметры сейчас. Чистый факт
    /// для журнала (E10): параметры от него не зависят.
    pub fn look_fingerprint(&self) -> u64 {
        LookRecipe {
            base: self.tone_base_model(),
            settings: self.look().clone(),
        }
        .fingerprint()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use look_contract::{LookKnob, LookSettings, ToneBaseModel};

    use super::*;

    /// Отпечаток, посчитанный независимо от кэша: из рецепта, собранного тестом.
    fn expected(base: ToneBaseModel, settings: &LookSettings) -> u64 {
        LookRecipe {
            base,
            settings: settings.clone(),
        }
        .fingerprint()
    }

    #[test]
    fn the_fingerprint_follows_the_look_and_the_tone_base_model_and_equals_the_recipe_fingerprint() {
        let mut cache = IspParamsCache::default().with_tone_base_model(ToneBaseModel::Agx);
        assert_eq!(
            cache.look_fingerprint(),
            expected(ToneBaseModel::Agx, &LookSettings::NEUTRAL)
        );
        let mut warm = LookSettings::NEUTRAL;
        warm.contrast = LookKnob::new(0.5).expect("ручка в диапазоне");
        let before = cache.look_fingerprint();
        cache.set_look(Arc::new(warm.clone()));
        assert_eq!(cache.look_fingerprint(), expected(ToneBaseModel::Agx, &warm));
        assert_ne!(cache.look_fingerprint(), before, "смена ручки меняет отпечаток");
        cache.set_tone_base(ToneBaseModel::Aces);
        assert_eq!(cache.look_fingerprint(), expected(ToneBaseModel::Aces, &warm));
    }
}
