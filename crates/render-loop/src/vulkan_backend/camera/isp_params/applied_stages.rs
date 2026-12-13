//! Память о последнем названном наборе стадий ISP потока: из неё журнал «чёрного ящика» узнаёт «набор сменился».
//!
//! Набор стадий в параметры не входит (`isp_params.rs`: стадии выключаются константами шейдера и пересчёта не вызывают),
//! поэтому смену набора кэш не видит сам. Память лежит у потока (`StreamBoundState`): уход потока и новый паспорт стирают
//! её вместе с параметрами — прошлый набор принадлежал другому потоку. Это чистое наблюдение (E10): на выбор набора и на
//! параметры оно не влияет; сам набор для кадра решает сессия (`session/processing_journal.rs`).

use isp_vulkan::viewfinder::IspStageSet;

use super::IspParamsCache;

/// Как набор стадий нового кадра соотносится с прошлым названным набором потока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StageSetChange {
    /// В потоке набор называется впервые: смены нет (поток уже объявлен записью `stream`).
    FirstInStream,
    /// Тот же набор.
    Unchanged,
    /// Набор другой, чем у прошлого кадра потока.
    Changed,
}

/// Последний названный набор стадий потока.
#[derive(Debug, Default)]
pub(super) struct AppliedStagesMemory {
    last: Option<IspStageSet>,
}

impl AppliedStagesMemory {
    fn note(&mut self, set: IspStageSet) -> StageSetChange {
        match self.last.replace(set) {
            None => StageSetChange::FirstInStream,
            Some(previous) if previous == set => StageSetChange::Unchanged,
            Some(_) => StageSetChange::Changed,
        }
    }
}

impl IspParamsCache {
    /// Называет набор стадий очередного обработанного кадра потока и сообщает, как он соотносится с прошлым названным.
    /// `None` — у кэша нет потока (параметров нет, кадр не обрабатывается): ничего не запоминается.
    pub(in crate::vulkan_backend::camera) fn note_applied_stages(
        &mut self,
        set: IspStageSet,
    ) -> Option<StageSetChange> {
        self.bound.as_mut().map(|bound| bound.applied_stages.note(set))
    }
}

#[cfg(test)]
mod tests {
    use isp_vulkan::viewfinder::IspStage;

    use super::*;

    #[test]
    fn the_first_set_of_a_stream_is_no_change_a_repeat_is_none_and_a_different_set_is_a_change() {
        let mut memory = AppliedStagesMemory::default();
        let product = IspStageSet::ALL;
        let without_tone = product.without(IspStage::Tone);
        assert_eq!(memory.note(product), StageSetChange::FirstInStream);
        assert_eq!(memory.note(product), StageSetChange::Unchanged);
        assert_eq!(memory.note(without_tone), StageSetChange::Changed);
        assert_eq!(memory.note(without_tone), StageSetChange::Unchanged);
        // Возврат к прошлому набору — тоже смена (сравнивается с последним названным, а не с первым).
        assert_eq!(memory.note(product), StageSetChange::Changed);
    }

    #[test]
    fn a_cache_without_a_stream_remembers_nothing_and_a_new_stream_starts_with_a_first_set() {
        use super::super::tests::{DAYLIGHT, calibration, frame, plain, stream};
        use isp_model::image::DisplayGamut;

        let mut cache = IspParamsCache::default();
        assert_eq!(cache.note_applied_stages(IspStageSet::ALL), None, "потока нет");
        let first_stream = stream(calibration());
        cache.prepare(&frame(&first_stream, plain()), DAYLIGHT, DisplayGamut::Srgb);
        assert_eq!(
            cache.note_applied_stages(IspStageSet::ALL),
            Some(StageSetChange::FirstInStream)
        );
        assert_eq!(
            cache.note_applied_stages(IspStageSet::ALL),
            Some(StageSetChange::Unchanged)
        );
        // Уход потока стирает память вместе с параметрами.
        cache.forget_stream();
        assert_eq!(cache.note_applied_stages(IspStageSet::ALL), None);
        // Новый поток (другой паспорт): набор называется впервые, даже если он другой.
        let second_stream = stream(calibration());
        cache.prepare(&frame(&second_stream, plain()), DAYLIGHT, DisplayGamut::Srgb);
        assert_eq!(
            cache.note_applied_stages(IspStageSet::ALL.without(IspStage::Oetf)),
            Some(StageSetChange::FirstInStream)
        );
    }
}
