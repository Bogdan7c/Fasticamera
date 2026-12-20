//! Версия схемы файла и цепочка миграций `JSON → JSON`.
//!
//! История схемы:
//! - **v1** (сессия 16) — первая версия: `settings`, `shooting`, `imported`.
//! - **v2** (план `video`, сессия 01) — добавлены `settings.video`, видео-тумблеры в
//!   `settings.preserve` (`video_format = keep` по ум.) и `video_shooting`.
//! - **v3** (09.12.2026, «умолчание + быстрый выбор» для видео) — добавлены `settings.video_defaults`
//!   (умолчания быстрых видео-переключателей); убраны `video_shooting` (живые значения теперь в
//!   `settings.video`) и тумблер `settings.preserve.video_audio`.
//!   Позже в v3 без смены версии добавлено поле `settings.video.motion_shutter_cap` (потолок выдержки видео):
//!   поле только добавляется, `serde(default)` читает старый файл без него с умолчанием, шаг миграции не нужен.
//!   Так же без смены версии добавлена группа `settings.debug` (журнал «чёрного ящика», план `flight-recorder`),
//!   а в ней позже — поле `raw_scene` (тумблер записи RAW-сцены; старый файл читается с умолчанием «выключено»),
//!   затем `pause_preview` (пауза камеры на время раздачи сцен, FR106; файл без поля читается с умолчанием «включено»).
//!   Без смены версии удалена группа `settings.recorder` (длина серии сборки `rec`, FR88): чтение вырезает её из
//!   файла до разбора (`removed_settings`), сохранение её уже не пишет.
//!
//! Файл старше текущей версии без шага в таблице считается непереносимым и уходит в карантин;
//! перед первой записью после миграции делается копия старого файла `.pre-v<N>`.

use serde_json::Value;

/// Текущая версия схемы `settings.json`.
pub const CURRENT_SCHEMA_VERSION: u32 = 3;

/// Имя поля с версией в корне JSON.
pub(crate) const SCHEMA_VERSION_FIELD: &str = "schema_version";

/// Ошибка миграции.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MigrationError {
    /// В таблице нет шага «из этой версии».
    #[error("нет шага миграции из версии {from_version}")]
    NoStep {
        /// Версия, из которой шага нет.
        from_version: u32,
    },
    /// Шаг сказал, что содержимое не переносится.
    #[error("шаг миграции из версии {from_version} не выполнен: {reason}")]
    StepFailed {
        /// Версия, из которой шли.
        from_version: u32,
        /// Причина от шага.
        reason: String,
    },
    /// Корень документа не объект JSON: версию некуда записать.
    #[error("корень файла настроек не объект JSON")]
    RootNotObject,
}

/// Один шаг «версия N → N+1». Функция чистая: без ввода-вывода. Версию в документе обновляет прогон.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Версия, которую шаг умеет читать.
    pub from_version: u32,
    /// Преобразование документа.
    pub step: fn(Value) -> Result<Value, MigrationError>,
}

/// Шаг v1 → v2: проверяет структуру корня и `settings`, сохраняет все фото-настройки;
/// недостающие секции `settings.video`, `preserve.video_*` и `video_shooting` подставит `serde(default)`.
fn migrate_v1_to_v2(document: Value) -> Result<Value, MigrationError> {
    let root = document.as_object().ok_or(MigrationError::RootNotObject)?;
    if let Some(settings) = root.get("settings")
        && !settings.is_object()
    {
        return Err(MigrationError::StepFailed {
            from_version: 1,
            reason: "поле settings должно быть объектом JSON".to_owned(),
        });
    }
    Ok(document)
}

/// Поля `settings.video`, которые в v3 стали живым быстрым выбором, и их место в `settings.video_defaults`.
const VIDEO_QUICK_FIELDS: [&str; 4] = ["resolution", "fps", "color", "view_assist"];

/// Тумблеры «Сохранять …» группы быстрых видео-переключателей в v2 и их заводское значение там же
/// (`HEAD`-версия `PreserveSettings::default`: формат — `keep`, цвет и стабилизация — `reset`).
const V2_VIDEO_PRESERVE_KEYS: [(&str, bool); 3] = [
    ("video_format", true),
    ("video_color", false),
    ("video_stabilization", false),
];

/// Шаг v2 → v3: умолчания быстрых видео-переключателей = значения, выбранные в старой версии,
/// живые значения = то, что v2 помнила между запусками.
///
/// В v2 `settings.video.*` был «настройкой» (в v3 это `video_defaults`), а последние выбранные на экране
/// значения групп с тумблером `keep` лежали в корне `video_shooting`. Поэтому:
/// * `settings.video.*` v2 → `settings.video_defaults` (если его ещё нет);
/// * `video_shooting.{format,color,stabilization}` групп с `keep` → живые `settings.video.*`;
///   группы с `reset` не переносятся: v2 всё равно забыла бы их при запуске, а v3 заменит живое умолчанием;
/// * `video_shooting.audio_pipeline` намеренно отбрасывается без переноса: в v2 это был лишь снимок
///   `settings.video.audio.pipeline` (профиль аудио — обычная настройка, v3 хранит её там же и всегда),
///   отдельной памяти и тумблера `video_audio` в v3 нет;
/// * `video_shooting` и тумблер `preserve.video_audio` удаляются (иначе строгая схема сочла бы их неизвестными).
fn migrate_v2_to_v3(mut document: Value) -> Result<Value, MigrationError> {
    let root = document.as_object_mut().ok_or(MigrationError::RootNotObject)?;
    // Читаем память ДО удаления: из неё берутся живые значения.
    let remembered = root.remove("video_shooting");
    // Нет `settings` — все поля заводские; секцию создаём, чтобы запомненные значения не потерялись.
    let settings = root
        .entry("settings")
        .or_insert_with(|| Value::Object(serde_json::Map::new()))
        .as_object_mut()
        .ok_or_else(|| MigrationError::StepFailed {
            from_version: 2,
            reason: "поле settings должно быть объектом JSON".to_owned(),
        })?;
    // Тумблеры читаем до удаления `video_audio`, значения памяти фильтруем по ним.
    let live_video = remembered_live_video(remembered.as_ref(), settings.get("preserve"));
    if let Some(preserve) = settings.get_mut("preserve").and_then(Value::as_object_mut) {
        preserve.remove("video_audio");
    }
    // Умолчания берём из `settings.video` v2 ДО наложения живых значений (иначе живое подменит умолчание).
    if !settings.contains_key("video_defaults") {
        let defaults = video_defaults_from_v2(settings.get("video"));
        settings.insert("video_defaults".to_owned(), Value::Object(defaults));
    }
    if !live_video.is_empty() {
        overlay_live_video(settings, live_video);
    }
    Ok(document)
}

/// Живые значения из `video_shooting` v2 только для групп с тумблером `keep`, в форме фрагмента `settings.video`.
fn remembered_live_video(remembered: Option<&Value>, preserve: Option<&Value>) -> serde_json::Map<String, Value> {
    let mut live = serde_json::Map::new();
    let Some(remembered) = remembered.and_then(Value::as_object) else {
        return live;
    };
    let is_kept = |key: &str| {
        let default_keep = V2_VIDEO_PRESERVE_KEYS.iter().any(|(name, keep)| *name == key && *keep);
        match preserve.and_then(|toggles| toggles.get(key)).and_then(Value::as_str) {
            Some("keep") => true,
            Some("reset") => false,
            _ => default_keep,
        }
    };
    if is_kept("video_format")
        && let Some(format) = remembered.get("format").and_then(Value::as_object)
    {
        copy_field(format, "resolution", &mut live, "resolution");
        copy_field(format, "fps", &mut live, "fps");
    }
    if is_kept("video_color")
        && let Some(color) = remembered.get("color").and_then(Value::as_object)
    {
        copy_field(color, "color", &mut live, "color");
        copy_field(color, "view_assist", &mut live, "view_assist");
    }
    if is_kept("video_stabilization")
        && let Some(mode) = remembered.get("stabilization").filter(|mode| !mode.is_null())
    {
        let mut stabilization = serde_json::Map::new();
        stabilization.insert("mode".to_owned(), mode.clone());
        live.insert("stabilization".to_owned(), Value::Object(stabilization));
    }
    live
}

/// Копирует поле `from_key` источника в `to_key` приёмника, если оно есть и не `null`.
fn copy_field(
    source: &serde_json::Map<String, Value>,
    from_key: &str,
    target: &mut serde_json::Map<String, Value>,
    to_key: &str,
) {
    if let Some(value) = source.get(from_key).filter(|value| !value.is_null()) {
        target.insert(to_key.to_owned(), value.clone());
    }
}

/// Накладывает живые значения на `settings.video` (создаёт секцию, если её не было); режим стабилизации
/// заменяет только `stabilization.mode`, остальные поля стабилизации остаются.
fn overlay_live_video(settings: &mut serde_json::Map<String, Value>, live: serde_json::Map<String, Value>) {
    let video = settings
        .entry("video")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Some(video) = video.as_object_mut() else {
        // Структуру `settings.video` строгая схема отвергнет сама при чтении — здесь не перетираем.
        return;
    };
    for (key, value) in live {
        if key == "stabilization" {
            let stabilization = video
                .entry("stabilization")
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let (Some(stabilization), Some(mode)) = (stabilization.as_object_mut(), value.get("mode")) {
                stabilization.insert("mode".to_owned(), mode.clone());
            }
        } else {
            video.insert(key, value);
        }
    }
}

/// Собирает `video_defaults` из `settings.video` версии 2; отсутствующие поля возьмут умолчание при чтении.
fn video_defaults_from_v2(video: Option<&Value>) -> serde_json::Map<String, Value> {
    let mut defaults = serde_json::Map::new();
    let Some(video) = video.and_then(Value::as_object) else {
        return defaults;
    };
    for field in VIDEO_QUICK_FIELDS {
        if let Some(value) = video.get(field) {
            defaults.insert(field.to_owned(), value.clone());
        }
    }
    if let Some(mode) = video
        .get("stabilization")
        .and_then(|stabilization| stabilization.get("mode"))
    {
        defaults.insert("stabilization".to_owned(), mode.clone());
    }
    defaults
}

/// Продуктовая таблица миграций `settings.json`.
pub const PRODUCT_MIGRATIONS: &[Migration] = &[
    Migration {
        from_version: 1,
        step: migrate_v1_to_v2,
    },
    Migration {
        from_version: 2,
        step: migrate_v2_to_v3,
    },
];

/// Какую схему считать текущей и чем мигрировать. В продукте — [`SchemaPlan::PRODUCT`];
/// тесты подставляют «будущую» схему, чтобы проверить цепочку до появления следующей версии.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SchemaPlan {
    /// Версия, в которой мы пишем и которую понимаем.
    pub current_version: u32,
    /// Шаги миграции.
    pub migrations: &'static [Migration],
}

impl SchemaPlan {
    /// Продуктовая схема.
    pub(crate) const PRODUCT: Self = Self {
        current_version: CURRENT_SCHEMA_VERSION,
        migrations: PRODUCT_MIGRATIONS,
    };

    /// Прогоняет шаги от `from_version` до текущей версии.
    pub(crate) fn migrate(&self, mut document: Value, from_version: u32) -> Result<Value, MigrationError> {
        let mut version = from_version;
        while version < self.current_version {
            let migration = self
                .migrations
                .iter()
                .find(|migration| migration.from_version == version)
                .ok_or(MigrationError::NoStep { from_version: version })?;
            document = (migration.step)(document)?;
            version += 1;
            let object = document.as_object_mut().ok_or(MigrationError::RootNotObject)?;
            object.insert(SCHEMA_VERSION_FIELD.to_owned(), Value::from(version));
        }
        Ok(document)
    }
}
