//! Заполнитель паузы кадров при перевороте `back ↔ front` во время записи (решение владельца Q1 = B).
//!
//! Холодное переоткрытие камеры длится 0,3–0,4 с без кадров. Чтобы в файле не было ни дыры, ни чёрного, кодер
//! получает мягко размытый последний кадр на сетке файла: слоты `last_pts + k·период`, которые уже «прошли» с
//! запасом в два периода (`<= сейчас − 2·период`). Заполнитель закрывается только записью ПЕРВОГО ЖИВОГО кадра
//! новой камеры (а не его приходом: за look-ahead стабилизатора кадр ещё не выход, и до выхода файл остался бы без
//! кадров). Как только первый кадр новой камеры пришёл, его метка известна: заполнитель дописывает ВСЕ слоты
//! раньше неё не меньше чем на минимальный зазор (без запаса в два периода; ближе слот слился бы с живым кадром), так что
//! между заполнителем и первым живым кадром нет дыры в метках. Константы размытия — те, что приняты в сессии 08.

/// Длительность плавного нарастания мягкого размытия (120 мс, принято в 08).
const BLUR_RAMP_NS: i64 = 120_000_000;
/// Максимальный радиус мягкого размытия удержанного кадра в `image_compositor.frag`.
const MAX_BLUR_PX: f32 = 10.0;
/// Радиус размытия кадра, который экран прячет, а файл получает заполнитель на его метке.
pub(in crate::vulkan_backend::camera) const HIDDEN_FRAME_BLUR_PX: f32 = MAX_BLUR_PX;
/// Предохранитель: дольше 2 с записи (паузы не в счёт) новая камера считается зависшей, заполнитель молчит.
const MAX_HOLD_NS: i64 = 2_000_000_000;
/// Слот заполнителя пишется, только когда он старше «сейчас» на столько периодов файла.
const DUE_LAG_PERIODS: i64 = 2;

/// Один кадр заполнителя: метка на сетке файла и радиус размытия.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vulkan_backend::camera) struct FillerSlot {
    /// Метка кадра кодера, нс.
    pub pts_ns: i64,
    /// Радиус мягкого размытия, px.
    pub blur_radius_px: f32,
}

/// Состояние заполнителя одного переворота.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct TransitionFiller {
    /// Когда поток ушёл, по часам записи (без пауз, см. `EncoderFeed::recording_clock_ns`); `None` — заполнитель не
    /// активен.
    inactive_since_ns: Option<i64>,
    /// Метка первого живого кадра новой камеры (когда он пришёл): слоты заполнителя — строго раньше неё.
    live_bound_pts_ns: Option<i64>,
}

impl TransitionFiller {
    /// Поток ушёл: начинается окно заполнителя (повторный уход окна не сдвигает).
    pub(in crate::vulkan_backend::camera) fn begin(&mut self, recording_now_ns: i64) {
        if self.inactive_since_ns.is_none() {
            self.inactive_since_ns = Some(recording_now_ns);
        }
        // Новый уход потока: прежняя граница относилась к потоку, которого уже нет.
        self.live_bound_pts_ns = None;
    }

    /// Записан живой кадр: заполнитель закончен.
    pub(in crate::vulkan_backend::camera) fn end(&mut self) {
        self.inactive_since_ns = None;
        self.live_bound_pts_ns = None;
    }

    /// Открыто ли окно заполнителя: поток ушёл, живого кадра новой камеры ещё не записано.
    pub(in crate::vulkan_backend::camera) fn is_open(&self) -> bool {
        self.inactive_since_ns.is_some()
    }

    /// Пришёл первый кадр новой камеры с меткой файла `pts_ns`: слоты заполнителя — строго раньше неё.
    /// Повторный вызов в том же окне границу не меняет.
    pub(in crate::vulkan_backend::camera) fn announce_first_live(&mut self, pts_ns: i64) {
        if self.is_open() && self.live_bound_pts_ns.is_none() {
            self.live_bound_pts_ns = Some(pts_ns);
        }
    }

    /// Граница известна (первый кадр новой камеры уже пришёл).
    pub(in crate::vulkan_backend::camera) fn has_live_bound(&self) -> bool {
        self.live_bound_pts_ns.is_some()
    }

    /// Активен ли заполнитель (поток ушёл, живого кадра ещё не было).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn is_active(&self) -> bool {
        self.inactive_since_ns.is_some()
    }

    /// Слоты сетки файла, которые пора записать: строго после `last_pts` и не новее `сейчас − 2·период`.
    pub(in crate::vulkan_backend::camera) fn due_slots(
        &self,
        last_pts_ns: i64,
        estimated_pts_now_ns: i64,
        period_ns: i64,
        min_gap_ns: i64,
        recording_now_ns: i64,
    ) -> Vec<FillerSlot> {
        let Some(since) = self.inactive_since_ns else {
            return Vec::new();
        };
        let elapsed = recording_now_ns.saturating_sub(since);
        if elapsed > MAX_HOLD_NS || period_ns <= 0 {
            return Vec::new();
        }
        // Метка первого живого кадра известна — пишем всё раньше неё не меньше чем на `min_gap_ns` (слот вплотную к
        // живому кадру слился бы с ним в одну ячейку кадровой сетки декодера); иначе — только слоты, прошедшие с
        // запасом в два периода (метка ещё не пришедшего кадра неизвестна).
        let newest_due = match self.live_bound_pts_ns {
            Some(bound) => bound.saturating_sub(min_gap_ns),
            None => estimated_pts_now_ns.saturating_sub(DUE_LAG_PERIODS.saturating_mul(period_ns)),
        };
        grid_slots(last_pts_ns, newest_due, period_ns, blur_for_elapsed(elapsed))
    }

    /// Слоты сетки файла строго после `last_pts` и не новее `through_pts_ns` — без запаса в два периода и без
    /// ожидания живого кадра. Для стопа при ушедшем потоке: кадров новой камеры не будет, слоты дописываются до
    /// границы стопа. Предохранитель [`MAX_HOLD_NS`] действует: зависшей камере слоты не пишутся.
    pub(in crate::vulkan_backend::camera) fn due_slots_through(
        &self,
        last_pts_ns: i64,
        through_pts_ns: i64,
        period_ns: i64,
        recording_now_ns: i64,
    ) -> Vec<FillerSlot> {
        let Some(since) = self.inactive_since_ns else {
            return Vec::new();
        };
        let elapsed = recording_now_ns.saturating_sub(since);
        if elapsed > MAX_HOLD_NS || period_ns <= 0 {
            return Vec::new();
        }
        grid_slots(last_pts_ns, through_pts_ns, period_ns, blur_for_elapsed(elapsed))
    }
}

/// Слоты `last_pts + k·период` для `k >= 1`, не новее `newest_due_ns`.
fn grid_slots(last_pts_ns: i64, newest_due_ns: i64, period_ns: i64, blur_radius_px: f32) -> Vec<FillerSlot> {
    let mut slots = Vec::new();
    let mut pts_ns = last_pts_ns.saturating_add(period_ns);
    while pts_ns <= newest_due_ns {
        slots.push(FillerSlot { pts_ns, blur_radius_px });
        pts_ns = pts_ns.saturating_add(period_ns);
    }
    slots
}

/// Плавное (smoothstep) нарастание размытия за [`BLUR_RAMP_NS`].
fn blur_for_elapsed(elapsed_ns: i64) -> f32 {
    let t = (elapsed_ns as f32 / BLUR_RAMP_NS as f32).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t) * MAX_BLUR_PX
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: i64 = 16_666_667;
    const MIN_GAP: i64 = PERIOD - 1_000;

    #[test]
    fn inactive_filler_emits_nothing() {
        let filler = TransitionFiller::default();
        assert!(filler.due_slots(0, 10 * PERIOD, PERIOD, MIN_GAP, 0).is_empty());
    }

    #[test]
    fn slots_follow_file_grid_and_lag_two_periods() {
        let mut filler = TransitionFiller::default();
        filler.begin(1_000);
        // «Сейчас» = last + 5 периодов: должны выйти слоты +1, +2, +3 (не новее сейчас − 2 периода).
        let slots = filler.due_slots(100, 100 + 5 * PERIOD, PERIOD, MIN_GAP, 1_000 + 60_000_000);
        let pts: Vec<i64> = slots.iter().map(|slot| slot.pts_ns).collect();
        assert_eq!(pts, vec![100 + PERIOD, 100 + 2 * PERIOD, 100 + 3 * PERIOD]);
        assert!(
            slots
                .iter()
                .all(|slot| slot.blur_radius_px > 0.0 && slot.blur_radius_px < MAX_BLUR_PX)
        );
    }

    #[test]
    fn blur_ramps_to_maximum_and_hold_has_a_limit() {
        let mut filler = TransitionFiller::default();
        filler.begin(0);
        let ramped = filler.due_slots(0, 10 * PERIOD, PERIOD, MIN_GAP, BLUR_RAMP_NS + 1);
        assert!((ramped[0].blur_radius_px - MAX_BLUR_PX).abs() < 1e-3);
        assert!(
            filler
                .due_slots(0, 10 * PERIOD, PERIOD, MIN_GAP, MAX_HOLD_NS + 1)
                .is_empty()
        );
        filler.end();
        assert!(!filler.is_active());
    }
}
