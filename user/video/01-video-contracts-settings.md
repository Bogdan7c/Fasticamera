# Сессия 01: видео-контракты, политики настроек и обязательные заделы (`VA1`–`VA7`)

Приложи этот файл и скопируй абзац ниже в сообщение.

> Выполни сессию 01 плана `user/video/`: создай нейтральный crate `video-contract`, расширь `settings-contract` и `app-config` под все видео-настройки (включая `Preserve Settings`), реализуй детерминированные политики совместимости и пресеты битрейта (`Соцсети 1080 SDR`, `YouTube`, потолки `CPH2447` из `00`), зарегистрируй будущие видео-крейты в `scripts/crate-boundaries.toml` и заложи контракты `VA1`–`VA7`. Работа только на ПК. Сначала прочитай `user/video/README.md`, `user/video/results/00.md`, `scripts/crate-boundaries.toml` и `crates/settings-contract/src/lib.rs`.

## Зачем

Вокруг видео сходятся камера, стабилизатор, ISP, звук, кодек, файловая система и UI. Если сразу не зафиксировать единый нейтральный словарь и правила совместимости (что можно с `H.264`, что на `30 fps` фронталки, куда действует пресет `Соцсети`, какие заделы обязаны принимать будущие модули), каждая следующая сессия начнёт дублировать `if/else` по всему workspace.

## Наследство

- Итоги сессии `00`: реальные потолки битрейта, решение по `Slow-Mo` (`VD4`), факт по `OIS` (`VD9`).
- `crates/settings-contract` + `crates/app-config` (схема настроек, атомарная запись, карантин, `PreserveSettings`).
- `crates/camera-contract` (`StreamMode`, `CaptureResultMeta`, `ManualControl`).
- `scripts/crate-boundaries.toml` (правило `contract-is-leaf` для словарей и запрет платформенных зависимостей).

## Что уточнить у владельца до кода

1. Уточнить конкретные значения битрейта для пресетов `Стандарт` и `Высокий` (на базе замеров потолка в `00` и официальных таблиц `YouTube`) и убедиться в списке видео-пунктов, попадающих под `Preserve Settings` (`VD19`: разрешение/FPS, кодек/цвет, стабилизация, профиль звука).
2. Уточнить названия/порядок вариантов в настройках для режима `Slow-Mo` (если `120+` RAW завёлся в `00`) и порог предупреждения о свободном месте.

## Архитектура

- **Новый нейтральный crate `crates/video-contract`** (роль `platform_neutral`, лист — без зависимостей от логики, как `still-contract` / `look-contract`):
  - `VideoResolution` (`P720`, `P1080`, `Uhd4K`), `VideoFps` (`Fps24`, `Fps30`, `Fps50`, `Fps60`, плюс условные `Fps120`/`Fps240` по `00`), `VideoCodec` (`H264`, `Hevc`), `VideoColorProfile` (`Sdr8Rec709`, `Hdr10Hlg`, `Hdr10Pq`, `LogAcescct`), `ViewAssistMode` (`FlatLog`, `Rec709Preview`).
  - `BitratePreset` (`Social`, `YouTube`, `Standard`, `High`, `Maximum`, `ManualMbps(u16)`), `VideoDeviceLimits` (потолки с `CPH2447` из `00`).
  - `StabilizationMode` (`Off`, `Standard`, `Action`, `Horizon`) + `HorizonBehavior` (`Disabled`, `Leveling`, `Full360Lock`) + `StabilizationSensitivity`.
  - `AudioPipelineMode` (`Vendor`, `OwnDsp`), `AudioFormat` (`Aac { bitrate_kbps }`, `WavLpcm { bits: PcmBitDepth }`), `AudioSourceKind` (`BuiltIn`, `UsbC`, `Bluetooth`), `AudioDspSettings` (gain, limiter, wind_hpf, channels).
  - `StorageDestination` (`DefaultMediaStore`, `CustomSafFolder(UriRef)`, `UsbOtgSaf(UriRef)`).
  - `DualCamSettings` (`enabled`, `OutputLayout::{SinglePipFile, TwoSeparateFiles}`, `PipGeometry` — центр, размер, какая камера в окне), `RecordingState` (`Idle`, `Recording`, `Paused`, `Stopping`, `Failed(VideoStopReason)`), `VideoRecordingTelemetry`.
  - **Явные заделы `VA1`–`VA7` в типах контракта:**
    - `VA1`: `ExposureGroupRole` (`Single`, `MultiExposureShort`, `MultiExposureLong`) и `LinearDynamicRangeHint` в метаданных видеокадра;
    - `VA2`: `ExternalVideoStageDescriptor` (`PreIspRaw`, `PostIspLinear`, `PostIspDisplay`) с `AHardwareBuffer` / `sync_fd` описанием для будущего Hexagon DSP / боке;
    - `VA3`: `VideoFocusTargetSource` (`ManualTap`, `ExternalTracker`);
    - `VA4`: `DynamicFramingCenter` (нормированный центр кропа для Center Stage в 1080p);
    - `VA5`: `AudioLevelSnapshot { peak_dbfs: [f32; 2], rms_dbfs: [f32; 2], clipped: bool }`;
    - `VA6`: `VideoAssistantFlags` (зарезервированные слоты `manual_focus_overlay`, `zebra_ire`, `focus_peaking` — выкл. в этом плане);
    - `VA7`: `ContainerFormat` (`Mp4`, `Mov`, с местом под будущий `FragmentedMp4` + `SegmentPolicy`).
- **Чистый резолвер политик (`video-contract::resolve`):**
  - Детерминированная таблица правил без `if/elif` лапши:
    - `HDR` и `ACEScct LOG` автоматически требуют `HEVC Main10` (если выбран `H.264` — честный `CodecAdjusted` или запрет выбора в UI);
    - переключение на фронталку при `50/60 fps` в обычной записи → эффективный `30 fps` (`FpsLimitedByCamera`); в `Dual-Cam` выход остаётся `60 fps`, фронт `30 fps`;
    - `Horizon` в `4K` → `Leveling`, в `1080p/720p` → `Full360Lock`;
    - пресет `Соцсети`: автоподбор битрейта срабатывает **строго на `1080p + SDR8`**, на остальных комбинациях — честный откат на `Standard` без предупреждений;
    - пресет `YouTube`: точные таблицы рекомендованных битрейтов (SDR vs HDR, 24/30 vs 50/60, 720/1080/4K), ограниченные реальным `VideoDeviceLimits`.
- **Расширение `settings-contract` и `app-config`:**
  - Новая секция `VideoSettings` (миграция схемы `app-config` со старой версии без потери фото-настроек), `PreserveVideoSettings`, валидация при чтении и карантин битого файла по прежним правилам.
- **`scripts/crate-boundaries.toml`:**
  - Заранее прописать роли и правила изоляции для `video-contract`, `video-stabilization`, `audio-engine`, `video-output` (по примеру заблаговременной регистрации крейтов `denoise`).

## Тесты (на ПК)

- Таблица всех комбинаций `resolve_video_profile`: `H264 × HDR/LOG` не проходит/приводится по правилу, `Front × 60 fps` → `30 fps` с причиной, `Dual-Cam × 60 fps` → `60 fps`, `4K Horizon` → `Leveling`, `1080p Horizon` → `Full360Lock`, `Social` действует только на `1080p SDR`, `YouTube` и `Manual` зажимаются по `VideoDeviceLimits`.
- Граничные тесты заделов `VA1`–`VA7`: десериализация/валидация контрактов, сохранение инвариантов.
- `app-config`: миграция со старой схемы (без видео-секции) → текущая с видео-умолчаниями, атомарная запись видео-настроек, откат/карантин битого JSON.
- `scripts/check-crate-boundaries.py` проходит с нулём нарушений.

## Критерий выхода

- Крейт `video-contract` и обновлённый `settings-contract` / `app-config` собраны, покрыты тестами на ПК, `scripts/crate-boundaries.toml` обновлён, `ci-checks.sh` (ПК-стадии + сборка Android) зелёный.
- Отчёт `user/video/results/01.md`, обновление `mem:core`, коммит и push.

Memories: `mem:core`, `mem:conventions`, `mem:device/oneplus11-camera-facts`.
