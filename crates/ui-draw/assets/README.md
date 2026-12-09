# Ассеты ui-draw: шрифт и иконки

Всё здесь — вход для `build.rs` (решения 81, 87, 88 плана `user/foundation/`). Что и как запекать, задаёт
`bake.json`; в приложение попадает только готовый SDF-атлас и таблицы, сам шрифт и SVG не встраиваются.
Ассеты Apple (SF, SF Symbols) не используются (решение 12).

Снимок источников: 19 ноября 2026.

## Шрифт

| Файл | Источник | SHA-256 |
|---|---|---|
| `fonts/Inter-VF.ttf` | Inter 4.001, вариативный (оси `opsz` 14–32, `wght` 100–900), репозиторий `google/fonts`, путь `ofl/inter/Inter[opsz,wght].ttf`, коммит `cc5661d43cd4f9aad5567033a8e15ca28dc35c86` (последний по `ofl/inter` на дату снимка) | `29160a80ff49ddcab2c97711247e08b1fab27a484a329ce8b813d820dc559031` |
| `fonts/OFL.txt` | Лицензия SIL OFL 1.1, Copyright 2020 The Inter Project Authors, оттуда же | `5b9321a4298cfeb6b34354164a1c3afc3db114569984c502b9b35d988fd58c57` |

Почему вариативный файл, а не статические инстансы из релиза `rsms/inter`: один файл вместо двух и больше,
оба нужных начертания получаются координатами осей прямо в `bake.json` (`regular` — `wght` 400,
`semibold` — `wght` 600), а добавить третье начертание — одна строка манифеста. Лицензия та же (OFL).

Ось `opsz` задана 14 (оптический размер «для текста»): подписи камеры 11–20 pt, это ближе к SF Text, чем к
Display. Оба начертания используют один `opsz` — разные оптические размеры внутри одного экрана дали бы
скачки ширины. Выбор — стартовый `[estimate]`, меняется правкой `bake.json`.

## Иконки

Исходные SVG лежат как есть; лицензия каждого набора — рядом.

| Файл | Источник | SHA-256 |
|---|---|---|
| `icons/phosphor/lightning.svg` | Phosphor Icons (MIT), `phosphor-icons/core`, `assets/regular/`, коммит `2b75f3ad12b420c9504ef05df8d2564a28f8500e` | `3a50c776266b21812f8ec5b5a841a81f54aa942569a31eb03a36fb0a5bfbe66e` |
| `icons/phosphor/lightning-slash.svg` | там же | `e0444fc03c39d830ed46d38c2a633b01c69fcb7f740022aafe07cad04a66146f` |
| `icons/phosphor/lightning-a.svg` | там же — автовспышка (молния с «A»), решение 153 | `e4df6e557f2f0aa125d2ca1bf3b274ebae6b26e1d7e099a5a74c328dfcaade1f` |
| `icons/phosphor/camera-rotate.svg` | там же | `c7f308fd058ac9c62cf8164ea5d4ae6e5513199cf348d70d57a8e1a6f62c8ee3` |
| `icons/phosphor/caret-up.svg` | там же | `bccc26004e73e5de783ac6dde607e3671e776261d81972ccdbd296b4aca21ca9` |
| `icons/phosphor/sun.svg` | там же | `8df1c7b747774f8b2c1fe353b1b785c74aac35bfa50f2ed7d8d9a85a4191b2ac` |
| `icons/phosphor/LICENSE` | MIT, Copyright 2023 Phosphor Icons | `b5b1f1da112d18ea2147decfd48ddc1bf2b5aeb6c265381579340e95b15a2bb2` |
| `icons/lucide/grid-3x3.svg` | Lucide (ISC), `lucide-icons/lucide`, `icons/`, коммит `742ea78395b4122e13fd46743caba5140f47fb66` | `6c24155397cf0e751c05931bae68e67e4fe0fd58baeb7b29e9f80c90ed1d5194` |
| `icons/phosphor/timer.svg` | там же (`timer`) — таймер | `eccb04ff7903c451948aba91d91606eba71d9e050ed52b9e14a0e11199379d0e` |
| `icons/phosphor/x.svg` | там же (`x`) — закрыть панель/меню | `7397b15e1fa66eaf6ff9b59fe91d483cb5c3bcf75b2fe052097ab6f0593b513a` |
| `icons/phosphor/arrow-counter-clockwise.svg` | там же — сброс экспозиции | `4eb160d5ae781107c674481ac081962e6bce6281a646129e6c3f960b9dd5dac6` |
| `icons/phosphor/dots-six.svg` | там же — кнопка меню Camera Controls («шесть точек», `layout.md`/`behavior.md`; `dots-nine` не взят: у Apple шесть) | `98d4801caca44a0be87d8aa5c63d3c31834047e5c0a862d7d751f33266332bbc` |
| `icons/lucide/ratio.svg` | Lucide (ISC), `lucide-icons/lucide`, `icons/ratio.svg`, коммит `742ea78395b4122e13fd46743caba5140f47fb66` — соотношение сторон (у Phosphor аналога нет, `assets.md`); два пересекающихся скруглённых прямоугольника 12×20 и 20×12, `stroke` ширины 2 | `d30cb7b90d5164cfe6b14457cc0e333143a0a1e5ebdc281ba64facaf7eaf3125` |
| `icons/own/level.svg` | **Своя** (лицензия проекта), нарисована в сессии 12 для пункта меню Level: у Phosphor и Lucide уровня нет (`assets.md`). viewBox 24, `stroke` ширины 2 с круглыми концами: горизонт с разрывом в центре (`M5 12h5`, `M14 12h5`) и два коротких боковых штриха (`M2 9v6`, `M22 9v6`) | `cc07f860b145327898bba2b5f1ca3415de814f9f7c0756b34ffc20fc0bf19eab` |
| `icons/own/zoom-marker-triangle.svg` | **Своя** (лицензия проекта), нарисована в сессии 13 (правка после c8631a6) для маркера колеса зума: у iOS маркер — жёлтый треугольник 3,3 × 8,7 pt (`docs/ios-camera/layout.md`, `[measured: R00]`, правило 96). viewBox 24, `fill`: треугольник на весь квадрат — основание вдоль верха `M0 0H24`, вершина внизу (12, 24); экран растягивает квадрат до 3,3 × 8,7 pt. Направление вершины (к центру диска) — `[estimate]`, в замере не снято | `e4345338ac58cecd8a09220abd175bc016978730be32360aec8fec0471c274b3` |
| `icons/phosphor/device-mobile.svg` | там же (`device_mobile` — кнопка «Phone» панели белого (белое телефона), план white-balance) | `db1f74b205590c98d61f61dff7b1f702eddd5a9e15eec7d9681798054ccb757a` |
| `icons/phosphor/cloud.svg` | там же (`cloud` — «облачно» в кнопках света) | `a72f1f201500924d20a30d7190a3277e411ab526d5b71a6f6a91b0812a09c669` |
| `icons/phosphor/tree.svg` | там же (`tree` — «тень») | `a4878c574c4ff8fcac43187573f5dfb4cb6788f709314eb47564e2ad6681980f` |
| `icons/phosphor/lightbulb.svg` | там же (`lightbulb` — «лампа») | `b61e4d9685a1d74e579a7dbbe0d5222bdf8dcdcaf5b67825a17ff45363e4fadd` |
| `icons/phosphor/house.svg` | там же (`house` — «домашняя» лампа) | `180e9259e99e23da197b59b19394d006d6a5d33e384cc2b9c8381cb0214a5716` |
| `icons/phosphor/magic-wand.svg` | там же (`regular`, тот же коммит `2b75f3ad…`; `magic-wand` — кнопка «Auto» панели белого, слежение за белым телефона, план white-balance 04) | `91081dfdad19006625f8a40a64ea967bb77ecf3d11cebda06c25b217b228dc12` |
| `icons/phosphor/gear.svg` | там же (`regular`, коммит `2b75f3ad…`; `gear` — вход в полные настройки, решение 354) | `5c0cb3ba307c72babf78d952d9140c682ff30307fedc7fbb87c9a293c1e2fd64` |
| `icons/phosphor/caret-right.svg` | там же (`chevron_right` — «›» в строке списка, сессия 16) | `e6dec01e074807965b7f3146b976a9b5e82c31d9c2c88aeb52e77cc2ab16c1d7` |
| `icons/phosphor/caret-left.svg` | там же (`chevron_left` — «назад» в шапке страницы, сессия 16) | `623bf248fe21a8170344e168aaac2e174119cea5d7c5d0fb0dc84f581009475f` |
| `icons/phosphor/check.svg` | там же (`check` — галочка выбранного варианта, сессия 16) | `cbb89a8c42f283d4f846eb935e05d88c1be04462f16480e068c0f82b9ce40b12` |
| `icons/own/pause.svg` | **Своя** (лицензия проекта), нарисована в видео-сессии 10 (`pause` — кнопка паузы записи) | `e3cc9a717686c7ab0f17bd4ecd192e4ed810517b2de4ee8eb4fdd40e4fefd866` |
| `icons/own/play.svg` | **Своя** (лицензия проекта), нарисована в видео-сессии 10 (`play` — продолжить запись после паузы) | `57dfbfe55a86efd81b785fd794519edd043ddc17fa2179954490156f11128fca` |
| `icons/own/lock.svg` | **Своя** (лицензия проекта), нарисована в видео-сессии 10 (`lock` — замок фиксации QuickTake) | `f740b40d0f6b1adafb737a69cb9f2b317b81c7df94e6b620245773d1da64cc5a` |
| `icons/own/dual-cam.svg` | **Своя** (лицензия проекта), нарисована в видео-сессии 10 (`dual_cam` — кнопка и статус Dual-Cam PiP) | `bf1c96fff915e9e4a75bf751943e8c8f9ac579842644d3e30a809dfb9efd7d71` |
| `icons/own/stabilization.svg` | **Своя** (лицензия проекта), нарисована в видео-сессии 10 (`stabilization` — стабилизация видео) | `b13e15c178e7ec98e5c3870a0e43db6bc1798f16a4d4582574168d7fcc5d00f8` |
| `icons/own/view-assist.svg` | **Своя** (лицензия проекта), нарисована в видео-сессии 10 (`view_assist` — View Assist для LOG) | `b784fd613e0a1fce5430eea38c988f089e343f9588494c061f5b39bf6b919f4c` |
| `icons/lucide/LICENSE` | ISC, Copyright 2026 Lucide Icons and Contributors | `b495047bd93a9b06913511076f504daba17d5bbeb3e0650f3bb53a4220329c57` |

Phosphor — иконки-заливки (`kind: fill`, ненулевая обмотка), Lucide — иконка-контур (`kind: stroke`,
ширина штриха 2 единицы viewBox 24 — доказывает путь «расстояние до средней линии минус полуширина»).
Набор из 31 иконки (25 + 6 собственных видео-иконок `pause`, `play`, `lock`, `dual_cam`, `stabilization`, `view_assist` в сессии 10 плана `video`). Панель белого (план `user/white-balance`, сессия 02) добавила шесть: `device_mobile`, `sun`, `cloud`, `tree`, `lightbulb`, `house` — SVG Phosphor `regular` того же закреплённого коммита. `sun` — второй идентификатор на тот же файл `sun.svg`, что и `exposure`: «Солнце» кнопок света и значок Exposure могут разойтись без правки друг друга; цена — одна лишняя ячейка атласа. Первые 14: 6 стартовых плюс 6 для экрана камеры v1 (сессия 12: `timer`, `aspect_ratio`, `close`, `reset`, `controls_menu` взяты как есть из закреплённых коммитов; `level` — своя, см. таблицу; 13-я — своя `zoom_marker_triangle`, сессия 13; 14-я — `flash_auto` (`lightning-a`), сессия 14d). `RAW` — подписью, шестерёнка настроек — сессия 16.

## Манифест `bake.json`

JSON без комментариев, поэтому пояснения здесь. Разбор строгий: неизвестное поле — ошибка сборки.

* `faces` — начертания (`name` → вариант `FontFace`), `axes` — координаты осей.
* `charset` — ASCII 0x20–0x7E, кириллица А–я, Ё, ё (имена пресетов владельца, сессия 14b) плюс
  `× − – — ° … · ’ “ ” ± • ƒ` (множитель зума, минус экспозиции, диапазоны, градусы, многоточие, кавычки, диафрагма). Любой символ вне набора вёрстка отвергает ошибкой.
* `disabled_features` — `calt`, `liga`, `clig` выключены: вёрстка на телефоне знает только продвижение,
  кернинг пар и табличные цифры (`tnum`), контекстные формы Inter (например, поднятое двоеточие в «4:3»)
  не поддерживаются сознательно (решение 87).
* `atlas.em_texels = 64`: подписи 11–34 pt × 2,4545 px/pt = 27–83 px, типичная 49 px (20 pt) — атлас чуть
  больше кегля, увеличение при показе 1,1–1,2× (анимации) и до ~1,3× для самых крупных подписей остаётся в
  зоне, где SDF почти не скругляет углы (решение 88).
* `atlas.spread_texels = 6`: расстояние хранится до 6 текселей от края — этого хватает для сглаживания
  края на 1–2 px при любом показе, для контура/тени вокруг букв и для запаса при анимации масштаба.
  Больше — раздувает ячейки (площадь растёт квадратично), меньше — не хватает на контуры.
* `atlas.icon_texels = 64`: сторона квадрата viewBox иконки в атласе (иконки ~24–30 pt = 60–74 px).
* `icons[].id` → вариант `IconId`; `stroke_width` обязателен для `stroke` и сверяется с атрибутом
  `stroke-width` в SVG (расхождение — ошибка сборки).
