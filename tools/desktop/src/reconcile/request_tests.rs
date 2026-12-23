//! Заявки экспозиции по кадру замера, снимки состояния фокуса и действующие значения в конце журнала.

use super::*;

/// Дописывает в журнал стороны слой и строки; место строки — сразу после `camera_frame` названного кадра.
fn with_lines(layer: &'static str, rows: Vec<(usize, Value)>, clock: fn(usize) -> i64) -> Change {
    Box::new(move |lines| {
        lines[0]["layers"].as_array_mut().expect("слои").push(json!(layer));
        for (after, row) in &rows {
            let at = lines
                .iter()
                .position(|line| line["k"] == "camera_frame" && line["sensor_ns"] == json!(clock(*after)))
                .expect("кадр камеры");
            let mut row = row.clone();
            row["n"] = lines[at]["n"].clone();
            row["t"] = lines[at]["t"].clone();
            lines.insert(at + 1, row);
        }
    })
}

/// Заявка по замеру кадра `measured`; `seen` — последний кадр, который движок видел к моменту заявки.
fn request(clock: fn(usize) -> i64, measured: usize, seen: usize, iso: u32) -> Value {
    json!({"k": "ae_request", "cause": "submitted", "line": "primary", "iso": iso,
           "source": {"kind": "auto", "measured_sensor_ns": clock(measured)},
           "last_result": {"sensor_ns": clock(seen)}})
}

fn requests(phone: Vec<(usize, Value)>, port: Vec<(usize, Value)>) -> Comparison {
    let mut bench = Bench::new();
    bench.phone = with_lines("exposure", phone, scene_ns);
    bench.port = with_lines("exposure", port, pc_ns);
    bench.selection = SystemSelection::Only(vec!["exposure".to_owned()]);
    bench.run()
}

#[test]
fn requests_are_paired_by_their_metering_and_the_older_result_is_an_explained_lag() {
    // Телефон отдал заявку по замеру кадра 3 позже порта и видел к тому моменту больше кадров.
    let comparison = requests(
        vec![(6, request(scene_ns, 3, 6, 400))],
        vec![(4, request(pc_ns, 3, 4, 400))],
    );
    let exposure = system(&comparison, "exposure");
    assert_eq!(exposure.verdict, SystemVerdict::Explained, "{exposure:?}");
    assert_eq!(exposure.explained[0].explained_by, "Отставание рендера от камеры");
    assert_eq!(exposure.explained[0].field, "ae_request.last_result.sensor_ns");
}

#[test]
fn another_field_of_a_paired_request_and_a_request_without_a_pair_are_differences() {
    let other_iso = requests(
        vec![(6, request(scene_ns, 3, 4, 400))],
        vec![(4, request(pc_ns, 3, 4, 800))],
    );
    assert_eq!(system(&other_iso, "exposure").verdict, SystemVerdict::Diverged);
    let lonely = requests(
        vec![(6, request(scene_ns, 3, 4, 400)), (7, request(scene_ns, 5, 6, 400))],
        vec![(4, request(pc_ns, 3, 4, 400))],
    );
    let exposure = system(&lonely, "exposure");
    assert_eq!(
        (&exposure.verdict, exposure.first_diverged),
        (&SystemVerdict::Diverged, Some(5))
    );
}

#[test]
fn a_snapshot_request_is_paired_by_order_not_by_its_metering() {
    let snapshot = |clock: fn(usize) -> i64, cause: &str, measured: usize| {
        let mut row = request(clock, measured, measured, 400);
        row["cause"] = json!(cause);
        row["source"]["measured_sensor_ns"] = json!(clock(measured));
        row
    };
    let comparison = requests(
        vec![(3, snapshot(scene_ns, "journal_file_start", 2))],
        vec![(3, snapshot(pc_ns, "journal_file_start", 2))],
    );
    assert_eq!(system(&comparison, "exposure").verdict, SystemVerdict::Matched);
}

fn focus_states(kind: &str) -> Comparison {
    let state = |af_state: &str| json!({"k": "focus_state", "cause": "layer_enabled", "progress": {"kind": kind, "af_state": af_state}});
    let mut bench = Bench::new();
    bench.phone = with_lines("focus", vec![(0, state("passive_focused"))], scene_ns);
    bench.port = with_lines("focus", vec![(0, state("passive_scan"))], pc_ns);
    bench.selection = SystemSelection::Only(vec!["focus".to_owned()]);
    bench.run()
}

#[test]
fn the_focus_state_of_a_snapshot_is_not_compared_only_in_continuous_focus() {
    assert_eq!(
        system(&focus_states("continuous"), "focus").verdict,
        SystemVerdict::Matched
    );
    assert_eq!(
        system(&focus_states("single"), "focus").verdict,
        SystemVerdict::Diverged
    );
}

/// Обе стороны обработали кадры только до пятого; порт записал другие параметры на кадре `changed`.
fn params_changed_on(changed: usize) -> Comparison {
    let unprocessed = |clock: fn(usize) -> i64, change: Option<usize>| -> Change {
        Box::new(move |lines| {
            lines.retain(|line| {
                line["k"] != "video_step" || [6, 7].iter().all(|&frame| line["sensor_ns"] != json!(clock(frame)))
            });
            if let Some(frame) = change {
                let at = lines.len() - 1;
                lines.insert(
                    at,
                    json!({"k": "processing_params", "n": 900, "sensor_ns": clock(frame), "exposure_gain": 2.0}),
                );
            }
        })
    };
    let mut bench = Bench::new();
    bench.phone = unprocessed(scene_ns, None);
    bench.port = unprocessed(pc_ns, Some(changed));
    bench.selection = SystemSelection::Only(vec!["processing_params".to_owned()]);
    bench.run()
}

#[test]
fn a_value_in_effect_is_compared_only_up_to_the_last_frame_the_phone_processed() {
    let beyond = params_changed_on(7);
    assert_eq!(system(&beyond, "processing_params").verdict, SystemVerdict::Matched);
    assert_eq!(
        beyond.phone_tail,
        Some(SceneTail {
            first_frame: 6,
            frames: 2
        })
    );
    let within = params_changed_on(5);
    assert_eq!(system(&within, "processing_params").first_diverged, Some(5));
}
