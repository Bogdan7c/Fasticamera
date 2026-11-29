//! План сценария adb `raw-series`: одна строка JSON из экстры `raw_series_plan`. Разбор СТРОГИЙ
//! (`deny_unknown_fields`): опечатка в ключе — ошибка, а не молча забытая настройка.
//!
//! ```json
//! {"camera_id":"2","manual":{"iso":100,"exposure_ns":8333333},"target":{"duration_ms":3000},
//!  "regions":["center","corner_top_left"],"crop_size":[512,512],"settle_ms":500}
//! ```
//! * `camera_id` — `"1"`, `"2"` или `"3"` (камеры телефона с RAW); сценарий переключается на неё сам;
//! * `manual` — ручные ISO и выдержка, `null` — автоэкспозиция;
//! * `target` — `{"frames": N}` или `{"duration_ms": N}`;
//! * `regions` — `"full"` или список областей (`center`, `corner_top_left`, `corner_bottom_right`), размер — `crop_size`;
//! * `settle_ms` — пауза после применения экспозиции перед первой серией.

use std::num::NonZeroU32;
use std::time::Duration;

use camera_contract::geometry::PixelSize;
use raw_series_recorder::{CropPlacement, CropRequest, CropSize, RegionPlan, SeriesTarget};
use serde::{Deserialize, Serialize};

/// Камеры, которые сценарий умеет открывать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanCamera {
    #[serde(rename = "1")]
    Camera1,
    #[serde(rename = "2")]
    Camera2,
    #[serde(rename = "3")]
    Camera3,
}

impl PlanCamera {
    /// Идентификатор Camera2.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Camera1 => "1",
            Self::Camera2 => "2",
            Self::Camera3 => "3",
        }
    }
}

/// Ручная экспозиция.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualExposurePlan {
    pub iso: u32,
    pub exposure_ns: u64,
}

/// Длина серии в плане.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetPlan {
    Frames(NonZeroU32),
    DurationMs(u64),
}

/// Слово `"full"` вместо списка областей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullKeyword {
    Full,
}

/// Область кадра по имени из формата серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPlacement {
    Center,
    CornerTopLeft,
    CornerBottomRight,
}

impl PlanPlacement {
    const fn placement(self) -> CropPlacement {
        match self {
            Self::Center => CropPlacement::Center,
            Self::CornerTopLeft => CropPlacement::TopLeftCorner,
            Self::CornerBottomRight => CropPlacement::BottomRightCorner,
        }
    }
}

/// Что писать из кадра.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RegionsPlan {
    Full(FullKeyword),
    Crops(Vec<PlanPlacement>),
}

/// Размер вырезки `[ширина, высота]`.
pub type CropSizePlan = [u32; 2];

/// План сценария.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawSeriesPlan {
    pub camera_id: PlanCamera,
    pub manual: Option<ManualExposurePlan>,
    pub target: TargetPlan,
    pub regions: RegionsPlan,
    #[serde(default)]
    pub crop_size: Option<CropSizePlan>,
    pub settle_ms: u64,
}

/// План не годится.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("план не разобран: {0}")]
    Malformed(String),
    #[error("target.duration_ms = 0: серия нулевой длины")]
    ZeroDuration,
    #[error("crop_size задан, а regions = \"full\": размер вырезки некуда применить")]
    CropSizeWithoutCrops,
    #[error("regions: пустой список областей (для всего кадра — \"full\")")]
    EmptyRegions,
    #[error("regions: область {name} названа дважды")]
    DuplicateRegion { name: &'static str },
    #[error("crop_size {width}x{height}: сторона равна нулю")]
    ZeroCropSide { width: u32, height: u32 },
}

impl RawSeriesPlan {
    /// Разбирает и проверяет план из строки JSON.
    pub fn from_json(text: &str) -> Result<Self, PlanError> {
        let plan: Self = serde_json::from_str(text).map_err(|error| PlanError::Malformed(error.to_string()))?;
        plan.validate()?;
        Ok(plan)
    }

    fn validate(&self) -> Result<(), PlanError> {
        if self.target == TargetPlan::DurationMs(0) {
            return Err(PlanError::ZeroDuration);
        }
        match (&self.regions, self.crop_size) {
            (RegionsPlan::Full(_), Some(_)) => return Err(PlanError::CropSizeWithoutCrops),
            (RegionsPlan::Crops(list), _) if list.is_empty() => return Err(PlanError::EmptyRegions),
            (RegionsPlan::Crops(list), _) => {
                for (position, placement) in list.iter().enumerate() {
                    if list[..position].contains(placement) {
                        return Err(PlanError::DuplicateRegion {
                            name: placement.placement().region_name(),
                        });
                    }
                }
            }
            (RegionsPlan::Full(_), None) => {}
        }
        if let Some([width, height]) = self.crop_size
            && (width == 0 || height == 0)
        {
            return Err(PlanError::ZeroCropSide { width, height });
        }
        Ok(())
    }

    /// Длина серии для рекордера.
    pub fn series_target(&self) -> SeriesTarget {
        match self.target {
            TargetPlan::Frames(count) => SeriesTarget::ByFrames(count),
            TargetPlan::DurationMs(millis) => SeriesTarget::ByDuration(Duration::from_millis(millis)),
        }
    }

    /// Области для рекордера.
    pub fn region_plan(&self) -> RegionPlan {
        match &self.regions {
            RegionsPlan::Full(_) => RegionPlan::FullFrame,
            RegionsPlan::Crops(list) => {
                let size = self.crop_size.map_or(CropSize::ConfigDefault, |[width, height]| {
                    CropSize::Explicit(PixelSize::new(width, height))
                });
                RegionPlan::Crops(
                    list.iter()
                        .map(|placement| CropRequest {
                            placement: placement.placement(),
                            size,
                        })
                        .collect(),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"{"camera_id":"2","manual":null,"target":{"frames":180},"regions":"full","settle_ms":500}"#;

    #[test]
    fn full_frame_auto_exposure_plan_parses_into_recorder_request_parts() {
        let plan = RawSeriesPlan::from_json(FULL).expect("план");
        assert_eq!(plan.camera_id.id(), "2");
        assert_eq!(plan.manual, None);
        assert_eq!(
            plan.series_target(),
            SeriesTarget::ByFrames(NonZeroU32::new(180).expect("не ноль"))
        );
        assert_eq!(plan.region_plan(), RegionPlan::FullFrame);
        assert_eq!(plan.settle_ms, 500);
    }

    #[test]
    fn manual_duration_crops_plan_maps_names_and_size() {
        let plan = RawSeriesPlan::from_json(
            r#"{"camera_id":"3","manual":{"iso":100,"exposure_ns":8333333},"target":{"duration_ms":3000},
                "regions":["center","corner_top_left"],"crop_size":[512,256],"settle_ms":0}"#,
        )
        .expect("план");
        assert_eq!(
            plan.manual,
            Some(ManualExposurePlan {
                iso: 100,
                exposure_ns: 8_333_333
            })
        );
        assert_eq!(plan.series_target(), SeriesTarget::ByDuration(Duration::from_secs(3)));
        let RegionPlan::Crops(crops) = plan.region_plan() else {
            panic!("ждали вырезки");
        };
        assert_eq!(crops.len(), 2);
        assert_eq!(crops[0].placement, CropPlacement::Center);
        assert_eq!(crops[1].placement, CropPlacement::TopLeftCorner);
        assert_eq!(crops[1].size, CropSize::Explicit(PixelSize::new(512, 256)));
    }

    #[test]
    fn unknown_fields_and_values_are_errors_not_ignored_settings() {
        for bad in [
            r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":"full","settle_ms":0,"extra":1}"#,
            r#"{"camera_id":"9","manual":null,"target":{"frames":1},"regions":"full","settle_ms":0}"#,
            r#"{"camera_id":"2","manual":{"iso":1,"exposure_ns":1,"gain":3},"target":{"frames":1},"regions":"full","settle_ms":0}"#,
            r#"{"camera_id":"2","manual":null,"target":{"frames":1,"duration_ms":1},"regions":"full","settle_ms":0}"#,
            r#"{"camera_id":"2","manual":null,"target":{"frames":0},"regions":"full","settle_ms":0}"#,
            r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":["middle"],"settle_ms":0}"#,
            r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":"full"}"#,
        ] {
            assert!(
                matches!(RawSeriesPlan::from_json(bad), Err(PlanError::Malformed(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn self_contradicting_plans_are_named() {
        let cases = [
            (
                r#"{"camera_id":"2","manual":null,"target":{"duration_ms":0},"regions":"full","settle_ms":0}"#,
                PlanError::ZeroDuration,
            ),
            (
                r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":"full","crop_size":[8,8],"settle_ms":0}"#,
                PlanError::CropSizeWithoutCrops,
            ),
            (
                r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":[],"settle_ms":0}"#,
                PlanError::EmptyRegions,
            ),
            (
                r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":["center","center"],"settle_ms":0}"#,
                PlanError::DuplicateRegion { name: "center" },
            ),
            (
                r#"{"camera_id":"2","manual":null,"target":{"frames":1},"regions":["center"],"crop_size":[0,8],"settle_ms":0}"#,
                PlanError::ZeroCropSide { width: 0, height: 8 },
            ),
        ];
        for (json, expected) in cases {
            assert_eq!(RawSeriesPlan::from_json(json), Err(expected), "{json}");
        }
    }
}
