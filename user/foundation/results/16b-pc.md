# Итог сессии foundation 16b — этап ПК и RADV (`VideoFastIsp` + единая видеоцепочка `4K60`)

**Дата:** 06.12.2026  
**Статус:** код, архитектура, RADV GPU-тесты, полный CI на ПК и сборки Android APK (`debug` + `release`) **завершены и проверены**; замеры на физическом OnePlus 11 (`CPH2447`) и 30-минутный прогон `4K60` вынесены в следующий этап по решению владельца (`A3`).

---

## Решения владельца на старте этапа

- **`A1` (все 4 основы тона в 3D-LUT):** единый путь `LogShaper 65³ DualCenterCorner` поддерживает все 4 основы тона (`AgX`, `ACES`, `filmic`, `Legacy`).
- **`A2` (временная зачистка отложена до телефона):** контрольные ветки `Bilinear 3×3`, `HalfResGuided` и диагностические LUT-пробы оставлены зелёными в этой сессии; их удаление вынесено в отдельный шаг после приёмки `16b` на OnePlus 11.
- **`A3` (приёмка разделена на ПК и телефон):** в этой сессии выполнена полная реализация, верификация на ПК/RADV, сквозной CI и сборка `debug`/`release` APK без обращений к `adb`/`device-smoke.sh`; живая калибровка и 30-минутный тепловой тест на OnePlus 11 выполняются следом по приложенному регламенту.

---

## Что реализовано по архитектуре

1. **`isp-model` + `isp-vulkan` — `LogShaper 65³` без клиппинга светов и с основой `Legacy`:**
   - В [`crates/isp-model/src/color_lut_probe.rs`](../../../crates/isp-model/src/color_lut_probe.rs) добавлены `shaper_max_for_white_level(w) = (w * 2.5).max(16.0)`, `LogShaper::for_white_level` и полная ветка CPU-эталона для `ResolvedToneBase::Legacy` (`gamut_compression → tone → look → OETF`).
   - В [`crates/isp-vulkan/shaders/v4_color_lut_common.glsl`](../../../crates/isp-vulkan/shaders/v4_color_lut_common.glsl), [`v4_color_lut_bake.comp`](../../../crates/isp-vulkan/shaders/v4_color_lut_bake.comp) и [`v4_lut_sample_dual.glsl`](../../../crates/isp-vulkan/shaders/v4_lut_sample_dual.glsl) подключена модель `TONE_MODEL_LEGACY`, динамический верхний предел шейпера (вместо прежнего жёсткого потолка `8.0`) и однородный ранний выход при `pass_parameters.w <= 0.0`.
   - В [`crates/isp-vulkan/src/quality/fast_video/`](../../../crates/isp-vulkan/src/quality/fast_video/mod.rs) добавлены `ColorLutCache::invalidate()` (сброс кэша LUT, если командный буфер слота не был отправлен в очередь) и `shaper.inv_log_span` в хеше отпечатка `color_lut_fingerprint`.

2. **`isp-vulkan` — кадрирование [`PreviewResolutionPolicy::VideoCrop`](../../../crates/isp-vulkan/src/viewfinder/preview_grid_video.rs) и единый конвейер [`isp-vulkan::video::VideoFastIsp`](../../../crates/isp-vulkan/src/video/mod.rs):**
   - `VideoCrop` строит `Native1x1` центральную вырезку `target_extent + 2 * stab_margin_cells` (в пределах `1.25×`, напр. `3840×2160` + запас стабилизации внутри `4096×2304`) и `AreaBox` с пересчётом виртуальной геометрии виньетирования для `1920×1080`. Метод `PreviewGridPlan::fits_within_crop` и поправка раскладки AWB в [`front_pass/mod.rs`](../../../crates/isp-vulkan/src/viewfinder/front_pass/mod.rs) и [`denoise-vulkan/src/fused/{still_path,raw_path}.rs`](../../../crates/denoise-vulkan/src/fused/still_path.rs) обеспечивают честный AWB по активному вложенному кропу.
   - `VideoFastIsp` читает `CleanedCellImage` (`RGBA16F`, `DN 0..1024`) напрямую без промежуточных плоскостей `f32`, заранее компилирует все 4 основы тона (0 компиляций в кадре) и пишет в одно полноразмерное [`VideoOutputImage`](../../../crates/isp-vulkan/src/video/output_image.rs) (compute-шейдеры [`video_fused_cell_ha.glsl`](../../../crates/isp-vulkan/shaders/video_fused_cell_ha.glsl), [`video_fused_ha_dual_lut_rgb10a2.comp`](../../../crates/isp-vulkan/shaders/video_fused_ha_dual_lut_rgb10a2.comp), [`video_fused_ha_exact_rgb10a2.comp`](../../../crates/isp-vulkan/shaders/video_fused_ha_exact_rgb10a2.comp)).
   - Попутно исправлен сброс `StorageImagePreviousUse::NotUsedYet` при `note_frame_not_submitted` как в `VideoOutputImage`, так и в [`ViewfinderFrontPass` (`output_storage.rs`)](../../../crates/isp-vulkan/src/viewfinder/front_pass/output_storage.rs).

3. **`denoise-model` — политика видеорежимов без дневного/burst-bypass:**
   - В [`crates/denoise-model/src/policy/tracker.rs`](../../../crates/denoise-model/src/policy/tracker.rs) добавлен метод `ViewfinderPolicyTracker::evaluate_for_context`: во время `DenoiseContext::{Video1080p, Video4k30, Video4k60}` дневной и burst-bypass блокируются, при смене контекста сбрасываются таймеры гистерезиса, `Video4k60` использует **`HotPixels + Anchored Temporal CR5 + InlineAlign + Spatial::Off`**, а `Video1080p` / `Video4k30` — **`Chroma 3×3 + InlineAlign`**.

4. **`gpu-vulkan` + `render-loop` — единое `VideoOutputImage` без второго прохода и инвариант ориентации:**
   - В [`crates/gpu-vulkan/src/source_window.rs`](../../../crates/gpu-vulkan/src/source_window.rs), [`image_compositor.frag`](../../../crates/gpu-vulkan/shaders/image_compositor.frag) и [`compositor.rs`](../../../crates/gpu-vulkan/src/compositor.rs) добавлен [`SourceRotation`](../../../crates/gpu-vulkan/src/source_window.rs): ландшафтное `VideoOutputImage` отдаётся видеокодеру напрямую как `Identity`, а на портретный экран крутится и зеркалируется этим же композитором в пределах одного прохода без лишнего переписывания памяти.
   - В [`crates/render-loop/src/vulkan_backend/camera/pipelines/video_chain.rs`](../../../crates/render-loop/src/vulkan_backend/camera/pipelines/video_chain.rs) реализован [`VideoChainController`](../../../crates/render-loop/src/vulkan_backend/camera/pipelines/video_chain.rs): выделяет VRAM только на время активной видеозаписи (`Attach` → `Detach`), отключает запуск `ViewfinderIsp` во время видео, защищает `ui_pass` (`BackdropInput::Absent`) и `scope_pass` (`note_frame_without_input`) от чтения устаревшего буфера, а в [`viewfinder/video_probe.rs`](../../../crates/render-loop/src/viewfinder/video_probe.rs) добавлены `VideoProbeChainMode::{UnifiedVideoIsp, LegacyViewfinderUpscale}`, `VideoDenoiseProfile`, `fps`, `stab_margin_cells` и телеметрия `VideoProbeSinkDiagnostics`.

5. **`fasticamera-app` + `scripts/` — стенд насыщения, сценарий `video-probe` и проверки smoke:**
   - Новые группы каталога [`video_chain_16b`](../../../crates/fasticamera-app/src/saturation_bench/catalog/video_chain_16b.rs) (6 строк: `4K ISP-only`, `+стаб 32×18`, `4K60`, `4K30`, `1080p`, `BitExact` повтор) и [`video_lut_parity`](../../../crates/fasticamera-app/src/saturation_bench/catalog/video_lut_parity.rs) (8 строк: паритет `65³ DualCenterCorner` против `Exact` на 4K `Probe` по всем 4 основам тона).
   - Исполнитель [`video_chain_work{.rs,/front.rs}`](../../../crates/fasticamera-app/src/saturation_bench/gpu_executor/video_chain_work.rs) и ужесточение [`compare_pairs.rs`](../../../crates/fasticamera-app/src/saturation_bench/compare_pairs.rs) (`cl_lut65_2_ha*` с `ReportOnly` до `AtMostCodes { codes: 60 }`).
   - Проводка `chain_mode`, `stab_margin_cells` и телеметрии `unified_frames_rendered` / `video_denoise_profile` / `video_output_extent` в [`video_probe_config.rs`](../../../crates/fasticamera-app/src/video_probe_config.rs), [`scenario/camera/video_probe*.rs`](../../../crates/fasticamera-app/src/scenario/camera/video_probe.rs) и [`scripts/smoke_checks_video_probe.py`](../../../scripts/smoke_checks_video_probe.py).

---

## Проверка инвариантов

- **Прежние 69 продуктовых шейдеров `isp-vulkan` (`viewfinder_isp.glsl` и др.) и эталон `Menon 2007` не затронуты:** `git diff --stat crates/isp-vulkan/shaders/` содержит только правки `denoise 07` (`v4_color_lut_common.glsl`, `v4_color_lut_bake.comp`, `v4_lut_sample_dual.glsl`) и 3 новых файла `video_fused_*`.
- **Размер каждого модуля `.rs` `< 800` строк:** `scripts/module-size-check.py` (`3530` файлов) завершён с `ошибок: 0`.
- **В продуктовом UI (`camera-screen`) нет кнопок записи видео.**

---

## Результаты проверок на ПК и RADV GPU

### 1. Математический паритет на RADV (`isp-vulkan`)

| Набор тестов | Итог | Наблюдённые метрики на RADV (`BenchScene::Probe`) |
|---|---:|---|
| `cargo test -p isp-model color_lut_probe --locked` | `4/4 ok` | Все 4 основы (`AgX`, `ACES`, `filmic`, `Legacy`) + динамический верх `shaper_max_for_white_level` |
| `cargo test -p isp-vulkan --all-features --test color_lut_parity --locked` | `3/3 ok` | `AgX max=55.00 / mean=1.345`, `ACES max=12.00 / mean=0.830`, `filmic max=34.00 / mean=0.825`, `Legacy max=15.00 / mean=0.496` (кодов 10 бит) |
| `cargo test -p isp-vulkan --all-features --test video_fast_isp_parity --locked` | `3/3 ok` | `CellImageDn max_linear_diff=0.000975`; `Exact` vs CPU по 4 CFA: `max=0.500..0.501`, `mean=0.2031..0.2073`; `Dual65 + stab_margin`: `AgX max=48.00/1.647`, `ACES max=21.00/1.292`, `filmic max=35.00/1.632`, `Legacy max=15.00/0.566`; `0` ошибок VVL, `0` утечек |
| `cargo test -p denoise-model --locked` | `125+2 ok` | `Video4k60` = `Temporal-only + InlineAlign`, `Video1080p/Video4k30` = `Chroma 3×3 + Align`, запрет bypass во время видео |
| `cargo test -p gpu-vulkan --all-features --test compute_kit_compositor --locked` | `4/4 ok` | `SourceRotation::{Identity, Rotate90Cw, Rotate180, Rotate270Cw}` + зеркало, `0` ошибок VVL |
| `cargo test -p render-loop --all-features --test vulkan_video_chain_16b --test vulkan_video_probe --locked` | `2/2 + 5/5 ok` | Один проход `VideoFastIsp` (`ViewfinderIsp` не вызывается при записи), совпадение квадрантов при повороте `90°`, профили `4K60/4K30/1080p`, смена `DenoiseStrength::Strong`, основа `Legacy`, `Off`-откат, очистка VRAM на `Detach` |

### 2. Стенд насыщения `16b` на RADV (`saturation_video_chain_16b`, 3/3 теста, `0` компиляций в кадре, `0` утечек Vulkan)

| Группа / строка | Цена кадра, мс (RADV) | Ворота пары (`max_codes`) | Память GPU, МиБ (`bytes`) |
|---|---:|---|---:|
| `vc16b_4k_isp_only` (`FrontPass + VideoFastIsp`, 4K) | `1,29` (`front 0,49 · visp 0,97`) | `—` | `66,65 MiB` (`69 889 040`) |
| `vc16b_4k_isp_stab` (+ запас `32×18` ячеек) | `1,24` (`front 0,51 · visp 0,84`) | `—` | `67,72 MiB` (`71 013 392`) |
| `vc16b_4k60_full` (`Temporal-only + InlineAlign`) | `4,14` (`visp 1,22 · p2 2,00 · p3a 1,06 · p3b 0,008`) | `—` | `238,14 MiB` (`249 706 492`) |
| `vc16b_4k30_full` (`Chroma 3×3 + InlineAlign`) | `4,62` (`visp 1,22 · p3b 1,07`) | `—` | `237,45 MiB` (`248 980 844`) |
| `vc16b_1080p_full` (`AreaBox + Chroma 3×3 + InlineAlign`) | `1,58` (`visp 0,34 · p3b 0,26`) | `—` | `153,01 MiB` (`160 440 700`) |
| `vc16b_4k_isp_only_again` | `1,21` | `BitExact`: **`0`** (`0/0/0`, `8 294 400` px) | `66,65 MiB` (`69 889 040`) |
| `vlp_agx_dual65` (vs `vlp_agx_exact`, 4K `Probe` P3) | `1,17` vs `2,86` | `<= 60`: **факт `57`** (`57/8/17`) | `66,65 MiB` |
| `vlp_aces_dual65` (vs `vlp_aces_exact`, 4K `Probe` P3) | `1,17` vs `3,33` | `<= 25`: **факт `18`** (`18/6/8`) | `66,65 MiB` |
| `vlp_filmic_dual65` (vs `vlp_filmic_exact`, 4K `Probe` P3) | `1,18` vs `2,35` | `<= 42`: **факт `39`** (`39/27/22`) | `66,65 MiB` |
| `vlp_legacy_dual65` (vs `vlp_legacy_exact`, 4K `Probe` P3) | `1,25` vs `1,97` | `<= 48`: **факт `42`** (`34/30/42`) | `66,65 MiB` |
| `cl_lut65_2_ha` / `cl_lut65_2_ha_fused` (`color_lut_video`) | `7,14` / `5,00` | `<= 60`: **факт `57`** (`57/8/17`) | `—` |

### 3. Полный CI и сборки Android APK (`scripts/ci-checks.sh`)

| Стадия `ci-checks.sh` | Итог | Время | Детали |
|---|---|---:|---|
| `fmt` | `ok` | `6,56 с` | `cargo fmt --all --check` |
| `clippy-host` | `ok` | `1,65 с` | `--workspace --all-targets --all-features --locked -- -D warnings` (`0` предупреждений) |
| `clippy-android` | `ok` | `0,96 с` | `--target aarch64-linux-android ... -D warnings` (`0` предупреждений) |
| `test` | `ok` | `627,48 с` | `nextest ci`: **`9916/9916` passed** (11 skipped) + doctests + `fasticamera-app --lib`: **`2066/2066` passed** |
| `scripts-test` | `ok` | `39,98 с` | `bash -n` + `run-python-tests.py`: **`33/33` модулей (`775` тестов)** |
| `boundaries` | `ok` | `0,61 с` | `check-crate-boundaries.py` |
| `module-size` | `ok` | `0,69 с` | `module-size-check.py` (`3530` файлов, **`0` ошибок**) |
| `isp-lab` | `ok` | `10,76 с` | `tools/isp-lab`: `fmt` + `clippy` + `tests` |
| `apk` | `ok` | `60,99 с` | Сборка `android-debug` + `release` APK (`arm64-v8a`) с validation layer |

---

## Следующий этап на телефоне (OnePlus 11 `CPH2447`, по `A3`)

Выполнять в телефонной сессии в указанном порядке (под батареей без кабеля питания для замеров тока и 30-мин теста):

1. **Стенд насыщения GPU (`release` APK, проверка ворот и цены на `Adreno 740`):**
   - `scripts/device-smoke.sh --variant release --timeout 300 --saturation-workloads video_chain_16b --stop-app-after gpu-saturation-bench` — проверить `vc16b_4k_isp_only <= 9–10 мс` и `<= 125 МиБ` VRAM, `vc16b_4k60_full <= 16,67 мс`, а также `vc16b_4k_isp_only_again` = `BitExact`.
   - `scripts/device-smoke.sh --variant release --no-build --timeout 300 --saturation-workloads video_lut_parity --stop-app-after gpu-saturation-bench` — проверить все 4 основы тона в воротах (`60 / 25 / 42 / 48`).
   - `scripts/device-smoke.sh --variant release --no-build --timeout 300 --saturation-workloads color_lut_video --stop-app-after gpu-saturation-bench` — подтвердить ворота `cl_lut65_2_ha* <= 60`.
   - *(При нехватке запаса `4K60` ≤ 16,67 мс на `Adreno 740`: применить резервы отменённой `16c` или уменьшить `stab_margin_cells` / число тайлов выравнивания и повторить парное A/B сравнение на телефоне.)*

2. **Vulkan Validation на `debug` APK:**
   - `scripts/device-smoke.sh --variant debug --timeout 180 --video-probe-plan '{"mode":"single","chain_mode":"unified_video_isp","format":"hlg10","width":3840,"height":2160,"fps":60,"duration_ms":10000,"audio":true}' video-probe` — проверить `VVL errors = 0, warnings = 0` и `unified_frames_rendered > 0`.

3. **Живые пробы видео (`release` APK + `scripts/video_probe_analyze.py` по выгруженному MP4):**
   - `4K60 HLG10` (`single`, `chain_mode: "unified_video_isp"`, `keep_file: true`) + разбор MP4 (`arib-std-b67`, `bt2020`, `54+` fps, ровный `pts`).
   - `4K60 SDR8` (`format: "sdr8"`, `keep_file: true`) + проверка `4K30` (`fps: 30`) и `1080p60` (`width: 1920, height: 1080, fps: 60`) с контролем `video_denoise_profile` (`video4k60` / `video4k30` / `video1080p`).
   - `ab_power` (`mode: "ab_power"`, `ab_pairs: 3`, `ab_window_ms: 20000`, с батареи без USB-зарядки) — снять Δ мА и сравнить с базой `06a` (`+365,4 мА` на HLG10).

4. **Длинный 30-минутный тепловой прогон `4K60 HLG10` (критерий закрытия `16b`):**
   - Под батареей, с параллельным `scripts/device_thermal_log.py record`, `duration_ms: 1800000`, `snapshot_interval_ms: 60000`: подтвердить `60 к/с` с `< 0,5 %` пропусков, `0` сбоев кодера/рендера и отсутствие критического перегрева.

---

## Отложенная зачистка после приёмки на телефоне (по `A2`)

После того как живые пробы на OnePlus 11 подтвердят критерии `16b`:
- Удалить временные контрольные варианты, отмеченные в [`denoise 07`](../../denoise/results/07.md) / [`16b-video-chain-4k60.md`](../16b-video-chain-4k60.md): `Bilinear 3×3` (или соответствующие кандидаты стенда `demosaic_video`/`denoise_fused*_fast` согласно решению приёмки), `HalfResGuided` и диагностические одиночные LUT-пробы (`33³`, `SingleCenter`), очистив связанные строки каталога, шейдеры и пары `compare_pairs`.
