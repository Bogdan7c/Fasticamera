//! Обращения приложения к заглушкам ПК оставляют записи в журнале прогона (E54, E156), а камера честно отвечает
//! «нет» с причиной: экран показывает «Camera unavailable», а не молчит.

use std::collections::BTreeMap;

use super::support::{DataDir, click, gpu_turn, journal_lines, launch_and_show, points, stop};

#[test]
fn every_platform_call_of_the_app_leaves_a_named_line_in_the_run_journal() {
    let _turn = gpu_turn();
    let data = DataDir::new("journal");
    let Some(app) = launch_and_show(&data) else { return };
    // Смена режима играет вибро-отклик: у ПК вибромотора нет.
    click(&app.control, points::MODE_VIDEO);
    let lines = journal_lines(&app);
    stop(app);

    let by_service: BTreeMap<&str, Vec<&serde_json::Value>> = lines.iter().fold(BTreeMap::new(), |mut map, line| {
        map.entry(line["service"].as_str().expect("служба названа"))
            .or_default()
            .push(line);
        map
    });
    let only = |service: &str| -> &serde_json::Value {
        by_service
            .get(service)
            .and_then(|entries| entries.first())
            .unwrap_or_else(|| panic!("нет записи службы {service}: {by_service:?}"))
    };
    let camera = only("camera");
    assert_eq!(camera["outcome"], "unsupported");
    assert!(
        camera["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("sim-08"))
    );
    assert_eq!(only("haptics")["call"], "play");
    assert_eq!(only("haptics")["outcome"], "unsupported");
    assert_eq!(only("draft_sweep")["outcome"], "done");
    assert_eq!(only("screen_refresh_rate")["outcome"], "unsupported");
    // Номера строк сквозные и по порядку: журнал не теряет записей.
    let sequence: Vec<u64> = lines.iter().map(|line| line["seq"].as_u64().expect("номер")).collect();
    assert_eq!(sequence, (1..=sequence.len() as u64).collect::<Vec<_>>());
}
