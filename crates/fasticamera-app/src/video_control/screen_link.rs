//! Связь службы видеозаписи с экраном: подключён он или снят, и как долго.
//!
//! Экран снимается и ставится заново целиком (рендер пересоздаёт поверхность, Activity пересоздаётся). Между
//! «снят» и «поставлен» проходят доли секунды, и воспринимать это как уход в фон нельзя: службе пришлось бы
//! снять взвод превью (вернуть камеру к базе, подтвердить рендер) и тут же взводить заново — видимое мигание
//! картинки. Поэтому снятый экран считается ушедшим только после льготного срока ([`ScreenLink::gone_after`]),
//! а до него служба держит и взвод, и желание снятого экрана: свежий экран заявит своё желание сам, а если оно
//! совпадёт со взведённым, перевзвод не отправит ничего ни камере, ни рендеру.

use std::time::{Duration, Instant};

/// Подключён ли к службе экран и с какого момента его нет.
#[derive(Debug, Clone, Copy)]
pub(super) struct ScreenLink {
    /// С какого момента экрана нет; `None` — экран подключён.
    detached_since: Option<Instant>,
    /// Сколько снятый экран ещё не считается ушедшим.
    grace: Duration,
}

impl ScreenLink {
    /// Связь с подключённым экраном и льготным сроком до признания его ушедшим.
    pub(super) fn attached(grace: Duration) -> Self {
        Self {
            detached_since: None,
            grace,
        }
    }

    /// Меняет льготный срок (ритм службы задан после создания драйвера).
    pub(super) fn set_grace(&mut self, grace: Duration) {
        self.grace = grace;
    }

    /// Рабочий поток увидел, подключён ли экран. Момент снятия запоминается один раз и не сдвигается повторными
    /// наблюдениями «всё ещё снят».
    pub(super) fn observe(&mut self, attached: bool, now: Instant) {
        match (attached, self.detached_since) {
            (true, _) => self.detached_since = None,
            (false, None) => self.detached_since = Some(now),
            (false, Some(_)) => {}
        }
    }

    /// Ушёл ли экран насовсем: снят и льготный срок вышел. Во время срока — `false` (идёт переустановка).
    pub(super) fn is_gone(&self, now: Instant) -> bool {
        self.gone_after().is_some_and(|deadline| now >= deadline)
    }

    /// Когда снятый экран будет признан ушедшим (`None` — экран подключён): к этому сроку службу надо разбудить.
    pub(super) fn gone_after(&self) -> Option<Instant> {
        self.detached_since.map(|since| since + self.grace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_millis(400);

    #[test]
    fn attached_screen_is_never_gone_and_has_no_deadline() {
        let link = ScreenLink::attached(GRACE);
        assert!(!link.is_gone(Instant::now() + Duration::from_secs(60)));
        assert_eq!(link.gone_after(), None);
    }

    #[test]
    fn detached_screen_is_gone_only_after_the_grace_and_the_moment_is_not_pushed_by_repeat_observations() {
        let start = Instant::now();
        let mut link = ScreenLink::attached(GRACE);
        link.observe(false, start);
        link.observe(false, start + Duration::from_millis(300));
        assert!(
            !link.is_gone(start + Duration::from_millis(399)),
            "переустановка ещё идёт"
        );
        assert!(
            link.is_gone(start + GRACE),
            "срок отсчитан от первого наблюдения снятия"
        );
        assert_eq!(link.gone_after(), Some(start + GRACE));
    }

    #[test]
    fn reattached_screen_cancels_the_departure_and_a_later_detach_starts_a_new_grace() {
        let start = Instant::now();
        let mut link = ScreenLink::attached(GRACE);
        link.observe(false, start);
        link.observe(true, start + Duration::from_millis(100));
        assert!(!link.is_gone(start + Duration::from_secs(5)));
        link.observe(false, start + Duration::from_secs(5));
        assert!(!link.is_gone(start + Duration::from_secs(5) + Duration::from_millis(399)));
        assert!(link.is_gone(start + Duration::from_secs(5) + GRACE));
    }
}
