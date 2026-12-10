//! Слежение за местом записи видео: какой SAF-каталог перестал быть местом записи и потому больше не нужен.
//!
//! Постоянное право Android (`persistableUriPermission`) на каталог живёт, пока его не отпустят, а число таких
//! прав в системе ограничено. Выбрал пользователь новую папку, вернулся на `DCIM/Camera` — право прежней папки надо
//! отпустить. Какой каталог «прежний», знает только экран: платформа место записи не хранит. Поэтому модуль помнит
//! последнее увиденное место записи и на каждом новом снимке настроек сообщает, какой каталог из него выпал.
//!
//! Инварианты:
//! * на первом снимке «прежнего» места нет — ничего не отпускается (после перезапуска приложения старые права
//!   чужих каталогов этот модуль не знает и не трогает);
//! * отпускается только каталог, которого НЕТ в новом месте записи: смена `CustomSafFolder(X)` на
//!   `UsbOtgSaf(X)` (тот же каталог) право не отпускает;
//! * каталог отдаётся один раз: [`StorageWatch::take_unused_tree`] забирает его;
//! * каталог, который экран предложил владельцу настроек ([`StorageWatch::propose_tree`]), ждёт вердикта: принял —
//!   снимок с этим каталогом закрывает ожидание, отверг — [`StorageWatch::take_rejected_proposal`] отдаёт каталог
//!   на отпускание права (платформа право уже взяла в пикере, а места записи он не стал).

use video_contract::StorageDestination;

/// Каталог SAF, на который указывает место записи (`None` — штатный `DCIM/Camera` без SAF).
pub(crate) fn saf_tree_of(destination: &StorageDestination) -> Option<&str> {
    match destination {
        StorageDestination::CustomSafFolder(uri) | StorageDestination::UsbOtgSaf(uri) => Some(uri.as_str()),
        StorageDestination::DefaultMediaStore => None,
    }
}

/// Последнее увиденное место записи и каталог, право на который стало не нужным.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct StorageWatch {
    /// Место записи по последнему снимку; `None` — снимков ещё не было.
    last_seen: Option<StorageDestination>,
    /// Каталог, выпавший из места записи на последнем снимке, пока его не забрали.
    unused_tree: Option<String>,
    /// Каталог, который экран после удачного пикера предложил владельцу настроек и чей вердикт ещё не пришёл.
    proposed_tree: Option<String>,
}

impl StorageWatch {
    /// Учитывает место записи нового снимка настроек.
    pub(crate) fn observe(&mut self, destination: &StorageDestination) {
        // Владелец принял предложенный каталог (он теперь место записи): ждать вердикта больше нечего.
        if self.proposed_tree.as_deref() == saf_tree_of(destination) {
            self.proposed_tree = None;
        }
        let previous = self.last_seen.replace(destination.clone());
        let Some(previous) = previous else {
            return;
        };
        let Some(previous_tree) = saf_tree_of(&previous) else {
            return;
        };
        if saf_tree_of(destination) != Some(previous_tree) {
            self.unused_tree = Some(previous_tree.to_owned());
        }
    }

    /// Запоминает каталог, который экран предложил владельцу настроек местом записи; новое предложение заменяет
    /// прежнее (пикер один, предыдущее уже получило вердикт или потеряно вместе с ответом).
    pub(crate) fn propose_tree(&mut self, tree_uri: &str) {
        self.proposed_tree = Some(tree_uri.to_owned());
    }

    /// Владелец отверг смену места записи: отдаёт предложенный каталог (один раз), чтобы отпустить его право.
    /// `None` — предлагать было нечего или предложение уже принято снимком.
    pub(crate) fn take_rejected_proposal(&mut self) -> Option<String> {
        self.proposed_tree.take()
    }

    /// Каталог, право на который пора отпустить (отдаётся один раз).
    pub(crate) fn take_unused_tree(&mut self) -> Option<String> {
        self.unused_tree.take()
    }
}

#[cfg(test)]
mod tests {
    use video_contract::UriRef;

    use super::*;

    fn uri(text: &str) -> UriRef {
        UriRef::try_from(text.to_owned()).expect("адрес годится")
    }

    fn custom(text: &str) -> StorageDestination {
        StorageDestination::CustomSafFolder(uri(text))
    }

    fn usb(text: &str) -> StorageDestination {
        StorageDestination::UsbOtgSaf(uri(text))
    }

    #[test]
    fn the_first_snapshot_has_no_previous_tree_to_release() {
        let mut watch = StorageWatch::default();
        watch.observe(&custom("content://tree/x"));
        assert_eq!(watch.take_unused_tree(), None);
    }

    #[test]
    fn leaving_a_tree_for_the_media_store_releases_that_tree_once() {
        let mut watch = StorageWatch::default();
        watch.observe(&custom("content://tree/x"));
        watch.observe(&StorageDestination::DefaultMediaStore);
        assert_eq!(watch.take_unused_tree(), Some("content://tree/x".to_owned()));
        assert_eq!(watch.take_unused_tree(), None, "второй раз тот же каталог не отдаётся");
    }

    #[test]
    fn replacing_a_tree_with_another_releases_the_old_one() {
        let mut watch = StorageWatch::default();
        watch.observe(&custom("content://tree/x"));
        watch.observe(&usb("content://tree/y"));
        assert_eq!(watch.take_unused_tree(), Some("content://tree/x".to_owned()));
    }

    #[test]
    fn the_same_tree_under_another_kind_or_unchanged_releases_nothing() {
        let mut watch = StorageWatch::default();
        watch.observe(&custom("content://tree/x"));
        watch.observe(&custom("content://tree/x"));
        assert_eq!(watch.take_unused_tree(), None, "снимок без смены места");
        watch.observe(&usb("content://tree/x"));
        assert_eq!(watch.take_unused_tree(), None, "тот же каталог под другим видом");
    }

    #[test]
    fn a_rejected_proposal_is_handed_back_once_for_release() {
        let mut watch = StorageWatch::default();
        watch.observe(&StorageDestination::DefaultMediaStore);
        watch.propose_tree("content://tree/y");
        assert_eq!(watch.take_rejected_proposal(), Some("content://tree/y".to_owned()));
        assert_eq!(
            watch.take_rejected_proposal(),
            None,
            "второй раз тот же каталог не отдаётся"
        );
    }

    #[test]
    fn an_unrelated_snapshot_keeps_the_proposal_waiting_but_the_adopting_snapshot_closes_it() {
        let mut watch = StorageWatch::default();
        watch.observe(&StorageDestination::DefaultMediaStore);
        watch.propose_tree("content://tree/y");
        watch.observe(&StorageDestination::DefaultMediaStore);
        assert_eq!(
            watch.take_rejected_proposal(),
            Some("content://tree/y".to_owned()),
            "снимок по другой причине вердикта не заменяет"
        );

        watch.propose_tree("content://tree/y");
        watch.observe(&custom("content://tree/y"));
        assert_eq!(watch.take_rejected_proposal(), None, "каталог принят: отпускать нечего");
    }

    #[test]
    fn a_new_proposal_replaces_the_previous_one() {
        let mut watch = StorageWatch::default();
        watch.propose_tree("content://tree/x");
        watch.propose_tree("content://tree/y");
        assert_eq!(watch.take_rejected_proposal(), Some("content://tree/y".to_owned()));
    }

    #[test]
    fn leaving_the_media_store_has_nothing_to_release() {
        let mut watch = StorageWatch::default();
        watch.observe(&StorageDestination::DefaultMediaStore);
        watch.observe(&custom("content://tree/x"));
        assert_eq!(watch.take_unused_tree(), None);
    }
}
