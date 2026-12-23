//! Тексты раздела `Debug` (план `flight-recorder`, FR16–FR19): английские, как весь интерфейс, и данные конфига.
//! Все символы обязаны входить в запечённый атлас (`video_tests` проверяет весь конфиг страницы разом).

use serde::{Deserialize, Serialize};

/// Тексты страницы `Debug`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DebugSettingsText {
    /// Строка входа на главной странице и заголовок страницы.
    pub page_title: String,
    /// Подпись группы с тумблером журнала.
    pub flight_recorder_group: String,
    /// Название тумблера журнала.
    pub flight_recorder: String,
    /// Пояснение под тумблером: что пишет, когда, где лежит и с какого момента действует смена.
    /// Настройка применяется сразу (`ApplyMoment::Immediately`), поэтому про «со следующей записи» говорит
    /// этот текст, а не общая сноска момента вступления в силу.
    pub flight_recorder_footnote: String,
    /// Подпись группы с тумблером записи RAW-сцены.
    pub raw_scene_group: String,
    /// Название тумблера записи RAW-сцены.
    pub raw_scene: String,
    /// Название тумблера кадров-эталонов сцены.
    pub reference_frames: String,
    /// Пояснение под тумблером: что снимает кнопка записи, цена, зависимость от журнала и момент действия. Тумблер
    /// применяется сразу (`ApplyMoment::Immediately`), а поток камеры пересобирается позже (E100), поэтому про
    /// «когда вступит» говорит этот текст.
    pub raw_scene_footnote: String,
    /// Подпись группы раздачи сцен по сети.
    pub scene_sharing_group: String,
    /// Название тумблера раздачи сцен.
    pub scene_sharing: String,
    /// Название строки с адресом для компьютера (есть только пока раздача готова).
    pub scene_sharing_address: String,
    /// Пояснение, пока тумблер выключен: что он делает и когда выключится сам.
    pub scene_sharing_off_footnote: String,
    /// Пояснение, пока служба запускается.
    pub scene_sharing_starting_footnote: String,
    /// Пояснение, пока служба готова: что делать на компьютере и чем это опасно.
    pub scene_sharing_ready_footnote: String,
    /// Пояснение, когда тумблер включён, а Wi-Fi нет.
    pub scene_sharing_no_network_footnote: String,
    /// Пояснение, когда служба не запустилась.
    pub scene_sharing_failed_footnote: String,
    /// Подпись группы со слоями журнала.
    pub layers_group: String,
    /// Название общего тумблера слоёв.
    pub all_layers: String,
    /// Название слоя «Обработка и зум» (`&` есть в запечённом атласе).
    pub layer_processing_zoom: String,
    /// Название слоя «Скорость и кодер» (`&` есть в запечённом атласе).
    pub layer_speed_encoder: String,
    /// Название слоя «Стабилизация и гироскоп» (`&` есть в запечённом атласе).
    pub layer_stabilization: String,
    /// Название слоя «Шумодав и движение» (`&` есть в запечённом атласе).
    pub layer_denoise: String,
    /// Название слоя «Экспозиция» (латиница, есть в запечённом атласе).
    pub layer_exposure: String,
    /// Название слоя «Баланс белого» (латиница, есть в запечённом атласе).
    pub layer_white_balance: String,
    /// Название слоя «Фокус» (латиница, есть в запечённом атласе).
    pub layer_focus: String,
    /// Пояснение под слоями: когда слои выбираются по одному.
    pub layers_footnote: String,
    /// Пояснение под слоями, пока «All Layers» включён: отдельные тумблеры не нажимаются.
    pub layers_footnote_all_on: String,
    /// Подпись группы с тумблером паузы камеры на время раздачи сцен.
    pub pause_preview_group: String,
    /// Название тумблера паузы камеры.
    pub pause_preview: String,
    /// Пояснение под тумблером: что он делает и зачем (чтобы телефон не грелся, пока сцены раздаются).
    pub pause_preview_footnote: String,
    /// Подпись группы с подробностью сетки искажения стабилизатора.
    pub warp_grid_group: String,
    /// Название тумблера полной сетки искажения.
    pub warp_grid: String,
    /// Пояснение под тумблером: цена, зависимость от слоя, момент действия.
    pub warp_grid_footnote: String,
    /// Подпись группы с сеткой зон.
    pub summary_grid_group: String,
    /// Название строки сетки зон и заголовок её подстраницы.
    pub summary_grid: String,
    /// Знак между сторонами сетки в значении («4×4»); символ обязан быть в атласе.
    pub summary_grid_separator: String,
    /// Пояснение под строкой и на подстранице сетки (E18: точнее место, но дороже видеокарта и больше журнал).
    pub summary_grid_footnote: String,
    /// Подпись группы с очисткой журналов.
    pub journals_group: String,
    /// Строка очистки в покое.
    pub clear_journals: String,
    /// Строка очистки (журналов или сцен) после первого касания: ждёт второго.
    pub clear_confirm: String,
    /// Пояснение под строкой очистки журналов.
    pub clear_journals_footnote: String,
    /// Подпись группы с очисткой сцен.
    pub scenes_group: String,
    /// Строка очистки сцен в покое.
    pub clear_scenes: String,
    /// Пояснение под строкой очистки сцен.
    pub clear_scenes_footnote: String,
}

impl Default for DebugSettingsText {
    fn default() -> Self {
        Self {
            page_title: "Debug".to_owned(),
            flight_recorder_group: "Recording".to_owned(),
            flight_recorder: "Flight Recorder".to_owned(),
            flight_recorder_footnote: "Records per-frame camera state while a video is recording. Journals are saved \
                                       in the app folder. Applies from the next recording."
                .to_owned(),
            raw_scene_group: "Scene".to_owned(),
            raw_scene: "RAW Scene".to_owned(),
            reference_frames: "Reference Frames".to_owned(),
            raw_scene_footnote: "While on, the record button in Video mode captures a RAW scene instead of a video: \
                                 uncompressed sensor frames with sensors and sound, about 16 s at 60 fps after a \
                                 short warm-up. The journal is switched on with it. Applies when you close Settings. Reference \
                                 Frames also saves one finished video frame per second of the scene, uncompressed."
                .to_owned(),
            scene_sharing_group: "Scene Sharing".to_owned(),
            scene_sharing: "Share Scenes".to_owned(),
            scene_sharing_address: "Address".to_owned(),
            scene_sharing_off_footnote: "Lets a computer on the same Wi-Fi download and delete RAW scenes. Turns off \
                                         when you close the app."
                .to_owned(),
            scene_sharing_starting_footnote: "Starting the sharing server.".to_owned(),
            scene_sharing_ready_footnote: "On your computer, run the scene pull tool with this address. Anyone on \
                                           this Wi-Fi can download and delete scenes while this is on. Downloads \
                                           wait while a scene is recording."
                .to_owned(),
            scene_sharing_no_network_footnote: "No Wi-Fi connection. Connect to a Wi-Fi network to share scenes."
                .to_owned(),
            scene_sharing_failed_footnote: "Could not start sharing. Switch it off and on to try again.".to_owned(),
            pause_preview_group: "Preview".to_owned(),
            pause_preview: "Pause Preview".to_owned(),
            pause_preview_footnote:
                "While scenes are shared, the camera is paused so the phone stays cool. Turn it off \
                                     to keep the preview live."
                    .to_owned(),
            layers_group: "Layers".to_owned(),
            all_layers: "All Layers".to_owned(),
            layer_processing_zoom: "Processing & Zoom".to_owned(),
            layer_speed_encoder: "Speed & Encoder".to_owned(),
            layer_stabilization: "Stabilization & Gyro".to_owned(),
            layer_denoise: "Denoise & Motion".to_owned(),
            layer_exposure: "Exposure".to_owned(),
            layer_white_balance: "White Balance".to_owned(),
            layer_focus: "Focus".to_owned(),
            layers_footnote: "Each layer adds its own numbers to the journal. All Layers also includes layers added \
                              later. Applies from the next recording."
                .to_owned(),
            layers_footnote_all_on: "All Layers is on: every layer is recorded. Turn it off to pick layers one by one."
                .to_owned(),
            warp_grid_group: "Stabilization".to_owned(),
            warp_grid: "Full Warp Grid".to_owned(),
            warp_grid_footnote: "Records the whole warp grid of every frame, not just a summary. Needs the \
                                 Stabilization & Gyro layer, and makes the journal much larger. Applies from the \
                                 next recording."
                .to_owned(),
            summary_grid_group: "Summary".to_owned(),
            summary_grid: "Summary Grid".to_owned(),
            summary_grid_separator: "×".to_owned(),
            summary_grid_footnote: "A finer grid pinpoints where in the frame something happened, but costs more GPU \
                                    time and makes the journal larger. Applies from the next recording."
                .to_owned(),
            journals_group: "Journals".to_owned(),
            clear_journals: "Clear Journals".to_owned(),
            clear_confirm: "Tap Again to Clear".to_owned(),
            clear_journals_footnote: "Deletes saved journals. A journal that is recording right now is kept."
                .to_owned(),
            scenes_group: "Scenes".to_owned(),
            clear_scenes: "Clear Scenes".to_owned(),
            clear_scenes_footnote: "Deletes saved RAW scenes. A scene that is recording right now is kept.".to_owned(),
        }
    }
}
