# Сессия 03: цвет видео — HDR (`HLG` / `HDR10 PQ`) и `10-bit 4:2:0 LOG ACEScct` + `View Assist`

Приложи этот файл и скопируй абзац ниже в сообщение.

> Выполни сессию 03 плана `user/video/`: реализуй на CPU (`isp-model`) и GPU (`isp-vulkan`, `VideoFastIsp`) все режимы цвета видео — `SDR 8-bit Rec.709`, переключаемый `HDR 10-bit (HLG / HDR10 PQ Rec.2020)` с корректными метаданными контейнера, и `10-bit 4:2:0 LOG ACEScct (AP1)` с полным игнорированием крутилок вида (`Look` и основы тона), сохранением ББ/виньетки/шумодава до лога и переключаемым `View Assist` на экране (по умолчанию — плоский LOG) без второго прогона ISP. Заложи `VA1` и `VA6`. Сначала прочитай `user/video/README.md`, `user/video/results/{00,02}.md` и `crates/isp-model/src/output.rs`.

## Зачем

Главная фишка видео для мобильной кинематографии и цветокора — честный 10-битный логарифм `ACEScct` без скрытых подкрашиваний и качественный 10-битный HDR (переключаемый `HLG / PQ`). При этом экран не должен тратить двойной GPU-бюджет на отдельный проход ради `View Assist`.

## Наследство

- `isp-model`: рабочее пространство `Linear Rec.2020`, `OutputProfile` (сейчас на `Log/HDR` отдаёт `UnsupportedOutputProfile` — готовый шов из `14a`), `LookParams`.
- `isp-vulkan::video::VideoFastIsp`: слитый проход `Cell2x2 + HA 5×5 + 65³ 3D-LUT DualCenterCorner`, выход в `VideoOutputImage` (`A2B10G10R10`) с показом в кодер (`Identity`) и на экран (`SourceRotation`).
- Итоги `00` по тегам кодера `c2.qti.hevc.encoder.hdr` под `PQ` и `ACEScct`.

## Что уточнить у владельца до кода

1. **Кривая `View Assist` по умолчанию:** при включении `View Assist` на экране показывать классическую нейтральную Rec.709 S-кривую (`AgX` / `ACES` / `Rec.709` с нормальной точкой серого), чтобы удобно контролировать экспозицию и контраст при съёмке в плоский `ACEScct`? *(Рекомендация: нейтральная `AgX Rec.709` или `ACEScct → Rec.709` без крутилок `Look`, чтобы цвет соответствовал стандартному LUT грейдинга.)*
2. **Отображение `View Assist` на цветовых приборах (в будущем `CALIBRATE` или при анализе экспозиции):** при включённом `View Assist` наш собственный **AE** продолжает считать экспозицию строго по линейному RAW (до лога), как в `08a`? *(Да, инвариант экспонометрии сохраняется — просто подтвердить.)*

## Архитектура

- **`isp-model` (эталон на CPU):**
  - Реализация `OutputProfile::HdrHlgBt2020`, `OutputProfile::HdrPqBt2020` (SMPTE ST 2084 с настраиваемым `nominal_peak_nits`, например 1000 нит) и `OutputProfile::LogAcescctAp1`:
    - точные матрицы преобразования из рабочего `Linear Rec.2020` в `ACES AP1` (через `XYZ D65`, без аппроксимаций) и кусочная формула кодирования **ACEScct** (Academy S-2016-001: линейный участок ниже `0.0078125`, логарифмический выше; проверка до 1 ULP).
  - Инвариант `VD7`: в `IspParams::resolve` при `LogAcescctAp1` поля `look` (все крутилки, колёса, полосы, LUT вида) и кривая `tone_base` (`AgX/ACES/filmic`) **принудительно сбрасываются/обходятся** (никакого влияния на выход); при этом `white_balance`, `lens_shading` и `denoise` остаются активными до лог-кодирования.
  - Задел **`VA1`**: линейные значения `> 1.0` сохраняются вплоть до кривой HDR / ACEScct (нет раннего жёсткого клиппинга в `1.0`).
- **`isp-vulkan` (`VideoFastIsp`) + `gpu-vulkan` (`ImageCompositor` / `VideoEncoderTarget`):**
  - Поддержка `VideoFastIsp` всех 4 выходных профилей (`SdrRec709`, `HdrHlg`, `HdrPq`, `LogAcescct`) с проверкой точности квантования на 10-битном выходе `A2B10G10R10` / `P010` (если кодеру выгоднее `P010` или `A2B10G10R10` с правильным цветовым пространством — по итогам `00`).
  - **`View Assist` без второго прогона ISP (`VD7`):**
    - `VideoFastIsp` пишет **один раз** `ACEScct 10-bit` в `VideoOutputImage` для кодера.
    - Фрагментный шейдер композитора экрана (`image_compositor.frag`) при включённом `ViewAssistMode::Rec709Preview` на лету декодирует `ACEScct → Linear AP1 → Rec.709 (OETF)` прямо при выводе превью на экран. По умолчанию — `ViewAssistMode::FlatLog` (экран показывает честный плоский LOG).
    - Задел **`VA6`**: интерфейс композитора экрана оставляет место под будущие оверлеи видео-помощников (`zebra` / `peaking`), не блокируя проброс `View Assist`.
- **`android-shell` / `video-output` (метаданные кодера и контейнера):**
  - Для `HLG`: `COLOR_STANDARD_BT2020`, `COLOR_TRANSFER_HLG`, `COLOR_RANGE_LIMITED` (или по паритету `16b`).
  - Для `HDR10 (PQ)`: `COLOR_STANDARD_BT2020`, `COLOR_TRANSFER_ST2084`, статические HDR10 метаданные (`HDR_STATIC_INFO` Mastering Display + MaxCLL/MaxFALL).
  - Для `ACEScct LOG`: корректный `COLOR_RANGE_FULL/LIMITED` (сверить с `00`), теги без перекрашивания кодеком (чтобы DaVinci Resolve / Premiere открывали файл ровно с плоским `ACEScct` в 10-bit 4:2:0).

## Тесты

- **ПК (`isp-model` + `isp-vulkan` RADV):**
  - эталонные векторы `ACEScct` (чёрная точка, 18 % серый `0.18 → ~0.4135`, света `> 1.0` вплоть до `16.0+` — точное соответствие спецификации Academy S-2016-001);
  - **ключевой тест `VD7`:** при включённом `LogAcescct` выкрученные на максимум ручки `Look` (контраст, насыщенность, колёса, смена основы `AgX ↔ ACES`) дают **побитово идентичный** выход (diff = `0/0/0`) против нейтрального `Look`; смена ББ и виньетирования на том же кадре реально меняет выход;
  - паритет GPU ↔ CPU (`isp-vulkan` ↔ `isp-model`) для `HDR HLG`, `HDR10 PQ` и `ACEScct LOG` в 10 бит с явным допуском;
  - тест `View Assist`: выход в `VideoOutputImage` (кодеру) побитово не меняется при переключении `FlatLog ↔ Rec709Preview`, а выход на экран (`Swapchain`) в `Rec709Preview` соответствует эталонному `ACEScct → Rec.709`.
- **Телефон (`CPH2447`):**
  - запись реальных клипов `4K60 HLG`, `4K60 PQ` и `4K60 ACEScct 10-bit` → `ffprobe` подтверждает `hevc Main 10`, `yuv420p10le`, правильные `color_primaries / color_trc` для `HLG` и `PQ`;
  - визуальная проверка в DaVinci Resolve (или эквивалентным градиентным тестом в `ffmpeg`/Python): `ACEScct` ролик без бандинга в тенях/градиентах, штатный `ACEScct → Rec.709` transform восстанавливает нормальную картинку и цвета серой карты;
  - время `VideoFastIsp` на `4K60` остаётся в бюджете, `Debug VVL = 0/0`.

## Критерий выхода

- Все 4 цветовых профиля (`SDR8`, `HLG10`, `PQ10`, `ACEScct 10-bit 4:2:0 LOG`) и `View Assist` работают с нулевым вторым прогоном ISP, крутилки `Look` гарантированно не влияют на LOG, `ffprobe` и градационные тесты зелёные.
- Отчёт `user/video/results/03.md`, обновление `mem:core`, коммит и push.

Memories: `mem:core`, `mem:device/oneplus11-camera-facts`, `mem:conventions`.
