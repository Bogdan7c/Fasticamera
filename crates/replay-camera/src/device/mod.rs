//! Виртуальное устройство: каталог камер и таблица «камера → (сцена, камера внутри сцены)» (E52, E73, FR57).
//!
//! Каталог строится из описаний камер, лежащих в сценах, тем же разбором, что на телефоне. Камера с описанием, но без
//! сцены, в каталоге есть, а открыть её нельзя; камера без описания в каталог не попадает, и это названо в
//! [`VirtualDevice::problems`].

mod metadata;
mod plan;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_android::characteristics::CharacteristicIssue;
use camera_contract::capabilities::CameraDescriptor;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use camera_contract::raw_format::RawFormat;
use scene_inputs::SceneStream;

use crate::material::{MaterialError, SceneMaterial, SceneRun};
use crate::timeline::SceneName;

pub use metadata::{DescriptionParseError, parse_description};
pub use plan::{PLAN_FILE_NAME, PlanError, Substitution, VirtualDevicePlan};

/// Устройство не собрать.
#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("сцена {path}: {source}")]
    Scene {
        path: PathBuf,
        #[source]
        source: MaterialError,
    },
}

/// Чего устройству не хватает: для пометок на панели и в журнале прогона.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceProblem {
    #[error("каталог неполон: описания камеры {camera} нет ни в одной сцене")]
    NoDescription { camera: CameraId },
    #[error("описание камеры {camera} не разбирается: {reason}")]
    DescriptionUnreadable { camera: CameraId, reason: String },
    #[error("описание камеры {camera}: ключ {key} {issue}")]
    DescriptionKey {
        camera: CameraId,
        key: &'static str,
        issue: String,
    },
    #[error("камере {camera} подложить нечего: в сцене {scene} камера {source_camera} не снимала")]
    SourceCameraMissing {
        camera: CameraId,
        scene: String,
        source_camera: String,
    },
    #[error(
        "камере {camera} запись сцены {scene} (камера {source_camera}) не подходит: потока {format:?} {width}×{height} в её описании нет"
    )]
    StreamNotInDescription {
        camera: CameraId,
        scene: String,
        source_camera: CameraId,
        format: RawFormat,
        width: u32,
        height: u32,
    },
    #[error("сцена {scene}: {text}")]
    SceneWarning { scene: String, text: String },
}

/// Что играет камера.
#[derive(Debug, Clone)]
pub struct CameraBinding {
    pub material: Arc<SceneMaterial>,
    /// Камера внутри сцены, чьи отрезки играются.
    pub source_camera: CameraId,
}

impl CameraBinding {
    /// Отрезки этой камеры в одном потоке сцены, по порядку.
    pub fn runs(&self, stream: SceneStream) -> impl Iterator<Item = &SceneRun> {
        self.material
            .runs(stream)
            .iter()
            .filter(|run| run.camera == self.source_camera)
    }
}

/// Собранное устройство.
#[derive(Debug)]
pub struct VirtualDevice {
    primary: Arc<SceneMaterial>,
    catalog: Vec<CameraDescriptor>,
    bindings: BTreeMap<CameraId, CameraBinding>,
    problems: Vec<DeviceProblem>,
}

impl VirtualDevice {
    /// Открывает сцены плана и строит каталог и таблицу камер. Одна и та же сцена открывается один раз.
    pub fn resolve(plan: &VirtualDevicePlan) -> Result<Self, DeviceError> {
        let mut scenes = SceneCache::default();
        let primary = scenes.open(&plan.scene)?;
        let substitutions = plan
            .cameras
            .iter()
            .map(|(camera, substitution)| Ok((camera.clone(), substitution, scenes.open(&substitution.scene)?)))
            .collect::<Result<Vec<_>, DeviceError>>()?;

        let mut problems = Vec::new();
        for material in scenes.opened() {
            problems.extend(material.warnings().iter().map(|text| DeviceProblem::SceneWarning {
                scene: name_of(material),
                text: text.clone(),
            }));
        }

        let catalog = build_catalog(&primary, scenes.opened(), &mut problems);

        // Сначала каждая камера основной сцены играет себя, затем подмены заменяют назначенные.
        let mut bindings = BTreeMap::new();
        for camera in cameras_of(&primary) {
            bindings.insert(
                camera.clone(),
                CameraBinding {
                    material: Arc::clone(&primary),
                    source_camera: camera,
                },
            );
        }
        for (camera, substitution, material) in substitutions {
            // Подмена заменяет запись камеры целиком: не удалась — камера без сцены, а не со старой.
            bindings.remove(&camera);
            match substitute(&camera, substitution, material, &catalog) {
                Ok(binding) => {
                    bindings.insert(camera, binding);
                }
                Err(problem) => problems.push(problem),
            }
        }

        // Камера, которая снимала, но описания не имеет, открыться не может: её нет в каталоге.
        for camera in bindings.keys() {
            let described = catalog.iter().any(|descriptor| &descriptor.id == camera);
            let already_named = problems.iter().any(|problem| {
                matches!(
                    problem,
                    DeviceProblem::NoDescription { camera: named }
                    | DeviceProblem::DescriptionUnreadable { camera: named, .. } if named == camera
                )
            });
            if !described && !already_named {
                problems.push(DeviceProblem::NoDescription { camera: camera.clone() });
            }
        }

        Ok(Self {
            primary,
            catalog,
            bindings,
            problems,
        })
    }

    /// Основная сцена: по ней устройство, настройки, датчики и звук.
    pub fn primary(&self) -> &Arc<SceneMaterial> {
        &self.primary
    }

    /// Имя основной сцены.
    pub fn name(&self) -> SceneName {
        self.primary.name()
    }

    /// Каталог камер по возрастанию ID.
    pub fn catalog(&self) -> &[CameraDescriptor] {
        &self.catalog
    }

    /// Что играет камера; `None` у камеры из каталога значит «камеры нет на месте».
    pub fn binding(&self, camera: &CameraId) -> Option<&CameraBinding> {
        self.bindings.get(camera)
    }

    /// Все назначения.
    pub fn bindings(&self) -> impl Iterator<Item = (&CameraId, &CameraBinding)> {
        self.bindings.iter()
    }

    pub fn problems(&self) -> &[DeviceProblem] {
        &self.problems
    }
}

/// Открытые сцены по пути: два назначения одной сцены делят один материал (и одну шкалу отрезков).
#[derive(Default)]
struct SceneCache {
    by_path: BTreeMap<PathBuf, Arc<SceneMaterial>>,
    /// В порядке открытия: основная первой.
    order: Vec<Arc<SceneMaterial>>,
}

impl SceneCache {
    fn open(&mut self, path: &Path) -> Result<Arc<SceneMaterial>, DeviceError> {
        // Несуществующий путь не канонизируется: тогда причину назовёт открытие сцены.
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        if let Some(material) = self.by_path.get(&key) {
            return Ok(Arc::clone(material));
        }
        let material = SceneMaterial::open(path).map_err(|source| DeviceError::Scene {
            path: path.to_owned(),
            source,
        })?;
        self.by_path.insert(key, Arc::clone(&material));
        self.order.push(Arc::clone(&material));
        Ok(material)
    }

    fn opened(&self) -> &[Arc<SceneMaterial>] {
        &self.order
    }
}

fn name_of(material: &SceneMaterial) -> String {
    material.name().0.to_string()
}

/// Камеры, снимавшие в сцене (оба потока).
fn cameras_of(material: &SceneMaterial) -> BTreeSet<CameraId> {
    [SceneStream::Main, SceneStream::Secondary]
        .into_iter()
        .flat_map(|stream| material.runs(stream))
        .map(|run| run.camera.clone())
        .collect()
}

/// Каталог из описаний всех открытых сцен; при повторе камеры верит основной (она открыта первой).
fn build_catalog(
    primary: &SceneMaterial,
    scenes: &[Arc<SceneMaterial>],
    problems: &mut Vec<DeviceProblem>,
) -> Vec<CameraDescriptor> {
    let mut descriptions: BTreeMap<&CameraId, &Arc<[u8]>> = primary.descriptions().collect();
    for material in scenes {
        for (camera, description) in material.descriptions() {
            descriptions.entry(camera).or_insert(description);
        }
    }
    let mut catalog = Vec::new();
    for (camera, description) in descriptions {
        match parse_description(description) {
            Ok(parsed) => {
                // Отсутствие необязательного ключа бывает и на телефоне; порча и подстановка — уже новость.
                for note in parsed.notes {
                    let issue = match note.issue {
                        CharacteristicIssue::Absent => continue,
                        CharacteristicIssue::Malformed { problem } => format!("непригоден: {problem}"),
                        CharacteristicIssue::Substituted { substitute } => format!("заменён на «{substitute}»"),
                    };
                    problems.push(DeviceProblem::DescriptionKey {
                        camera: camera.clone(),
                        key: note.tag,
                        issue,
                    });
                }
                catalog.push(CameraDescriptor {
                    id: camera.clone(),
                    capabilities: parsed.capabilities,
                });
            }
            Err(error) => problems.push(DeviceProblem::DescriptionUnreadable {
                camera: camera.clone(),
                reason: error.to_string(),
            }),
        }
    }
    catalog
}

/// Назначает камере чужую запись: она обязана найтись в сцене и помещаться в RAW-потоки камеры.
fn substitute(
    camera: &CameraId,
    substitution: &Substitution,
    material: Arc<SceneMaterial>,
    catalog: &[CameraDescriptor],
) -> Result<CameraBinding, DeviceProblem> {
    let missing = |source_camera: String| DeviceProblem::SourceCameraMissing {
        camera: camera.clone(),
        scene: name_of(&material),
        source_camera,
    };
    let source_camera = match &substitution.camera {
        Some(source_camera) => source_camera.clone(),
        None => material
            .runs(SceneStream::Main)
            .first()
            .map(|run| run.camera.clone())
            .ok_or_else(|| missing("первая".to_owned()))?,
    };
    if !cameras_of(&material).contains(&source_camera) {
        return Err(missing(source_camera.to_string()));
    }
    // Своё описание камеры остаётся за ней: запись обязана быть потоком, который эта камера умеет.
    let descriptor = catalog
        .iter()
        .find(|descriptor| &descriptor.id == camera)
        .ok_or_else(|| DeviceProblem::NoDescription { camera: camera.clone() })?;
    let binding = CameraBinding {
        material: Arc::clone(&material),
        source_camera: source_camera.clone(),
    };
    for stream in [SceneStream::Main, SceneStream::Secondary] {
        for run in binding.runs(stream) {
            let size: PixelSize = run.passport.buffer_size;
            let format = run.passport.raw_format;
            let is_offered = descriptor
                .capabilities
                .raw_streams
                .iter()
                .any(|option| option.format == format && option.size == size);
            if !is_offered {
                return Err(DeviceProblem::StreamNotInDescription {
                    camera: camera.clone(),
                    scene: name_of(&material),
                    source_camera: source_camera.clone(),
                    format,
                    width: size.width,
                    height: size.height,
                });
            }
        }
    }
    Ok(binding)
}
