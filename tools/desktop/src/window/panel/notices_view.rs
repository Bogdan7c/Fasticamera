//! Пометки: чего сцена не исполнила, чего в ней нет и что с чем несравнимо. Только показ, на экран телефона не идут.

use camera_source::{Notice, NoticeKind};

/// Группы в порядке показа с заголовками простым языком. «Расхождения» настроек — последними: на настоящей сцене их
/// два десятка, и они не должны заслонять остальное.
const GROUPS: [(NoticeKind, &str); 5] = [
    (NoticeKind::NotFulfilled, "не исполнено"),
    (NoticeKind::Unavailable, "недоступно"),
    (NoticeKind::NotComparable, "несравнимо"),
    (NoticeKind::Pace, "темп"),
    (NoticeKind::Mismatch, "расхождения"),
];

/// Пометки по группам; пустых групп нет.
fn grouped(notices: &[Notice]) -> Vec<(NoticeKind, &'static str, Vec<&Notice>)> {
    GROUPS
        .iter()
        .map(|(kind, title)| {
            let lines: Vec<&Notice> = notices.iter().filter(|notice| notice.kind == *kind).collect();
            (*kind, *title, lines)
        })
        .filter(|(_, _, lines)| !lines.is_empty())
        .collect()
}

/// Рисует пометки.
pub fn show(ui: &mut egui::Ui, notices: &[Notice]) {
    if notices.is_empty() {
        ui.label("Пометок нет.");
        return;
    }
    ui.label("Пометки");
    for (kind, title, lines) in grouped(notices) {
        egui::CollapsingHeader::new(format!("{title}: {}", lines.len()))
            .id_salt(title)
            .default_open(kind != NoticeKind::Mismatch)
            .show(ui, |ui| {
                for notice in lines {
                    ui.add(egui::Label::new(&notice.text).wrap());
                }
            });
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use camera_source::NoticeKey;

    use super::*;

    #[test]
    fn notices_are_grouped_in_a_fixed_order_without_empty_groups() {
        let notice = |key: &str, kind| Notice {
            key: NoticeKey::new(key),
            kind,
            text: key.to_owned(),
        };
        let notices = [
            notice("d", NoticeKind::Mismatch),
            notice("a", NoticeKind::Pace),
            notice("b", NoticeKind::NotFulfilled),
            notice("c", NoticeKind::Pace),
        ];

        let groups = grouped(&notices);

        let shape: Vec<(&str, usize)> = groups.iter().map(|(_, title, lines)| (*title, lines.len())).collect();
        assert_eq!(shape, [("не исполнено", 1), ("темп", 2), ("расхождения", 1)]);
    }
}
