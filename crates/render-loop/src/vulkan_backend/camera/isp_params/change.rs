//! Что изменилось между двумя пересчётами параметров ISP одного потока (для журнала «чёрного ящика»).
//!
//! Владелец входов пересчёта — `StreamBoundState` (`isp_params.rs`): только он знает, какие поля `ResolvedInputs`
//! образуют ключ кэша, поэтому и разность считается здесь, а не в журнале (правило 1–2 `AGENTS.md`). Результат —
//! факт решения «пересчитать»: ничего в параметрах он не меняет и ничего не решает (E10).

use frame_journal::record::{ParamChange, ParamChangeSet};

use super::ResolvedInputs;

impl ResolvedInputs {
    /// Входы, отличающиеся от входов прежнего пересчёта потока `previous`.
    ///
    /// `None` — в потоке ещё не было ни одного пересчёта (первый кадр потока или поток начат заново): честный ответ
    /// «изменился поток», без перечисления всех остальных входов (их значения лежат в самой записи параметров).
    pub(super) fn changes_since(&self, previous: Option<&Self>) -> ParamChangeSet {
        let Some(previous) = previous else {
            return ParamChangeSet::empty().with(ParamChange::Stream);
        };
        // Каждая пара — «вход, изменился ли он»; порядок не важен: набор сам пишется в порядке `ParamChange::ALL`.
        [
            (ParamChange::White, self.white != previous.white),
            (
                ParamChange::Levels,
                self.dynamic_black_level != previous.dynamic_black_level
                    || self.dynamic_white_level != previous.dynamic_white_level,
            ),
            (ParamChange::Gamut, self.gamut != previous.gamut),
            (
                ParamChange::OutputProfile,
                self.output_profile != previous.output_profile,
            ),
            (ParamChange::ExposureGain, self.exposure_gain != previous.exposure_gain),
            // Вид сравнивается по значениям (как и ключ кэша), а не по указателю `Arc`.
            (ParamChange::Look, *self.look != *previous.look),
            (ParamChange::ToneBase, self.tone_base != previous.tone_base),
            (ParamChange::LensShading, self.lens_shading != previous.lens_shading),
        ]
        .into_iter()
        .filter_map(|(change, differs)| differs.then_some(change))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use isp_model::exposure::ExposureGain;
    use isp_model::image::DisplayGamut;
    use isp_model::lens_shading::LensShadingControl;
    use isp_model::output::OutputProfile;
    use isp_model::tone::base::ToneBase;
    use look_contract::LookSettings;

    use super::*;

    fn baseline() -> ResolvedInputs {
        ResolvedInputs {
            white: [0.3127, 0.3290],
            dynamic_black_level: Some([64.0; 4]),
            dynamic_white_level: Some(1023),
            gamut: DisplayGamut::DisplayP3,
            output_profile: OutputProfile::display_p3(),
            exposure_gain: ExposureGain::UNITY,
            lens_shading: LensShadingControl::default(),
            look: Arc::new(LookSettings::NEUTRAL),
            tone_base: ToneBase::Legacy,
        }
    }

    fn changed_names(previous: &ResolvedInputs, next: &ResolvedInputs) -> Vec<ParamChange> {
        next.changes_since(Some(previous)).iter().collect()
    }

    #[test]
    fn identical_inputs_change_nothing_and_a_missing_previous_means_a_new_stream() {
        let inputs = baseline();
        assert!(inputs.changes_since(Some(&baseline())).is_empty());
        assert_eq!(
            inputs.changes_since(None).iter().collect::<Vec<_>>(),
            vec![ParamChange::Stream]
        );
    }

    #[test]
    fn each_input_is_reported_under_its_own_name_and_only_that_one() {
        let base = baseline();
        let mut white = baseline();
        white.white = [0.35, 0.36];
        let mut levels = baseline();
        levels.dynamic_black_level = Some([65.0; 4]);
        let mut white_level = baseline();
        white_level.dynamic_white_level = Some(1000);
        let mut gamut = baseline();
        gamut.gamut = DisplayGamut::Srgb;
        let mut profile = baseline();
        profile.output_profile = OutputProfile::hdr_hlg_bt2020();
        let mut gain = baseline();
        gain.exposure_gain = ExposureGain::new(1.5).expect("подтяжка допустима");
        let mut tone = baseline();
        tone.tone_base = ToneBase::Agx(Default::default());
        let mut shading = baseline();
        shading.lens_shading = LensShadingControl::Disabled;
        assert_eq!(changed_names(&base, &white), vec![ParamChange::White]);
        assert_eq!(changed_names(&base, &levels), vec![ParamChange::Levels]);
        assert_eq!(changed_names(&base, &white_level), vec![ParamChange::Levels]);
        assert_eq!(changed_names(&base, &gamut), vec![ParamChange::Gamut]);
        assert_eq!(changed_names(&base, &profile), vec![ParamChange::OutputProfile]);
        assert_eq!(changed_names(&base, &gain), vec![ParamChange::ExposureGain]);
        assert_eq!(changed_names(&base, &tone), vec![ParamChange::ToneBase]);
        assert_eq!(changed_names(&base, &shading), vec![ParamChange::LensShading]);
    }

    #[test]
    fn several_changes_come_out_in_the_journal_order_and_a_repeated_look_with_equal_values_is_no_change() {
        let base = baseline();
        let mut next = baseline();
        next.white = [0.4, 0.4];
        next.exposure_gain = ExposureGain::new(2.0).expect("подтяжка допустима");
        // Тот же вид другим `Arc`: сравнение по значениям, изменения нет.
        next.look = Arc::new(LookSettings::NEUTRAL);
        assert_eq!(
            changed_names(&base, &next),
            vec![ParamChange::White, ParamChange::ExposureGain]
        );
    }
}
