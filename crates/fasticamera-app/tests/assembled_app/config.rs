//! Конфиг запуска приложения теста: JSON, как его присылает Kotlin, и тот же текст как `launch_config_text`.

use std::path::Path;

use fasticamera::runtime_config::RuntimeConfig;
use serde_json::{Value, json};

/// Из чего собирается конфиг приложения теста.
#[derive(Debug, Clone)]
pub struct ConfigSpec {
    /// Модель телефона в секции `device`: по ней журнал подписывает заголовок. У каждого приложения теста своя.
    pub device_model: String,
    /// Каталог журнала «чёрный ящик»; журнал включён закрепом запуска (`launch_override = on`).
    /// Его выбирает запуск приложения (`launch_pc_app`): у каждого приложения теста свой.
    pub journal_directory: Option<String>,
    /// План сценария `video-budget` (`camera.scenarios.video_budget`).
    pub video_budget_plan: Value,
    /// Срок сторожа «камера молчит» (`camera.video_recording`); `None` — умолчание продукта.
    pub no_camera_frames_timeout_ms: Option<u32>,
}

impl ConfigSpec {
    /// Конфиг с коротким планом записи `video-budget`; журнал по умолчанию не настроен.
    pub fn new(device_model: &str) -> Self {
        Self {
            device_model: device_model.to_owned(),
            journal_directory: None,
            video_budget_plan: short_recording_plan(),
            no_camera_frames_timeout_ms: None,
        }
    }

    /// Тот же конфиг с журналом в `directory`.
    pub fn with_journal_directory(mut self, directory: &Path) -> Self {
        self.journal_directory = Some(directory.to_string_lossy().into_owned());
        self
    }

    /// Текст конфига (JSON). Тот же текст отдаётся сборке как `launch_config_text`.
    pub fn json_text(&self) -> String {
        let mut config = json!({
            "build_type": "debug",
            "log_filter": "info",
            "device": { "make": "PC-test", "model": self.device_model },
            "app_config": {
                // Настройки в файле `settings.json` папки приложения: так их читает и пишет телефон.
                "mode": "file",
            },
            "camera": {
                // Памяти белой нет: приложение теста не читает чужой `white.json`.
                "white_memory": { "mode": "none" },
                // Вендорский AE: кадры подставной камеры не зависят от экспозиции, наш AE ловить нечего.
                "exposure_controller": "vendor",
                "scenarios": { "video_budget": self.video_budget_plan },
            },
        });
        if let Some(timeout_ms) = self.no_camera_frames_timeout_ms {
            config["camera"]["video_recording"] = json!({ "no_camera_frames_timeout_ms": timeout_ms });
        }
        if let Some(directory) = &self.journal_directory {
            config["flight_recorder"] = json!({ "directory": directory, "launch_override": "on" });
        }
        config.to_string()
    }

    /// Разобранный конфиг: та же проверка, что у запуска на телефоне.
    pub fn parse(&self) -> RuntimeConfig {
        RuntimeConfig::from_json(&self.json_text()).expect("конфиг теста проходит проверку запуска")
    }
}

/// Короткая запись `video-budget`: 720p, 30 к/с, SDR, без стабилизации (гироскопа на ПК нет), две секунды.
pub fn short_recording_plan() -> Value {
    json!({
        "resolution": "720p",
        "fps": 30,
        "color": "sdr",
        "stabilization": "off",
        "duration_ms": 2000,
        "pre_record_ms": 0,
    })
}
