//! Отложенный дубль кадра фронтальной камеры в файле 50/60 (D1 §3, правка FixB2 #11).
//!
//! # Почему дубль откладывается
//! Фронтальная камера (30 к/с) в файле 60 к/с пишется дважды: метка кадра `pts` и дубль `pts + период файла`. Решать,
//! нужен ли дубль, по интервалу ПРОШЛОГО кадра нельзя: если HAL выдал следующий живой кадр раньше `pts + период`
//! (всплеск после простоя), дубль занял бы слот и живой кадр был бы отброшен охраной монотонности — файл терял бы
//! настоящий кадр ради копии.
//!
//! Это правило действует на пути с переносом (копия прошлого полного кадра). Прямой шаг (без копии кадра) пишет дубль
//! ТЕКУЩЕГО кадра второй картинкой кодера в том же проходе ISP ([`FrontDuplicates::take_planned`]): картинку swapchain,
//! в которую уже записали, потом не вернуть, поэтому отложить такой дубль без копии нельзя.
//! Чтобы дубль не стоил живого кадра, прямой шаг ПЕРЕД записью спрашивает у очереди видоискателя метку следующего
//! живого кадра ([`FrontDuplicates::give_planned_to_live_frame`] через `EncoderFeed::settle_planned_duplicate`):
//! если он уже лежит в очереди раньше слота дубля, дубль не пишется и считается (`collided_with_live_frame`),
//! живой кадр идёт в файл. Кадр, которого в очереди ещё нет, дубль не отменяет: дубль встаёт вторым изображением.
//!
//! Поэтому после записи основного кадра дубль только ПОМНИТСЯ ([`FrontDuplicates::remember_after_primary`]) и
//! решается на следующем живом кадре, когда его метка известна: дубль пишется, только если его слот раньше метки
//! следующего кадра не меньше чем на минимальный зазор ([`FrontDuplicates::owed_before`]). Иначе слот отдан живому кадру, дубль не пишется и
//! считается (`collided_with_live_frame`). Дубль, у которого следующего живого кадра не будет (стоп, переворот,
//! пропущенный кадр), тоже считается (`unwritten_without_next_frame`) — ни один не исчезает молча.

/// Счётчики дублей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vulkan_backend::camera) struct DuplicateCounters {
    /// Дубль не записан: следующий живой кадр пришёл раньше слота дубля (слот отдан живому кадру).
    pub collided_with_live_frame: u64,
    /// Дубль не записан: следующего живого кадра в этом файле не было (стоп, переворот, пауза, пропуск кадра).
    pub unwritten_without_next_frame: u64,
}

/// Владелец очереди «должен дубль» одного подключения кодера.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct FrontDuplicates {
    /// Слот дубля основного кадра, который сейчас планируется (ещё не поставлен в кодер).
    planned_pts_ns: Option<i64>,
    /// Слот дубля уже записанного основного кадра: решается на следующем живом кадре.
    pending_pts_ns: Option<i64>,
    counters: DuplicateCounters,
}

impl FrontDuplicates {
    /// Счётчики.
    pub(in crate::vulkan_backend::camera) fn counters(&self) -> DuplicateCounters {
        self.counters
    }

    /// Запланирован ли дубль для кадра, который записывается сейчас (прямой шаг пишет его второй картинкой кодера).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn is_planned(&self) -> bool {
        self.planned_pts_ns.is_some()
    }

    /// Есть ли дубль, который ждёт следующего живого кадра.
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn is_pending(&self) -> bool {
        self.pending_pts_ns.is_some()
    }

    /// Следующий живой кадр с меткой `next_primary_pts_ns` будет записан: решает судьбу ждущего дубля. `Some(pts)` —
    /// слот дубля раньше метки живого кадра не меньше чем на `min_gap_ns` ([`super::sample_gap::min_copy_gap_ns`]),
    /// дубль пишется ДО него. Ближе — слот отдан живому кадру: два сэмпла вплотную сливаются в одну ячейку
    /// кадровой сетки декодера, а двигать живой кадр нельзя.
    pub(in crate::vulkan_backend::camera) fn owed_before(
        &mut self,
        next_primary_pts_ns: i64,
        min_gap_ns: i64,
    ) -> Option<i64> {
        self.planned_pts_ns = None;
        let pending = self.pending_pts_ns.take()?;
        if pending.saturating_add(min_gap_ns) <= next_primary_pts_ns {
            return Some(pending);
        }
        self.counters.collided_with_live_frame += 1;
        None
    }

    /// Планирует дубль для основного кадра, который сейчас записывается (`None` — дубль не нужен).
    pub(in crate::vulkan_backend::camera) fn plan(&mut self, duplicate_pts_ns: Option<i64>) {
        self.planned_pts_ns = duplicate_pts_ns;
    }

    /// Метка запланированного дубля, без изменения состояния.
    pub(in crate::vulkan_backend::camera) fn planned_pts_ns(&self) -> Option<i64> {
        self.planned_pts_ns
    }

    /// Запланированный дубль отдан живому кадру, который уже лежит в очереди раньше его слота: дубль не пишется и
    /// считается (`collided_with_live_frame`), обещание снято.
    pub(in crate::vulkan_backend::camera) fn give_planned_to_live_frame(&mut self) {
        if self.planned_pts_ns.take().is_some() {
            self.counters.collided_with_live_frame += 1;
        }
    }

    /// Забирает метку запланированного дубля (его пишет тот же шаг второй картинкой кодера, без ожидания).
    pub(in crate::vulkan_backend::camera) fn take_planned(&mut self) -> Option<i64> {
        self.planned_pts_ns.take()
    }

    /// Основной кадр поставлен в кодер: его дубль ждёт следующего живого кадра.
    pub(in crate::vulkan_backend::camera) fn remember_after_primary(&mut self) {
        self.pending_pts_ns = self.planned_pts_ns.take();
    }

    /// Основной кадр в кодер не попал (занят, отказ): дубля не будет — его слот не обещан.
    pub(in crate::vulkan_backend::camera) fn forget_planned(&mut self) {
        self.planned_pts_ns = None;
    }

    /// Следующего живого кадра не будет (кадр пропущен окном, стоп, переворот, закрытие): ждущий дубль считается.
    pub(in crate::vulkan_backend::camera) fn abandon_pending(&mut self) {
        self.planned_pts_ns = None;
        if self.pending_pts_ns.take().is_some() {
            self.counters.unwritten_without_next_frame += 1;
        }
    }
}
