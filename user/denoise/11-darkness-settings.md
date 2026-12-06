# Сессия 11: настройка силы шумодава

Приложи этот файл и скопируй абзац ниже в сообщение.

> Выполни сессию 11 плана `user/denoise/`: добавь единую настройку силы шумодава (`Strength: Light / Standard / Strong`, `DN124`) в `Settings → Denoise ›` поверх `10` / `10a` / `10b` / `10c`. Пункты ослабления виньетирования в темноте (`DN122`), «как снято» (`DN123`) и доводка ширика/фронта (`DN125`) сняты владельцем и в эту сессию НЕ входят. Сначала прочитай `user/denoise/README.md`, `results/06.md`, `results/09.md`, `results/10.md`, `results/10a.md`, `results/10b.md`, `results/10c.md`, потом этот файл.

## Зачем

Сейчас в `Settings → Denoise ›` можно выбрать политику (`Auto / Manual`), режимы (`Off / Chroma 3×3 / Bilateral 3×3 / Chroma 5×5 / Bilateral 5×5`) и послойные тумблеры, но внутренние коэффициенты шумодава жёстко зафиксированы в одном пресете [`06-bilateral-default.json`](../../device-profiles/denoise/06-bilateral-default.json). Настройка силы (`Light / Standard / Strong`, `DN124`) даёт выбор между бережным сохранением фактуры и более чистой картинкой в темноте без изменения картинки по умолчанию (`Standard`).

Пункты прошлых версий плана — ослабление виньетирования (`DN122`), «как снято» при недоборе выдержки (`DN123`) и доводка ширика/фронта (`DN125`) — сняты владельцем и в сессию не входят.

## Факты (актуально на 06.12.2026; перепроверить)

- **Текущий пресет:** в репозитории вшит только [`device-profiles/denoise/06-bilateral-default.json`](../../device-profiles/denoise/06-bilateral-default.json) (`luma_strength = 1.0`, `chroma_strength = 2.5`, `shadow_boost = 1.5`, `shadow_level = 0.03`, `detail_preserve = 1.0`, `fresh_boost = 1.5`). Прежние локальные наброски `06-bilateral-texture.json` и `06-bilateral-clean.json` из сессии `06` в репозиторий не входили и относились к старым параметрам до `10a` (`3×3` по умолчанию) и `10b` (`Smart Chroma`).
- **Раздел `Settings → Denoise ›` (`10a`/`10c`):** уже выведены `Policy: Auto (Balanced / Quality / Eco) / Manual (Hot pixels / Temporal CR5 / Image alignment / Spatial)`, `Preview & video`, `Photo` и условный `Image alignment`; `DNG: Untouched / Cleaned` находится в `Settings → Photo`.
- **Проводка настроек и профилей:** словарь — `settings-contract` (`DenoiseSettings`, `SettingItem`, `SettingChange`, `ApplyMoment`), файл настроек и миграции схемы — `app-config`, UI настроек — `camera-screen::settings_page` (английские подписи и сноски данными в конфиге экрана, решение 356), план снимка — `still-contract` (`StillDenoisePlan`), встраивание JSON-профилей и перевод настроек — `fasticamera-app` (`denoise_profiles.rs`, `app_settings`), рендер — `render-loop` (`ViewfinderDenoiseRuntime`, `ViewfinderDenoise`, `StillGpu`), GPU-ядро — `denoise-vulkan` (`FusedDenoiser`).
- **Камеры:** все три камеры (`cam1`, `cam2`, `cam3`) уже используют вшитые `noise-profile.json` и `camera-motion.json` ([`denoise_profiles.rs`](../../crates/fasticamera-app/src/denoise_profiles.rs)).

## Что сделать

**1. Подобрать и вшить пресеты `Light` и `Strong` (формат `fasticamera-lab-settings` v1, `DN15`):**
- **`Standard`** — строго текущий [`device-profiles/denoise/06-bilateral-default.json`](../../device-profiles/denoise/06-bilateral-default.json) (не менять).
- Агент подбирает разумные значения для **`Light`** (меньше подавление яркости и выше сохранение мелкого зерна/фактуры) и **`Strong`** (чище в тёмных сценах и тенях без «акварели» и без сдвига среднего в тенях) под актуальный конвейер `10b` (`Bilateral 3×3/5×5` + `Smart Chroma 3×3/5×5` + `Anchored CR5`), проверяя оба набора на реальных сериях в `isp-lab` и мерах `denoise-metrics`.
- Оба новых файла пресетов сохраняются в `device-profiles/denoise/` в том же формате, что читают и стенд, и продукт (`DN15`).

**2. Единая настройка `Strength: Light / Standard / Strong` (`DN124`):**
- Добавить перечисление и поле в `settings-contract` (`DenoiseSettings`, `SettingItem`, `SettingChange`), миграцию в `app-config` (старые конфиги без поля → `Standard`, правило карантина битого файла прежнее) и поле в `still-contract` (`StillDenoisePlan`).
- Вывести в `Settings → Denoise ›` (`camera-screen`): одна общая строка `Strength` (действует и на `Preview & video`, и на `Photo`), показывается и в `Auto`, и в `Manual`, пока шумодав активен (скрывается, если выключены оба режима или все слои). Подписи и пояснения на английском задаются данными конфига экрана.
- Загружать и проверять при старте все три пресета в `fasticamera-app` (`denoise_profiles.rs`) с передачей в `render-loop` (`ViewfinderDenoiseRuntime`, `StillGpu`).
- Обновлять параметры `FusedDenoiser` в `denoise-vulkan` при смене `Strength` на лету **без перекомпиляции шейдеров и без сброса памяти `Anchored CR5`**; снимок (`StillGpu`) берёт пресет по `StillDenoisePlan`.

## Архитектура (уточнить до кода)

- Настройка силы выбирает один из трёх именованных пресетов (`DN15`), а не меняет код пути и не вводит ветвления в шейдерах.
- Переключение `Strength` на лету меняет только параметры (uniforms/конфиг прохода), не трогает память временного слоя, состояние авто-политики `Auto`/`Manual` и дневной bypass `10c`.

Инварианты:

- `Standard` даёт прежнюю картинку бит-в-бит против итога сессий `10b`/`10c`.
- Смена `Strength` не компилирует шейдеры и не сбрасывает накопленную память шумодава.
- При выключенном шумодаве (`Off`) выбор `Strength` не выделяет GPU-память (`0 Б`).
- Смена `Strength` не влияет на файл нетронутого `DNG` (`DngOutputMode::Untouched`).

## Вопросы владельцу перед/по ходу сессии

- Ключевые решения по составу сессии (`DN122`–`DN125`) уже приняты заранее.
- В начале сессии: при необходимости коротко уточнить только точные английские названия пунктов в UI (`Light / Standard / Strong`).
- После подбора пресетов на стенде и до закрытия сессии: показать владельцу сравнение `Light` / `Standard` / `Strong` (меры `denoise-metrics` и реальные кадры) и получить подтверждение на телефоне.

## Тесты (результат, а не вызов)

- **Поведение и пиксели:** на одном и том же шумном кадре `Light`, `Standard` и `Strong` дают разные пиксели и ожидаемое монотонное снижение остаточного шума (при сохранении среднего в тенях), а `Standard` совпадает с прежним `06-bilateral-default.json`.
- **Память и шейдеры:** живое переключение `Strength` не сбрасывает счёт/память `Anchored CR5` (`MemoryResetCause` не срабатывает) и не запускает компиляцию шейдеров.
- **Настройки и миграция (`app-config`):** старый файл настроек без `strength` мигрирует в `Standard` без потери остальных значений; выбранный `Light` или `Strong` переживает перезапуск; битый файл уходит в карантин.
- **Экран настроек (`camera-screen`):** строка `Strength` видна в `Auto` и `Manual` при включённом шумодаве и скрывается при полностью выключенном шумодаве.
- **Снимок (`Still`):** `StillGpu` применяет выбранный `Strength`; `Untouched DNG` не зависит от `Strength`.

## Порядок

Перепроверить факты → подбор `Light` / `Strong` в `isp-lab` и на мерах `denoise-metrics` → проводка через контракты, `app-config`, `camera-screen`, `denoise-vulkan`, `render-loop`, `fasticamera-app` → тесты и ревью → проверка на телефоне (`release` и `debug` с `VVL 0/0`, показ владельцу) → `scripts/ci-checks.sh`, `results/11.md`, memories, коммит и push.

## Критерий выхода

- Настройка `Strength: Light / Standard / Strong` работает на телефоне для видоискателя/видео и снимков без регрессии `Settings → Denoise ›` (`10a`/`10c`) и `DNG` (`10`), а `Standard` сохраняет прежнюю картинку.
- Значения `Light` и `Strong` подтверждены мерами `denoise-metrics` и приняты владельцем на реальных кадрах.

Memories: `mem:core`.
