//! Синтетические сцены для проверок камеры симулятора: настоящий формат, разбираемые описания камер и узнаваемая
//! картинка (цветное поле камеры и номер кадра, [`SyntheticAppearance`]).

use std::path::Path;

use camera_android::tags::{self, Tag};
use camera_contract::raw_metadata::{BlobWriter, EntryType};
use raw_series::scene::synthetic::{
    SyntheticAct, SyntheticAppearance, SyntheticFrameLayout, SyntheticInputs, SyntheticScenePlan, SyntheticTruth,
    write_synthetic_scene_with_inputs,
};
use raw_series::scene::{ConfigPart, SceneId};

/// Кадр синтетической сцены: достаточно большой, чтобы на экране была картинка, и килобайты на диске.
pub const LAYOUT: SyntheticFrameLayout = SyntheticFrameLayout {
    width: 640,
    height: 480,
    row_padding_bytes: 0,
};

/// Чем сцена проверки отличается от простой.
pub struct SceneSpec {
    pub acts: Vec<SyntheticAct>,
    pub appearance: SyntheticAppearance,
    /// Текст журнала сцены (записанные действия человека); `None` — заглушка без входов.
    pub journal: Option<String>,
    /// Белое сцены (`config-white.json`); `None` — не записано, порт начинает с запасным светом.
    pub white: Option<String>,
}

impl SceneSpec {
    /// Одна камера, `frames` кадров подряд, узнаваемая картинка.
    pub fn plain(frames: u32) -> Self {
        Self::acts(vec![SyntheticAct::Frames(frames)])
    }

    /// Свой сценарий съёмки с узнаваемой картинкой.
    pub fn acts(acts: Vec<SyntheticAct>) -> Self {
        Self {
            acts,
            appearance: SyntheticAppearance::RECOGNIZABLE,
            journal: None,
            white: None,
        }
    }
}

/// Пишет в `directory` сцену из `frames` кадров одной камеры с описаниями камер 1–3.
pub fn write_scene(directory: &Path, name: &str, frames: u32) -> SyntheticTruth {
    write_scene_from(directory, name, SceneSpec::plain(frames))
}

/// Пишет сцену по `spec` с описаниями камер 1–3 и паспортом устройства.
pub fn write_scene_from(directory: &Path, name: &str, spec: SceneSpec) -> SyntheticTruth {
    let mut plan = SyntheticScenePlan::plain(SceneId::new(name).expect("имя сцены"), 0);
    plan.layout = LAYOUT;
    plan.acts = spec.acts;
    plan.appearance = spec.appearance;
    let size = (
        i32::try_from(LAYOUT.width).expect("ширина"),
        i32::try_from(LAYOUT.height).expect("высота"),
    );
    let mut configs = vec![(
        ConfigPart::LaunchConfig,
        r#"{"device":{"make":"OnePlus","model":"CPH2447"}}"#.to_owned(),
    )];
    configs.extend(spec.white.map(|text| (ConfigPart::White, text)));
    let inputs = SyntheticInputs {
        camera_descriptions: vec![
            ("1", description(tags::LENS_FACING_FRONT, 3.0, size)),
            ("2", description(tags::LENS_FACING_BACK, 5.5, size)),
            ("3", description(tags::LENS_FACING_BACK, 2.2, size)),
        ],
        configs,
        journal: spec.journal,
    };
    write_synthetic_scene_with_inputs(directory, &plan, &inputs).expect("сцена пишется")
}

/// Описание камеры, которое принимает настоящий разбор характеристик: один поток RAW10 `size`.
fn description(facing: u8, focal_mm: f32, (width, height): (i32, i32)) -> Vec<u8> {
    let mut blob = Vec::new();
    let mut writer = BlobWriter::begin(&mut blob);
    let mut push = |tag: Tag, kind: EntryType, values: Vec<u8>| {
        let count = u32::try_from(values.len() / kind.element_bytes()).expect("мало значений");
        writer.push_entry(tag.code, kind, count, &values).expect("запись");
    };
    let ints = |values: &[i32]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    let longs = |values: &[i64]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    let floats = |values: &[f32]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    push(tags::LENS_FACING, EntryType::Byte, vec![facing]);
    push(tags::HARDWARE_LEVEL, EntryType::Byte, vec![tags::HARDWARE_LEVEL_3]);
    push(
        tags::AVAILABLE_CAPABILITIES,
        EntryType::Byte,
        vec![tags::CAPABILITY_RAW, tags::CAPABILITY_MANUAL_SENSOR],
    );
    push(tags::PIXEL_ARRAY_SIZE, EntryType::Int32, ints(&[width, height]));
    push(tags::ACTIVE_ARRAY_SIZE, EntryType::Int32, ints(&[0, 0, width, height]));
    push(tags::SENSOR_ORIENTATION, EntryType::Int32, ints(&[90]));
    push(tags::PHYSICAL_SIZE, EntryType::Float, floats(&[6.4, 4.8]));
    // Как у телефона: без этого предела приложение цифрового зума не даёт вовсе.
    push(tags::MAX_DIGITAL_ZOOM, EntryType::Float, floats(&[10.0]));
    push(tags::AVAILABLE_FOCAL_LENGTHS, EntryType::Float, floats(&[focal_mm]));
    let raw10 = tags::IMAGE_FORMAT_RAW10;
    push(
        tags::STREAM_CONFIGURATIONS,
        EntryType::Int32,
        ints(&[raw10, width, height, tags::STREAM_CONFIGURATION_OUTPUT]),
    );
    // 60 к/с синтетической сцены укладываются в этот кратчайший период.
    push(
        tags::MIN_FRAME_DURATIONS,
        EntryType::Int64,
        longs(&[i64::from(raw10), i64::from(width), i64::from(height), 16_666_667]),
    );
    // Ручной сенсор: без него движок отвергает поправку экспозиции и точку замера.
    push(tags::SENSITIVITY_RANGE, EntryType::Int32, ints(&[100, 6400]));
    push(
        tags::EXPOSURE_TIME_RANGE,
        EntryType::Int64,
        longs(&[10_000, 1_000_000_000]),
    );
    push(tags::MAX_FRAME_DURATION, EntryType::Int64, longs(&[1_000_000_000]));
    push(tags::COLOR_FILTER_ARRANGEMENT, EntryType::Byte, vec![tags::CFA_RGGB]);
    push(tags::BLACK_LEVEL_PATTERN, EntryType::Int32, ints(&[64; 4]));
    push(tags::WHITE_LEVEL, EntryType::Int32, ints(&[1023]));
    writer.finish();
    blob
}
