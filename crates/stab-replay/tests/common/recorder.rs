//! Прямая разметка «вызов стабилизатора → запись журнала» для тестов.
//!
//! Зеркало того, что делает владелец стабилизатора в продукте: после каждого вызова пишутся `stab_input`,
//! `stab_frame`, пачки `gyro_samples`, `stab_control`. Здесь она нарочно небольшая и написана отдельно от
//! `stab_replay::record_mapping`: ошибка одной не должна гаситься такой же ошибкой другой. Записи строятся
//! типами `frame-journal` и пишутся строками JSONL с меткой `t`, как их пишет поток записи журнала.

use frame_journal::record::{
    GYRO_SAMPLES_PER_RECORD, GravityGate, GyroCoverage, GyroSample as JournalGyroSample, GyroSamplesRecord,
    OisGeometry, StabCameraState, StabConfigReason, StabConfigRecord, StabControlOp, StabControlRecord,
    StabFrameRecord, StabGeometry, StabGravity, StabGridRecord, StabGridSource, StabHorizon, StabHorizonBehavior,
    StabHorizonReference, StabIngest, StabInputRecord, StabLookAhead, StabMemory, StabMode, StabOrientation,
    StabOutcome, StabPushReport, StabSpecJson, StabStreamKey, StabTiming, StabilizationRecord, TimingFallback,
};
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    ALGORITHM_VERSION, GridSource, HorizonLevelingCropPolicy, HorizonReference, StabilizationDegradedReason,
    StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoOrientationHint, VideoStabilizer,
};

use super::motion::{
    CAMERA_ID, CLOCK_OFFSET_NS, EXPOSURE_MS, FRAME_DT_NS, OUTPUT_EXTENT, READOUT_SKEW_MS, ROWS, SOURCE_RECT,
    STREAM_EPOCH, Shot, VALID_AREA,
};

/// Номер экземпляра стабилизатора в тестовых журналах.
pub const INSTANCE: u32 = 1;
/// Глубина `look-ahead` для `Action`/`Horizon` при `60` кадр/с (бюджет `133 мс`).
pub const LOOK_AHEAD_FRAMES: usize = 8;
/// Бюджет look-ahead, нс (`133 мс` по умолчанию режима `Action`).
pub const LATENCY_BUDGET_NS: i64 = 133_000_000;
/// Метка журнала в момент первого вызова, нс.
const FIRST_CALL_STAMP_NS: u64 = 5_000_000_000;

/// Управляющий вызов перед подачей кадра.
#[derive(Debug, Clone, Copy)]
pub enum Control {
    OrientationLive(VideoOrientationHint),
    OrientationFreeze(VideoOrientationHint),
    OrientationRelease,
    Reset,
}

/// Что снимать.
pub struct Scenario {
    pub mode: StabilizationMode,
    pub behavior: HorizonBehavior,
    pub initial_up_in_device: [f64; 3],
    pub frames: u64,
    pub controls: Vec<(u64, Control)>,
    /// Писать полную сетку `stab_grid` на каждый выходной кадр.
    pub full_grid: bool,
}

impl Scenario {
    /// Съёмка в режиме без горизонта, `600` кадров (`10 с`).
    pub fn action() -> Self {
        Self {
            mode: StabilizationMode::Action,
            behavior: HorizonBehavior::Disabled,
            initial_up_in_device: [0.0, 1.0, 0.0],
            frames: 600,
            controls: Vec::new(),
            full_grid: false,
        }
    }

    /// То же в режиме `Standard`.
    pub fn standard() -> Self {
        Self {
            mode: StabilizationMode::Standard,
            ..Self::action()
        }
    }

    /// То же в режиме `Horizon` при наклоне телефона `15°` (удержание горизонта по гравитации).
    pub fn horizon() -> Self {
        let tilt = 15.0_f64.to_radians();
        Self {
            mode: StabilizationMode::Horizon,
            behavior: HorizonBehavior::Leveling,
            initial_up_in_device: [tilt.sin(), tilt.cos(), 0.0],
            ..Self::action()
        }
    }
}

/// Настройки стабилизатора сценария.
pub fn scenario_config(scenario: &Scenario) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: scenario.mode,
            sensitivity: StabilizationSensitivity::try_from(50).expect("чувствительность"),
            pan_response: PanResponseCurve::LockedHold,
        },
        horizon_behavior: scenario.behavior,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("настройки")
}

/// Строка журнала и вызов (кадр), в котором она написана (`None` — заголовок и настройки).
#[derive(Debug, Clone)]
pub struct Line {
    pub call: Option<u64>,
    pub text: String,
}

/// Записанная съёмка: строки журнала в порядке записи.
pub struct Recording {
    pub lines: Vec<Line>,
    pub scenario: Scenario,
}

/// Строка журнала из тела записи: метка `t` вставляется первым ключом.
fn stamped(stamp_ns: u64, body: &str) -> String {
    assert!(body.starts_with('{'), "тело записи — объект: {body}");
    format!("{{\"t\":{stamp_ns},{}", &body[1..])
}

fn stab_mode_word(mode: StabilizationMode) -> StabMode {
    match mode {
        StabilizationMode::Off => StabMode::Off,
        StabilizationMode::Standard => StabMode::Standard,
        StabilizationMode::Action => StabMode::Action,
        StabilizationMode::Horizon => StabMode::Horizon,
    }
}

fn orientation_word(hint: VideoOrientationHint) -> StabOrientation {
    match hint {
        VideoOrientationHint::Landscape0 => StabOrientation::Landscape0,
        VideoOrientationHint::Portrait90 => StabOrientation::Portrait90,
        VideoOrientationHint::ReverseLandscape180 => StabOrientation::ReverseLandscape180,
        VideoOrientationHint::ReversePortrait270 => StabOrientation::ReversePortrait270,
    }
}

impl Recording {
    /// Строка `stab_config` экземпляра с заданной причиной и версией алгоритма.
    pub fn config_line(&self, reason: StabConfigReason, algorithm_version: u32) -> String {
        let config = scenario_config(&self.scenario);
        let record = StabConfigRecord {
            instance: INSTANCE,
            reason,
            algorithm_version,
            mode: stab_mode_word(self.scenario.mode),
            look_ahead_frames: LOOK_AHEAD_FRAMES as u32,
            latency_budget_ns: LATENCY_BUDGET_NS,
            spec: StabSpecJson::from_serializable(&config.spec()).expect("настройки в JSON"),
        };
        let body = serde_json::to_string(&record).expect("stab_config");
        stamped(
            FIRST_CALL_STAMP_NS - 1,
            &format!("{{\"k\":\"stab_config\",{}", &body[1..]),
        )
    }

    /// Заголовок журнала в виде, нужном читателю повтора.
    pub fn header_line(&self) -> String {
        format!(
            "{{\"k\":\"header\",\"schema\":1,\"layers\":[\"stabilization\"],\"stab_full_grid\":{}}}",
            self.scenario.full_grid
        )
    }

    /// Итоговая строка штатно закрытого журнала.
    pub fn footer_line() -> String {
        "{\"k\":\"footer\",\"ended_ns\":9999999999999,\"counts\":{},\"events\":{},\"records_lost\":0}".to_owned()
    }

    /// Журнал целиком: заголовок, настройки, все записи. `first_call` — с какого вызова журнал начинается
    /// (раньше — «отрезано», как предыстория; тогда настройки приходят записью старта записи).
    pub fn journal_lines(&self, first_call: u64) -> Vec<String> {
        self.journal_lines_keeping(first_call, GyroHistory::CutWithEverythingElse)
    }

    /// То же, но отсчёты гироскопа из отрезанной части остаются в журнале (полоса гироскопа глубже остальных):
    /// у первого кадра повтора тогда есть вся история, и его отчёт о подаче сравним.
    pub fn journal_lines_with_full_gyro(&self, first_call: u64) -> Vec<String> {
        self.journal_lines_keeping(first_call, GyroHistory::Kept)
    }

    fn journal_lines_keeping(&self, first_call: u64, gyro: GyroHistory) -> Vec<String> {
        let reason = if first_call == 0 {
            StabConfigReason::Created
        } else {
            StabConfigReason::RecordingStart
        };
        let mut lines = vec![self.header_line(), self.config_line(reason, ALGORITHM_VERSION)];
        lines.extend(
            self.lines
                .iter()
                .filter(|line| match line.call {
                    None => true,
                    Some(call) if call >= first_call => true,
                    Some(_) => gyro == GyroHistory::Kept && line.text.contains("\"k\":\"gyro_samples\""),
                })
                .map(|line| line.text.clone()),
        );
        lines
    }
}

/// Что делать с отсчётами гироскопа из отрезанной части журнала.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GyroHistory {
    /// Отрезаются вместе со всем остальным.
    CutWithEverythingElse,
    /// Остаются.
    Kept,
}

/// Накопитель строк съёмки.
struct Writer {
    lines: Vec<Line>,
    call: u64,
}

impl Writer {
    fn stamp_ns(&self) -> u64 {
        FIRST_CALL_STAMP_NS + self.call * FRAME_DT_NS as u64
    }

    fn push(&mut self, record: &StabilizationRecord) {
        let body = serde_json::to_string(record).expect("запись слоя");
        self.lines.push(Line {
            call: Some(self.call),
            text: stamped(self.stamp_ns(), &body),
        });
    }

    fn control(&mut self, op: StabControlOp, orientation: Option<VideoOrientationHint>) {
        self.push(&StabilizationRecord::StabControl(StabControlRecord {
            instance: INSTANCE,
            op,
            orientation: orientation.map(orientation_word),
            before_frame_id: self.call,
        }));
    }
}

fn push_record(report: &video_stabilization::PushReport) -> StabPushReport {
    let (coverage, gap_from_ns, gap_to_ns) = match report.coverage {
        video_stabilization::GyroCoverage::Ok => (GyroCoverage::Ok, None, None),
        video_stabilization::GyroCoverage::NoSamples => (GyroCoverage::NoSamples, None, None),
        video_stabilization::GyroCoverage::Gap { from_ns, to_ns } => (GyroCoverage::Gap, Some(from_ns), Some(to_ns)),
        video_stabilization::GyroCoverage::NonFinite => (GyroCoverage::NonFinite, None, None),
    };
    let gate = match report.gravity {
        video_stabilization::GravityGate::Used => GravityGate::Used,
        video_stabilization::GravityGate::Stale => GravityGate::Stale,
        video_stabilization::GravityGate::BadMagnitude => GravityGate::BadMagnitude,
        video_stabilization::GravityGate::Absent => GravityGate::Absent,
        video_stabilization::GravityGate::NotNeeded => GravityGate::NotNeeded,
    };
    StabPushReport {
        coverage,
        gap_from_ns,
        gap_to_ns,
        window_from_ns: report.window_from_ns,
        window_to_ns: report.window_to_ns,
        samples: report.gyro_window.samples,
        first_ns: report.gyro_window.first_ns,
        last_ns: report.gyro_window.last_ns,
        max_spacing_ns: report.gyro_window.max_spacing_ns,
        step_rotation: report.step_rotation_rad(),
        step_dt_ns: report.step_dt_ns,
        gravity_gate: gate,
        gravity_age_ns: report.gravity_age_ns,
    }
}

/// Записи выходного кадра (и его сетки) по выходу стабилизатора.
fn frame_records(
    output: &StabilizerOutput,
    mode: StabilizationMode,
    full_grid: bool,
) -> Option<(StabFrameRecord, Option<StabGridRecord>)> {
    let (frame, outcome, reason, gap) = match output {
        StabilizerOutput::Buffering { .. } => return None,
        StabilizerOutput::Ready(frame) => (frame, StabOutcome::Ready, None, None),
        StabilizerOutput::Passthrough(frame) => (frame, StabOutcome::Passthrough, None, None),
        StabilizerOutput::Degraded { frame, reason } => {
            let StabilizationDegradedReason::GyroUnavailable(unavailable) = reason;
            use camera_motion::answer::GyroUnavailable as Unavailable;
            use frame_journal::record::StabDegradedReason as Word;
            match unavailable {
                Unavailable::NoSamples => (frame, StabOutcome::Degraded, Some(Word::NoSamples), None),
                Unavailable::Gap {
                    missing_from,
                    missing_to,
                } => (
                    frame,
                    StabOutcome::Degraded,
                    Some(Word::Gap),
                    Some((missing_from.as_nanos(), missing_to.as_nanos())),
                ),
                Unavailable::NonFiniteInterval => (frame, StabOutcome::Degraded, Some(Word::NonFinite), None),
            }
        }
    };
    let facts = &frame.facts;
    let window = facts.look_ahead;
    let horizon = &frame.horizon;
    let key_seq = 100 + frame.frame_id;
    let key_sensor_ns = (frame.frame_id as i64) * FRAME_DT_NS + 30_000_000;
    let record = StabFrameRecord {
        instance: INSTANCE,
        frame_id: frame.frame_id,
        seq: key_seq,
        sensor_ns: key_sensor_ns,
        mode: stab_mode_word(mode),
        outcome,
        reason,
        gap_from_ns: gap.map(|(from, _)| from),
        gap_to_ns: gap.map(|(_, to)| to),
        correction: facts.correction_rad(),
        auto_zoom: facts.auto_zoom,
        crop_scale: facts.crop_scale,
        clamped: facts.clamped,
        grid_boundary_flag: facts.grid_boundary_flag,
        grid_source: match facts.grid_source {
            GridSource::Solved => StabGridSource::Solved,
            GridSource::FallbackIdentity => StabGridSource::FallbackIdentity,
            GridSource::Unsolved => StabGridSource::Unsolved,
        },
        edge_margin_px: frame.edge_margin_px(),
        limiter: facts.limiter_offsets_rad,
        look_ahead: StabLookAhead {
            future_frames: window.future_frames as u32,
            future_span_ns: window.future_span_ns,
            past_span_ns: window.past_span_ns,
            half_width_ns: window.half_width_ns,
            narrowing: window.narrowing,
        },
        horizon: StabHorizon {
            behavior: match horizon.behavior() {
                HorizonBehavior::Disabled => StabHorizonBehavior::Disabled,
                HorizonBehavior::Leveling => StabHorizonBehavior::Leveling,
                HorizonBehavior::Full360Lock => StabHorizonBehavior::Full360Lock,
            },
            reference: match horizon.reference() {
                HorizonReference::Gravity => StabHorizonReference::Gravity,
                HorizonReference::Unavailable => StabHorizonReference::Unavailable,
            },
            camera_roll_rad: horizon.camera_roll_rad(),
            applied_roll_rad: horizon.applied_roll_rad(),
            leveling_roll_rad: horizon.leveling_roll_rad(),
            file_tilt_rad: horizon.file_horizon_tilt_rad().unwrap_or(f64::NAN),
            at_limit: horizon.is_leveling_at_limit(),
            residual_roll_rad: horizon.residual_roll_rad(),
        },
        angular_speed_rad_s: frame.local_angular_speed_rad_s,
        grid_shift_max_px: frame.grid_shift_max_px(),
    };
    let grid = full_grid.then(|| {
        let values: Vec<f32> = frame.warp_grid.sensor_uv().iter().flatten().copied().collect();
        // Сетка по умолчанию — `17 × 17` узлов.
        StabGridRecord::new(INSTANCE, frame.frame_id, key_seq, key_sensor_ns, 17, 17, &values).expect("сетка")
    });
    Some((record, grid))
}

/// Снимает съёмку: гоняет настоящий стабилизатор и пишет журнал теми же вызовами, что продукт.
pub fn record(scenario: Scenario, shot: &Shot<'_>) -> Recording {
    let config = scenario_config(&scenario);
    let mut stabilizer = VideoStabilizer::new(config);
    let mut writer = Writer {
        lines: Vec::new(),
        call: 0,
    };
    let mut next_gyro = 0usize;

    for frame_id in 0..scenario.frames {
        writer.call = frame_id;
        for (_, control) in scenario.controls.iter().filter(|(at, _)| *at == frame_id) {
            match *control {
                Control::OrientationLive(hint) => {
                    stabilizer.set_live_orientation(hint);
                    writer.control(StabControlOp::OrientationLive, Some(hint));
                }
                Control::OrientationFreeze(hint) => {
                    stabilizer.freeze_orientation_for_recording(hint);
                    writer.control(StabControlOp::OrientationFreeze, Some(hint));
                }
                Control::OrientationRelease => {
                    stabilizer.release_orientation_after_recording();
                    writer.control(StabControlOp::OrientationRelease, None);
                }
                Control::Reset => {
                    stabilizer.reset();
                    writer.control(StabControlOp::Reset, None);
                }
            }
        }

        // Гироскоп: все ещё не поданные отсчёты до «высокой воды» кадра, пачками по 32, каждый один раз.
        let high_water_ns = shot.gyro_high_water_ns(frame_id);
        let end = next_gyro + shot.gyro[next_gyro..].partition_point(|sample| sample.time.as_nanos() <= high_water_ns);
        for batch in shot.gyro[next_gyro..end].chunks(GYRO_SAMPLES_PER_RECORD) {
            let samples: Vec<JournalGyroSample> = batch
                .iter()
                .map(|sample| JournalGyroSample {
                    t_ns: sample.time.as_nanos(),
                    x: sample.velocity.x_rad_per_s,
                    y: sample.velocity.y_rad_per_s,
                    z: sample.velocity.z_rad_per_s,
                })
                .collect();
            writer.push(&StabilizationRecord::GyroSamples(
                GyroSamplesRecord::from_samples(&samples).expect("пачка отсчётов"),
            ));
        }
        stabilizer.ingest_gyro_samples(&shot.gyro[next_gyro..end]);
        next_gyro = end;

        let gravity = shot.gravity(frame_id);
        let input = shot.input(frame_id);
        let timing = input.timing;
        stabilizer.set_active_source_rect(Some(camera_contract::geometry::PixelRect {
            left: SOURCE_RECT[0],
            top: SOURCE_RECT[1],
            size: camera_contract::geometry::PixelSize::new(SOURCE_RECT[2], SOURCE_RECT[3]),
        }));
        let output = stabilizer.push_frame(input, Some(gravity));

        let report = stabilizer.last_push_report().expect("отчёт о подаче");
        let words = stabilizer.long_memory().to_words();
        let axes = shot.geometry.gyro_axes().matrix();
        writer.push(&StabilizationRecord::StabInput(StabInputRecord {
            instance: INSTANCE,
            frame_id,
            seq: 100 + frame_id,
            sensor_ns: shot.exposure_start_ns(frame_id),
            ingest: StabIngest::Pushed,
            stream: StabStreamKey::new(CAMERA_ID, STREAM_EPOCH).expect("ключ потока"),
            timing: StabTiming {
                exposure_start_ns: timing.exposure_start().as_nanos(),
                exposure_ns: (EXPOSURE_MS * 1_000_000) as i64,
                readout_skew_ns: (READOUT_SKEW_MS * 1_000_000) as i64,
                rows: ROWS,
                fallback: TimingFallback::None,
            },
            geometry: Some(StabGeometry {
                focal_px: shot.geometry.focal_px(),
                principal: [shot.geometry.principal_point().x, shot.geometry.principal_point().y],
                gyro_axes: [
                    axes[0][0], axes[0][1], axes[0][2], axes[1][0], axes[1][1], axes[1][2], axes[2][0], axes[2][1],
                    axes[2][2],
                ],
                ois: OisGeometry::Absent,
                clock_offset_ns: CLOCK_OFFSET_NS,
                source: None,
            }),
            valid_area: VALID_AREA,
            output_extent: [OUTPUT_EXTENT.0, OUTPUT_EXTENT.1],
            user_zoom_crop: None,
            source_rect: Some(SOURCE_RECT),
            lens_facing: Some(frame_journal::record::StabLensFacing::Back),
            gravity: Some(StabGravity {
                t_ns: gravity.time.as_nanos(),
                x: gravity.vector.x,
                y: gravity.vector.y,
                z: gravity.vector.z,
            }),
            gyro_hwm_ns: Some(high_water_ns),
            push: Some(push_record(&report)),
            camera: StabCameraState::default(),
            memory: StabMemory::new(words.layout_version, &words.words).expect("слова памяти"),
        }));
        write_output(&mut writer, &output, &scenario);
    }

    // Остановка записи: хвост очереди выдаётся `flush`, а `before_frame_id` указывает за последний кадр.
    writer.call = scenario.frames;
    writer.control(StabControlOp::Flush, None);
    for output in stabilizer.flush() {
        write_output(&mut writer, &output, &scenario);
    }
    Recording {
        lines: writer.lines,
        scenario,
    }
}

fn write_output(writer: &mut Writer, output: &StabilizerOutput, scenario: &Scenario) {
    if let Some((frame, grid)) = frame_records(output, scenario.mode, scenario.full_grid) {
        writer.push(&StabilizationRecord::StabFrame(frame));
        if let Some(grid) = grid {
            writer.push(&StabilizationRecord::StabGrid(grid));
        }
    }
}
