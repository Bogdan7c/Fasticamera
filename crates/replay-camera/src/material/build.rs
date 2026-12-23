//! Сборка материала из читателя входов сцены.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport, StreamPassport};
use camera_contract::ids::CameraId;
use camera_contract::raw_format::RawFormat;
use camera_contract::white::WhiteTransition;
use camera_source::{FrameMemoryLayout, SourceDevice, SourceSettings};
use raw_series::layout::RegionKind;
use raw_series::scene::{FrameBytes, GapKind, SceneFrame, SceneGap};
use scene_inputs::{ConfigPart, SceneInputs, SceneItem, SceneStream};
use serde::Deserialize;

use super::{MaterialError, MaterialFrame, MaterialGap, MaterialItem, SceneMaterial, SceneRun};
use crate::timeline::SceneName;

/// Из конфига запуска сцены нужен только раздел устройства: остальные ключи порту безразличны.
#[derive(Deserialize)]
struct LaunchDevice {
    device: Option<DeviceFields>,
}

#[derive(Deserialize)]
struct DeviceFields {
    make: Option<String>,
    model: Option<String>,
}

pub(super) fn open(directory: &Path) -> Result<SceneMaterial, MaterialError> {
    let inputs = SceneInputs::open(directory)?;
    let brief = inputs.brief().clone();
    let mut warnings: Vec<String> = inputs.warnings().iter().map(|warning| format!("{warning:?}")).collect();

    let mut main = Vec::new();
    let mut secondary = Vec::new();
    for &stream in &brief.streams {
        let runs = runs_of(&inputs, stream)?;
        match stream {
            SceneStream::Main => main = runs,
            SceneStream::Secondary => secondary = runs,
        }
    }
    if main.is_empty() {
        return Err(MaterialError::NoFrames);
    }

    let settings = SourceSettings {
        app_settings: config_string(&inputs, &ConfigPart::AppSettings, &mut warnings),
        look: config_string(&inputs, &ConfigPart::Look, &mut warnings),
        white: config_string(&inputs, &ConfigPart::White, &mut warnings),
    };
    let white_transition = white_transition_of(&inputs, &mut warnings);
    let device = device_of(&inputs, &mut warnings);
    let descriptions = descriptions_of(&inputs, &mut warnings);

    Ok(SceneMaterial {
        name: SceneName(Arc::from(brief.scene_id.as_str())),
        directory: directory.to_owned(),
        phone_tempo: inputs.phone_tempo_inputs(),
        completion: inputs.completion().clone(),
        has_audio: inputs.audio().is_some(),
        brief,
        main,
        secondary,
        device,
        settings,
        white_transition,
        descriptions,
        warnings,
    })
}

/// Переход белой на старте записи. Не прочитался журнал — пометка, а не отказ открыть сцену: без перехода расходится
/// только состояние белой до первой её смены.
fn white_transition_of(inputs: &SceneInputs, warnings: &mut Vec<String>) -> WhiteTransition {
    match inputs.white_transition_at_start() {
        Ok(Some(duration)) if !duration.is_zero() => WhiteTransition::Over(duration),
        Ok(_) => WhiteTransition::Immediate,
        Err(problem) => {
            warnings.push(format!("переход белой на старте не прочитан: {problem}"));
            WhiteTransition::Immediate
        }
    }
}

/// Отрезки потока: лента читателя уже отмечает смены потока, а деление файла по размеру в ней не видно.
fn runs_of(inputs: &SceneInputs, stream: SceneStream) -> Result<Vec<SceneRun>, MaterialError> {
    let mut runs: Vec<SceneRun> = Vec::new();
    // Паспорт начавшегося потока ждёт первого кадра: отрезок без кадров в материал не попадает.
    let mut beginning: Option<Arc<StreamPassport>> = None;
    for item in inputs.stream_timeline(stream)? {
        match item? {
            SceneItem::StreamBegan(began) => beginning = Some(began.passport),
            SceneItem::Gap(gap) => {
                // Дыра между потоками (пауза на смене камеры) принадлежит уже начатому отрезку.
                if let Some(run) = runs.last_mut().filter(|_| beginning.is_none()) {
                    run.items.push(MaterialItem::Gap(gap_of(gap)));
                }
            }
            SceneItem::Frame(frame) => {
                if let Some(passport) = beginning.take() {
                    runs.push(SceneRun {
                        camera: passport.camera.clone(),
                        stream,
                        passport,
                        items: Vec::new(),
                    });
                }
                let Some(run) = runs.last_mut() else {
                    continue;
                };
                let frame = frame_of(frame, &run.passport, &run.camera)?;
                run.items.push(MaterialItem::Frame(frame));
            }
        }
    }
    Ok(runs)
}

fn gap_of(gap: SceneGap) -> MaterialGap {
    match gap.kind {
        GapKind::CameraLost { frames } => MaterialGap::CameraLost { frames },
        GapKind::RecorderLost { frames, reasons } => MaterialGap::RecorderLost {
            frames,
            reasons: reasons
                .into_iter()
                .map(|(reason, count)| (format!("{reason:?}"), count))
                .collect(),
        },
        GapKind::Paused { paused_at, resumed_at } => MaterialGap::Paused {
            paused_at_ns: paused_at.as_nanos(),
            resumed_at_ns: resumed_at.as_nanos(),
        },
    }
}

fn frame_of(frame: SceneFrame, stream: &StreamPassport, camera: &CameraId) -> Result<MaterialFrame, MaterialError> {
    let layout = layout_of(&frame.bytes, stream).map_err(|reason| MaterialError::UnsupportedFrameFormat {
        stream: frame.stream,
        camera: camera.clone(),
        reason,
    })?;
    let SceneFrame {
        index,
        passport:
            RawFramePassport {
                sequence,
                sensor_timestamp,
                capture,
                ..
            },
        bytes,
        raw_result,
        ..
    } = frame;
    let (capture, color) = match capture {
        FrameCaptureMeta::Paired(details) => (Some(details.result), Some(details.color)),
        FrameCaptureMeta::Missing { .. } => (None, None),
    };
    Ok(MaterialFrame {
        index,
        scene_ns: sensor_timestamp.as_nanos(),
        recorded_sequence: sequence,
        layout,
        capture,
        color,
        bytes,
        raw_result,
    })
}

/// Раскладка буфера под кадр. Подача умеет только упакованный RAW10, записанный целым буфером камеры (FR68).
fn layout_of(bytes: &FrameBytes, stream: &StreamPassport) -> Result<FrameMemoryLayout, String> {
    if stream.raw_format != RawFormat::Raw10 {
        return Err(format!("{}, нужен RAW10", stream.raw_format.name()));
    }
    let [region] = bytes.regions() else {
        return Err(format!("{} областей кадра вместо целого буфера", bytes.regions().len()));
    };
    if region.kind != RegionKind::WholeBuffer || region.rect.size != stream.buffer_size {
        return Err(format!("записана вырезка «{}», а не весь буфер", region.name));
    }
    let frame_bytes = usize::try_from(bytes.length()).map_err(|_| "кадр не помещается в память".to_owned())?;
    Ok(FrameMemoryLayout {
        width: stream.buffer_size.width,
        height: stream.buffer_size.height,
        row_stride_bytes: region.stored_row_bytes,
        frame_bytes,
    })
}

/// Текст части конфигурации; нечитаемая не роняет сцену, а называется в предупреждениях.
fn config_string(inputs: &SceneInputs, part: &ConfigPart, warnings: &mut Vec<String>) -> Option<String> {
    match inputs.config_text(part) {
        Ok(Some(text)) => match String::from_utf8(text.bytes) {
            Ok(text) => Some(text),
            Err(error) => {
                warnings.push(format!("часть {part} не текст: {error}"));
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            warnings.push(format!("часть {part} не читается: {error}"));
            None
        }
    }
}

/// Изготовитель и модель из конфига запуска сцены: по ним приложение выбирает профили. В самой сцене
/// (`environment.device`) есть только модель, а гадать изготовителя нельзя.
fn device_of(inputs: &SceneInputs, warnings: &mut Vec<String>) -> Option<SourceDevice> {
    let text = config_string(inputs, &ConfigPart::LaunchConfig, warnings);
    let parsed = text.and_then(|text| match serde_json::from_str::<LaunchDevice>(&text) {
        Ok(launch) => launch.device,
        Err(error) => {
            warnings.push(format!("конфиг запуска сцены не разбирается: {error}"));
            None
        }
    });
    let device = parsed.and_then(|fields| {
        Some(SourceDevice {
            make: fields.make?,
            model: fields.model?,
        })
    });
    if device.is_none() {
        warnings.push(format!(
            "сцена не называет изготовителя и модель (в манифесте только «{}»): профили устройства не выбраны",
            inputs.environment().device
        ));
    }
    device
}

/// Описания камер: все, что перечислены в сцене.
fn descriptions_of(inputs: &SceneInputs, warnings: &mut Vec<String>) -> BTreeMap<CameraId, Arc<[u8]>> {
    let mut descriptions = BTreeMap::new();
    for name in &inputs.brief().described_cameras {
        let camera = match CameraId::new(name.as_str()) {
            Ok(camera) => camera,
            Err(error) => {
                warnings.push(format!("описание камеры «{name}»: {error}"));
                continue;
            }
        };
        match inputs.camera_description(name) {
            Ok(Some(text)) => {
                descriptions.insert(camera, Arc::from(text.bytes));
            }
            Ok(None) => warnings.push(format!("описание камеры {name} пропало")),
            Err(error) => warnings.push(format!("описание камеры {name} не читается: {error}")),
        }
    }
    descriptions
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use raw_series::SkipReason;
    use raw_series::scene::SceneId;
    use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};

    use super::*;

    /// Потеря рекордера приходит своим видом с причинами: она не должна выглядеть как потеря камерой.
    #[test]
    fn recorder_loss_keeps_its_own_kind_and_reasons() {
        let gap = SceneGap {
            stream: SceneStream::Main,
            before: raw_series::FrameIndex(4),
            kind: GapKind::RecorderLost {
                frames: 3,
                reasons: BTreeMap::from([(SkipReason::QueueOverflow, 2)]),
            },
        };
        assert_eq!(
            gap_of(gap),
            MaterialGap::RecorderLost {
                frames: 3,
                reasons: vec![("QueueOverflow".to_owned(), 2)],
            }
        );
    }

    /// Формат, который подача не умеет, отвергается с названием, а не читается как RAW10.
    #[test]
    fn raw16_stream_is_refused_by_name() {
        let root = std::env::temp_dir().join(format!("material-format-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let id = SceneId::new("format").expect("имя сцены");
        write_synthetic_scene(&root, &SyntheticScenePlan::plain(id, 1)).expect("сцена пишется");
        let material = SceneMaterial::open_for_test(&root);
        let run = &material.main[0];
        let frame = run.frames().next().expect("кадр есть");
        let mut passport = (*run.passport).clone();
        passport.raw_format = RawFormat::Raw16;

        let refusal = layout_of(&frame.bytes, &passport).expect_err("RAW16 не подаётся");
        assert!(refusal.contains("raw16"), "{refusal}");
        std::fs::remove_dir_all(&root).expect("уборка");
    }

    impl SceneMaterial {
        fn open_for_test(directory: &Path) -> SceneMaterial {
            open(directory).expect("сцена открывается")
        }
    }
}
