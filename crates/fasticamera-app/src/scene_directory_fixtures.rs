//! Настоящие каталоги сцен для тестов раздачи (только `cfg(test)`).
//!
//! Тесты раздачи не подделывают полку: они кладут во временный корень копии настоящей сцены формата v2
//! (`crates/raw-series/tests/fixtures/v2_scene`), оборванную и нечитаемую сцену и работают с ними через настоящий
//! `SceneCatalog`, настоящие сокеты и настоящий накопитель.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use raw_series::scene::SceneId;

/// Файл манифеста сцены: без него каталог не читается как сцена.
const MANIFEST_FILE_NAME: &str = "series.json";

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

/// Временный корень каталога сцен; стирается вместе со значением.
pub(crate) struct ScratchRoot {
    path: PathBuf,
}

impl ScratchRoot {
    /// Новый пустой корень; `label` попадает в имя каталога, чтобы при сбое было видно, чей он.
    pub(crate) fn new(label: &str) -> Self {
        let unique = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fasticamera-share-{label}-{}-{unique}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("временный корень сцен создаётся");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn scene_path(&self, scene: &str) -> PathBuf {
        self.path.join(scene)
    }
}

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Настоящая закрытая сцена формата v2 из репозитория.
pub(crate) fn fixture_scene_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../raw-series/tests/fixtures/v2_scene")
}

/// Копирует настоящую закрытую сцену в корень под именем `scene`.
pub(crate) fn add_closed_scene(root: &ScratchRoot, scene: &str) -> PathBuf {
    SceneId::new(scene).expect("имя сцены годится");
    let target = root.scene_path(scene);
    fs::create_dir_all(&target).expect("каталог сцены");
    for entry in fs::read_dir(fixture_scene_directory()).expect("фикстура читается") {
        let entry = entry.expect("запись фикстуры");
        if entry.file_type().expect("тип").is_file() {
            fs::copy(entry.path(), target.join(entry.file_name())).expect("копия файла фикстуры");
        }
    }
    target
}

/// Сцена без манифеста: так выглядит запись, которую оборвали (приложение убили до закрытия).
pub(crate) fn add_unfinished_scene(root: &ScratchRoot, scene: &str) -> PathBuf {
    let target = add_closed_scene(root, scene);
    fs::remove_file(target.join(MANIFEST_FILE_NAME)).expect("манифест убран");
    target
}

/// Каталог с мусором вместо сцены: манифест не разбирается.
pub(crate) fn add_unreadable_scene(root: &ScratchRoot, scene: &str) -> PathBuf {
    let target = root.scene_path(scene);
    fs::create_dir_all(&target).expect("каталог сцены");
    fs::write(target.join(MANIFEST_FILE_NAME), b"not json at all").expect("битый манифест");
    fs::write(target.join("frames.bin"), b"frames").expect("файл");
    target
}

/// Имена и размеры обычных файлов каталога по порядку имён: эталон, с которым сверяется полка.
pub(crate) fn files_on_disk(directory: &Path) -> io::Result<Vec<(String, u64)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            files.push((
                entry.file_name().to_string_lossy().into_owned(),
                entry.metadata()?.len(),
            ));
        }
    }
    files.sort();
    Ok(files)
}
