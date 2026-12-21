#!/usr/bin/env bash
# Smoke-сценарий на телефоне: запуск по intent-параметру и проверка строки результата.
#
#   scripts/device-smoke.sh [--variant debug|release] [--no-build] [--timeout SEC] [--artifacts-dir DIR]
#                           [--stages LIST] [--surface PLACE] [--scope-page PAGE] [--ab-window-ms MS] [--ab-pairs N] [--endurance-ms MS]
#                           [--unchanged-frame skip|always] [--exposure-controller own|vendor] [--metering-period N] [--neutral-card] [--keep-captures] [--stop-app-after]
#                           [--saturation-workloads LIST] [--saturation-measure-ms MS] [--saturation-warmup-ms MS]
#                           [--tone-base agx|aces|filmic|legacy] [--mosaic-path fused|cleaned_mosaic]
#                           [--video-probe-plan JSON] [--video-budget-plan JSON]
#                           [--video-path-ab JSON] [--late-latch disabled|before_camera_poll]
#                           [--encoder-operating-rate-percent N] [--encoder-max-b-frames N] [--encoder-muxer-write inline|decoupled]
#                           [--flight-recorder on|off] [--flight-recorder-layers all|none|имя[,имя]]
#                           [--flight-recorder-grid 4|8|16|32] [--flight-recorder-warp-grid full|summary_only]
#                           [--raw-scene on|off] [--pause-preview on|off]
#                           <сценарий>
#
# Сценарии (--timeout в скобках): hello, panic (debug), lifecycle, permission (60), motion, platform,
# render (120), render-lifecycle (400), ahb-import и gpu-fence (60); камера: camera-catalog (30, сверка с
# dumpsys), camera-stream (120), camera-evict (debug, 90; сам запускает системную камеру); поток 05:
# raw-stream (120), raw-stream-endurance (420), raw-stream-cpu-probe (debug, 60).
# Видеопроба 06a (denoise 06a): video-probe (180 по умолчанию; опциональный --video-probe-plan JSON, без одинарных кавычек):
# {"mode":"single"|"ab_power"|"endurance","width":3840,"height":2160,"fps":60,"format":"hlg10"|"sdr8","duration_ms":N,"audio":true|false,"keep_file":true|false,...}.
# Бюджет видеопути 11a: video-budget (длина плана + 90 с запаса; 60 с запись по умолчанию → 150): ОДНА запись через настоящий экран VIDEO
# с окном замера и честным счётом потерь за эту запись; план — --video-budget-plan JSON без одинарных кавычек (все поля необязательны):
# {"resolution":"720p"|"1080p"|"4k","fps":24|30|50|60,"color":"sdr"|"hlg"|"log","stabilization":"off"|"standard"|"action"|"horizon",
# "duration_ms":60000,"pre_record_ms":0,"actions":["pause_resume","still","zoom","flip_front","lens_tap","lens_pinch"],"dual_cam":false,"camera_screen":"keep_running",
# "gpu_work_suppression":["color_scopes","ui_overlay_drawing","viewfinder_denoise","screen_presentation"],"gpu_budget_fraction":0.7,
# "acceptance":"measure_only"|"enforce"}. Действия управления кадром (flight-recorder 05, приёмка слоёв exposure/white/focus; подтверждает ДВИЖОК камеры): metering_tap, lock_hold, lock_release (после lock_hold), ev_shift, ev_reset (после ev_shift), manual_exposure, auto_exposure (после manual_exposure; ev_shift между ними нельзя), white_phone, white_auto, white_manual; каждое один раз, на каждое нужно 3 с записи ((действий+1)×3000 мс). Пример: --video-budget-plan "{\"duration_ms\":40000,\"actions\":[\"metering_tap\",\"lock_hold\",\"lock_release\",\"ev_shift\",\"ev_reset\",\"manual_exposure\",\"auto_exposure\",\"white_phone\",\"white_auto\",\"white_manual\"]}" --flight-recorder on --flight-recorder-layers all video-budget. Фонарика среди действий нет: в записи значок скрыт. "horizon" в 4K только при fps 24 или 30 (решение 10.12.2026), иначе приложение отвергает план при старте. Без плана — 4K60 SDR standard, 60 с, measure_only. "pre_record_ms" (0..60000, по умолчанию 0) — пауза перед нажатием Record
# от момента, когда видеопуть взведён и стабилизатор работает: нужна, чтобы журнал начинался посреди жизни стабилизатора (предыстория журнала
# всего 2 с); к таймауту скрипта пауза прибавляется; значение вне диапазона приложение отвергает при старте (в логе имя поля). "actions_before_recording" (sim-05; тот же словарь, кроме pause_resume и still; при --raw-scene on тот же словарь, кроме pause_resume и still: действия 3A сцена подтверждает срезом движка, sim-05) — действия ДО нажатия Record: выполняются и подтверждаются, затем пауза "before_recording_settle_ms" (3000..60000, по умолчанию 3000: дольше предыстории журнала) — состояние в начале файла проверяется как «выставлено задолго до старта»; в таймаут скрипта они не входят, их покрывает запас 90 с. Отчёт: время по стадиям, потери за запись,
# бюджет GPU; ПК считает частоту файла по меткам пакетов ffprobe и печатает ОДНУ строку VIDEO_BUDGET_ROW {json} (в конце вывода, и у
# проваленного прогона тоже). enforce: частота файла не ниже 99 % плана, 0 пропавших кадров, 0 потерянных кадров, GPU в бюджете.
# --keep-captures оставляет файл на телефоне. Пример: scripts/device-smoke.sh --variant release --video-budget-plan '{"duration_ms":60000}' video-budget
# (в двойных кавычках оболочки: "{\"stabilization\":\"off\"}"; план с «Standard + пауза + фото + зум» — см. сессию 11a).
# A/B видеопути: --video-path-ab JSON (без одинарных кавычек) уходит extra'ом video_path_ab в render.video_path_ab; поля:
# {"encoder_write":"direct"|"copy_with_storage_usage"|"copy","preview_scale":"fit_screen"|"always_full"|"always_half",
# "encoder_image_count":{"at_least":{"count":5}}|{"surface_minimum_plus":{"extra":1}},
# "display_present":"after_gpu_done"(по умолчанию: показ экрана уходит, когда GPU закончил кадр; в режиме фото показ всегда сразу)|"immediately_after_submit"(прежнее поведение),
# "performance_hint":"off"(по умолчанию, поведение не меняется)|{"video_step":{"target_fraction":0.63}} (инструмент замера управления частотой GPU, пакет P7:
# пока видеопуть взведён, система через ADPF узнаёт длительность шага видео = GPU шага + CPU шага; цель = период кадров камеры × доля, доля 0.3..1.0,
# вне диапазона запуск отвергается; кадры экрана в это время отдельно не отчитываются. Сравнивать «с подсказкой / без» по секции timing.video_step_gpu.step_total
# (мс шага) и занятости GPU; секции отчёта video-budget: switches.performance_hint (значение) и performance_hint (session: active|unsupported|failed|pending,
# reports_sent, target_ms, last_actual_ms; last_actual_ms больше target_ms — система получила цель ниже фактической).
# Пример: --video-path-ab '{"performance_hint":{"video_step":{"target_fraction":0.63}}}' video-budget),
# "initial_gpu_work_suppression":["ui_overlay_drawing",...]} (screen_presentation через параметр запуска отвергается: его подавляет только план video-budget, и только внутри записи).
# --late-latch disabled|before_camera_poll — поздний захват кадра камеры (render.present_target.late_latch), только сценарии с экраном/камерой.
# --encoder-operating-rate-percent N — рабочая частота видеокодера (MediaFormat.KEY_OPERATING_RATE) в процентах от частоты файла: fps × N / 100
# (целое, 100..400; по умолчанию 100 — рабочая равна частоте файла, как было всегда). Для сравнения A/B «запас по рабочей частоте» на 4K60
# без пересборки; только сценарии видео (video, video-*). Значение вне 100..400 запуск отвергает; применённое число пишется в отчёт
# video-budget (applied.encoder_operating_rate_percent) и в журнал открытия кодера. Пример: --encoder-operating-rate-percent 150 video-budget
# --encoder-max-b-frames N — максимум B-кадров кодера (MediaFormat.KEY_MAX_B_FRAMES), целое 0..4. Без параметра ключ в формат не кладётся
# (решает драйвер, как было всегда); 0 — явный запрет B-кадров. Только сценарии видео; применённое значение — в отчёте video-budget
# (applied.encoder_max_b_frames, поля нет, если не задано) и в журнале открытия кодера.
# --encoder-muxer-write inline|decoupled — как писать сжатые пакеты в MediaMuxer: inline (умолчание) — поток слива кодера пишет сам до возврата
# буфера кодеру; decoupled — копия пакета в ограниченную очередь (64 пакета) и отдельный поток записи, буфер кодеру возвращается сразу.
# Только продуктовый MP4 на системном MediaMuxer (путь .mov и Rust-муксер уже развязаны очередью); отчёт: applied.encoder_muxer_write.
# --flight-recorder on|off — «чёрный ящик» (план flight-recorder, E16) на этот запуск: on — журнал включён, сильнее настройки
# (прогон всё равно идёт с -e settings_memory none, файл настроек владельца не трогается); off — выключен. Без флага — умолчание
# настроек (выключен). Журналы: /sdcard/Android/data/<пакет>/files/flight-recorder/, забирать `scripts/flight_recorder.py pull`.
# --flight-recorder-layers all|none|имя[,имя] — слои журнала на этот запуск: all — все (в том числе будущие), none — только основа,
# иначе имена слоёв через запятую (сейчас: processing_zoom — «Processing & Zoom», сводки шейдеров обработки; speed_encoder — «Speed & Encoder», скорость и кодер; stabilization — «Stabilization & Gyro», стабилизатор и гироскоп; denoise — «Denoise & Motion», шумодав и совмещение кадров; exposure — «Exposure», замеры автоматики, запросы и метка экспозиции; white — «White Balance», белое и подсказки HAL; focus — «Focus», автофокус и объектив). Сильнее слоёв из настроек;
# прогон идёт с -e settings_memory none, и это единственный способ задать слои без нажатий на экране. Неизвестное имя отвергает приложение
# при запуске (в логе имя поля flight_recorder.layers). Само по себе журнал не включает: нужен --flight-recorder on.
# --flight-recorder-grid 4|8|16|32 — сторона сетки зон сводки шейдера (4 → 4×4 зоны) на этот запуск. Сильнее сетки из настроек. Мельче сетка —
# точнее место события, но больше работы видеокарты и больше журнал. Без флага — сетка из настроек (4×4).
# --flight-recorder-warp-grid full|summary_only — подробность сетки искажения стабилизатора на этот запуск: full — полная сетка каждого
# кадра (около +18 МБ журнала в минуту в 1080p60), summary_only — только сводка в записи кадра. Сильнее тумблера «Full Warp Grid» в
# настройках; слой сам не включает (нужен --flight-recorder-layers stabilization или all). Без флага — решает настройка (сводка).
# --pause-preview on|off — тумблер «Pause Preview» (Настройки → Debug, FR106) на этот запуск: on — пока сцены раздаются по сети (тумблер «Share
# Scenes»), камера на тёплой паузе на любом экране, off — камера живая и во время раздачи. Сильнее настройки (умолчание «включено»); прогон
# идёт с -e settings_memory none, и это единственный способ задать паузу без нажатий на экране. В файл настроек не пишется. Неверное значение
# (не on и не off, пустое, с большой буквы) отвергается до телефона.
# --raw-scene on|off — тумблер «RAW Scene» (Настройки → Debug, sim-04) на этот запуск: on — кнопка записи в режиме ВИДЕО снимает RAW-сцену
# вместо видео (каталог: /sdcard/Android/data/<пакет>/files/raw-scenes/, забирать `scripts/raw_series_pull.py`), off — видео как обычно.
# Сильнее настройки; прогон идёт с -e settings_memory none, и это единственный способ включить сцену без нажатий на экране. В файл
# настроек не пишется. Включённая сцена сама включает журнал «чёрного ящика», даже если дан --flight-recorder off. Без флага — решает
# настройка (выключено). Неверное значение (не on и не off, пустое, с большой буквы) отвергается до телефона.
# RAW-сцена через video-budget (то же нажатие Record; ПК печатает строку RAW_SCENE_ROW и удаляет с телефона только СВОЮ закрытую сцену,
# --keep-captures её оставляет; действия сцены: zoom — кроп 2×, объектив не меняется; flip_front — переворот туда и обратно; lens_tap — тапом на .6
# и обратно, камера переоткрывается; lens_pinch — то же щипком: до 30 к/с обменом с прогретой соседней камерой, выше — с переоткрытием (FR98); dual_cam с flip_front — только сцена, от 13 с; still в плане при включённой сцене — ошибка плана): scripts/device-smoke.sh --variant release --raw-scene on --keep-captures --video-budget-plan '{"duration_ms":10000,"stabilization":"standard","actions":["zoom"]}' video-budget
# Замер слива кодера (ожидание пакета, замок, запись, возврат буфера) пишется всегда одной строкой журнала при остановке записи:
#   adb logcat -d -s FastiEncoderDrain   (ключ=значение; mode=inline|decoupled)
# Видоискатель 07: viewfinder (120; ISP за минуту: к/с, GPU, AWB, задержка, скриншоты; --neutral-card —
# ещё и «серая карта в центре вышла серой», телефон наведён на карту); viewfinder-latency (240; ABBA
# двух профилей baseline / tuned: 6 окон × 20 с = 120 с + запуск); viewfinder-stage-budget (~6 мин на строку, по умолчанию 9 строк = 3600;
# --stages levels,tone,whole_viewfinder — подмножество; --ab-window-ms 15000 — короткие окна для мс GPU;
# только на батарее, без кабеля); viewfinder-endurance
# (720; 10 минут, троттлинг); video-headroom-bench (720; стенд V4 16:9@60, 120 Гц — скрипт касается экрана).
# Цена работ GPU током 16a — viewfinder-stage-budget на НАСТОЯЩЕМ экране камеры. --surface bare_viewfinder (по умолчанию: экран
# снят, как раньше) | photo_screen (экран остаётся, режим PHOTO) | calibrate_screen (экран остаётся, драйвер свайпом открывает
# CALIBRATE: живой видоискатель + цветовой прибор на каждом кадре + стекло UI; в конце свайп обратно в PHOTO). Новые строки
# --stages (имена через запятую вместе со старыми): color_scopes (только calibrate_screen: приборы вкл/выкл), ui_overlay
# (photo_screen, calibrate_screen: рисование UI вкл/выкл), whole_product (photo_screen, calibrate_screen: продукт против «камеры
# без нашей обработки и UI», даёт базу camera_without_product_gpu), display_120hz (все места: 120 Гц с удерживаемым касанием
# против 60 Гц; драйвер держит палец ФОНОВОЙ командой input на всё окно A, окно проверяет реальную частоту показа),
# denoise (все места: шумодав видоискателя вкл/подавлен). Недопустимое
# сочетание строки и места — отказ Rust при initialize ДО замера. --ab-pairs N — число пар A/B на строку (по умолчанию 3,
# ≈ 6 окон по 60 с). Примеры: --surface photo_screen --stages ui_overlay,whole_product --timeout 1500 viewfinder-stage-budget;
# --surface calibrate_screen --stages color_scopes,ui_overlay,whole_product,display_120hz --timeout 2400 viewfinder-stage-budget.
# --scope-page histogram|waveform|luma_waveform|rgb_parade|vectorscope|cie — какую страницу цветового прибора меряет строка color_scopes
# (и весь продукт) на calibrate_screen (сессия 14s): после входа в раздел драйвер листает страницы свайпами по полю прибора, пока
# рендер не подтвердит запрос нужной; без параметра меряется страница, на которой раздел открылся (с 14s — HISTOGRAM,
# решение 335; чтобы сравнивать с замерами 14r, где раздел открывался на RGB WAVEFORM, укажите --scope-page waveform).
# --unchanged-frame skip|always — политика пропуска тиков без изменений (решение 214, сессия 16a): skip — тик без нового кадра
# камеры и без изменений UI не рисуется и не показывается; always — рисуется каждый тик (умолчание продукта до замера тока A/B).
# Нет флага — extra не передаётся, Rust берёт умолчание; другое значение — отказ скрипта.
# --tone-base agx|aces|filmic|legacy — модель основы тона (14o), только viewfinder и viewfinder-stage-budget: уходит extra'ом
# tone_base в конфиг `render.viewfinder.tone.base`, а проверка результата требует, чтобы отчёт показал именно её. Конфиг — лишь
# умолчание встроенных пресетов: у активного пресета владельца или сохранённых правок своя основа, и тогда флаг ничего не меняет;
# такой прогон падает с причиной, а не проходит на чужой основе. Строки вида 14o для --stages: look_tone_base_agx,
# look_tone_base_aces, look_tone_base_filmic (основа против legacy), look_layer (вид продукта против нейтрали на той же основе),
# look_wheels (колёса образца против без колёс), look_tone (ручки тона образца против без них), look_primaries (12 полосок
# образца 14t против без полосок); допустимы на всех трёх местах.
# --mosaic-path fused|cleaned_mosaic — путь мозаики видоискателя (сессия 08 / 08c denoise): уходит extra'ом `mosaic_path`
# в `render.viewfinder.mosaic_path` для сценариев с камерой. По умолчанию (без флага) extra не передаётся (`cleaned_mosaic`, DN92).
# --preview-scale full_sensor|screen_size — масштаб сетки превью видоискателя (сессия 08c): уходит extra'ом
# `preview_scale` в `render.viewfinder.preview_scale` для сценариев с камерой. По умолчанию extra не передаётся (`screen_size`, DN92).
# --dng-mode untouched|cleaned — режим записи DNG для сценария `capture` (сессия 10 `denoise`, DN9): уходит extra'ом `dng_mode`
# в `camera.scenarios.capture.dng_mode`.
# --denoise-mode off|chroma_only_3x3|bilateral_3x3|chroma_only_5x5|bilateral_5x5|chroma_only — режим базового шумодава для сценария `capture` (сессия 10 `denoise`): уходит
# extra'ом `denoise_mode` в `camera.scenarios.capture.denoise_mode`.
# --stop-app-after — после получения результата сделать am force-stop нашего пакета (иначе приложение остаётся на экране и греет
# телефон между замерами; по умолчанию выключено). Внешнее питание отвергает замер, как и раньше.
# Стенд насыщения 16a: gpu-saturation-bench (по умолчанию 14 работ × ~16 с + паузы ≈ 5 мин, --timeout 600; камера на время замера
# закрыта, экран снят, GPU делит только стенд; таблица «работа → к/с → мс/кадр → вердикт» в результате, проходы, шкала по шагам,
# тепло и состав сцены — строки FASTICAMERA_DETAIL, начало каждой работы — стадия workload_started для совмещения с журналом тепла).
# --saturation-workloads LIST — имена работ через запятую (viewfinder, scopes_waveform, scopes_parade, scopes_vectorscope_ycbcr,
# scopes_vectorscope_oklab, scopes_parade_gray, scopes_vectorscope_gray, compositor, display_photo, display_photo_recompose,
# display_calibrate, display_calibrate_recompose, headroom_v4, still; ИЛИ имя группы: baseline — эти 14 работ (умолчание),
# ui_ablation — 7 абляций прохода UI (display_{calibrate,photo}_{glass_only,no_glass,...}), isp_ablation — 14 абляций видоискателя
# (viewfinder_awb_never, viewfinder_awb_every_frame, viewfinder_without_<стадия>, viewfinder_minimal);
# look_cost — 12 работ цены вида (look_neutral, look_product, look_tone_base_{legacy,agx,aces,filmic}, look_without_wheels,
# look_wheels_sample, look_without_tone, look_tone_sample, look_without_primaries, look_primaries_sample; пары «вкл против выкл» в итоге — diff_vs=), look_parity — 16 работ паритета GPU
# с CPU-эталоном на телефоне (look_parity_{agx,aces,filmic,legacy}_{product,bands,wheels,tone}; в сводке parity: имя|ошибка|max_abs|допуск|вердикт,
# провал, если ошибка математики больше допуска: 1e-5, у рецептов с тронутыми полосами — именованный 3e-5),
# look_parity_primaries — 4 работы паритета стадии полосок 14t (look_parity_{agx,aces,filmic,legacy}_primaries, допуск стандартный 1e-5;
# отдельная группа, потому что 20 работ паритета разом не влезают в одну запись logcat), scopes_* печатают размер картинки прибора (scope_pictures: имя|ШxВ);
# неизвестное имя — отказ Rust при initialize;
# дайджест выхода каждой работы — в FASTICAMERA_DETAIL, «база → новое»: python3 scripts/smoke_checks_saturation.py compare A.txt B.txt),
# --saturation-measure-ms MS и --saturation-warmup-ms MS — окно замера и прогрев каждой работы (умолчание 10000 и 3000).
# Пример: --variant release --timeout 300 --saturation-workloads viewfinder,compositor --saturation-measure-ms 5000 gpu-saturation-bench.
# 3A 08: 3a (150; тап в центр и 4 угла, ручная выдержка 1/1000, EV, блокировка AE/AF, брекетинг 4 кадра, AWB;
# скриншоты на стадии awb_ready, --neutral-card — серая карта; для вопроса о регионах фокуса навести на сцену
# с ближним и дальним планом). 3A 08c: ae-trace (150; наш AE по ступенькам света: фото 36 с, видео 36 с, статика 20 с;
# телефон показывает на экране отсчёт «приготовься… 3, 2, 1» и «ЩЁЛКНИ ЛАМПОЙ» — владелец щёлкает лампой; сводка + ряд FASTICAMERA_DETAIL; нужен own AE).
# Стекло 11: glass (90; стекло поверх живого видоискателя: запуск + окно 30 с анимации — GPU-время кадра UI в бюджете,
# 0 пропусков кадров, скриншоты на стадии glass_live; гравитация — заметка, не провал; гоняется и в debug, и в release).
# Экран камеры 12: screen (180; экран iOS поверх видоискателя, скрипт делает касания: тапы фокуса, долгий тап — блокировка AE/AF,
# свайпы меню и шкалы EV, горизонтальные свайпы, клавиша громкости; на каждой стадии screen_gesture — один жест по adb; шаги Rust
# проверяет по следствиям на экране и в камере, GPU UI в бюджете; нужен РАЗБЛОКИРОВАННЫЙ телефон в портрете, камеру не закрывать).
# Зум 13: zoom (240; экран камеры остаётся на месте, сценарий сам кладёт в него тапы по кнопкам .6/1/2/1/.6, переворот на фронталку и
# назад и протяжку по ленте (колесо, вибрации); по каждому шагу — время «действие → смена объектива» и «действие → первый живой кадр
# новой камеры», удержанные кадры, частота, зеркало фронтальной; чёрных кадров там, где ждали картинку, должно быть 0; скрипт
# ничего не нажимает, телефон разблокирован, экран не трогать; цифры по шагам — строки FASTICAMERA_DETAIL).
# Тёплая камера 13b: standby (120; сценарий сам кладёт намерения объектива в ящик движка: греет соседа, обменивает роли туда и
# обратно повышением тёплой без переоткрытия, затем «не нужно»; по каждому шагу — время до готовности тёплой и до смены объектива,
# частота обеих задних камер (порог 55 к/с), счётчики потока кадров (кадры тёплой, leaked_leases = 0), отказов тёплой 0, после
# отпуска ни одной тёплой; скрипт ничего не нажимает, телефон разблокирован, экран не трогать).
# Снимок 14: capture (150; снимок на настоящем экране без скрипта-нажимателя: один HEIF, HEIF + DNG, вспышка On (14d: кадр по своему
# запросу, освещён по пикселям, вспышка сработает), вспышка Auto (наблюдение: сработает ли — зависит от света сцены) и серия из 10 нажатий по 100 мс; по каждому
# снимку — время «нажатие → кадр захвачен → сохранено», адреса файлов; сервис снимка обязан быть НАСТОЯЩИМ (запасной фейк — провал).
# После результата скрипт ПК проверяет каждый файл (MediaStore: is_pending 0, DCIM/Camera/, MIME, размеры; heif-info, DNG, exiftool/rawpy,
# системный ImageDecoder в debug-сборке) и УДАЛЯЕТ с телефона только файлы этого прогона; --keep-captures оставляет их владельцу.
# Видео 11: video (240; полный сквозной прогон UX видео на живом экране: поповер 4K·60, запись MP4 с паузой/стоп-кадром/зумом,
# `Settings → Video ›` + LOG + View Assist + 24-bit WAV MOV, фронтальная камера, Dual-Cam PiP, GPU UI <= 8.33 мс, ffprobe/ffmpeg и удаление своих клипов).
# Телефон разблокирован, экран не трогать).
# Шаги на телефоне — scripts/smoke_driver.py, ожидания — smoke_wait.py, smoke_checks*.py.
# raw-stream*, viewfinder, glass и 3a снимают два скриншота на стадии viewfinder_live (3a — awb_ready, glass — glass_live) в каталог артефактов ВНЕ
# репозитория: --artifacts-dir DIR либо свежий `mktemp -d` (путь печатается).
# --endurance-ms MS — длина viewfinder-endurance на этот запуск (camera.scenarios.power.endurance.duration_ms;
# 180000 — короткий замер тока для A/B «наш AE / вендорский»; не короче шага снимков 60 с — проверит Rust).
# --exposure-controller own|vendor — какая автоэкспозиция на этот запуск (camera.exposure_controller; без флага —
# умолчание конфига, own); годится для любого сценария, допустимость значения проверяет Rust при initialize.
# --metering-period N — частота замера нашей автоматики экспозиции на этот запуск: замер на каждом N-м кадре, N = 1…15 (1 — на каждом
# кадре). Поле app_config.launch_pins.metering_period: сильнее настройки «Metering rate» и в settings.json не пишется (прогон идёт с
# -e settings_memory none, и без закрепления умолчание настроек, 4, молча затёрло бы флаг). Без флага — выбор настроек (4). Для
# вендорского замера (--exposure-controller vendor) ничего не меняет: статистика кадра нужна только нашему AE. Диапазон проверяет и тут,
# и Rust при initialize.
# Память белой (camera.white_memory) и настройки (app_config) на прогонах выключены ВСЕГДА (-e white_memory none,
# -e settings_memory none): прогон не читает белую и настройки владельца и не портит их своими командами. Запуск без
# памяти белой к тому же не отмечает разовый перенос выбора белого сделанным (он случится при обычном запуске).
# device-deploy.sh память не трогает: владелец ставит приложение для жизни.
# Validation-слой есть только в debug-сборке: в release отчёт пишет validation.mode=disabled.
# Подробности отчёта — строки FASTICAMERA_DETAIL в выводе.
# Коды выхода: 0 — сценарий прошёл, 1 — сценарий упал, 2 — устройство не найдено,
# 3 — нет строки результата за таймаут, 4 — не собралось/не встало/не запустилось, 64 — неверный вызов.
#
# Разрешение камеры у пакета должно быть выдано (release: adb shell pm grant dev.fasticamera
# android.permission.CAMERA); экран разблокирован.
#
set -euo pipefail

# shellcheck source=lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    # Справка — вся шапка-комментарий файла (от второй строки до первой строки без «#»). Номера строк не
    # зашиваем: шапка растёт с каждым новым флагом, и зашитый диапазон молча обрезал её хвост (16a).
    awk 'NR > 1 { if ($0 !~ /^#/) exit; sub(/^# ?/, ""); print }' "${BASH_SOURCE[0]}" >&2
}

# video-budget: запас сверх длины записи и паузы перед ней (вход в режим, взвод пути, действия плана, стоп, сохранение файла) и длина
# записи плана по умолчанию (должна совпадать с `duration_ms` по умолчанию в `video_budget_config.rs`).
VIDEO_BUDGET_TIMEOUT_MARGIN_SECONDS=90
DEFAULT_VIDEO_BUDGET_DURATION_MS=60000

# Сколько плану video-budget нужно по часам, мс (печатает число): длина записи `duration_ms` плюс пауза `pre_record_ms`
# перед ней. Пустой план — умолчание; не JSON-объект, нецелое `duration_ms` или нецелое `pre_record_ms` — код 1 (скрипт
# отказывается ДО запуска, а не ждёт отказ Rust при initialize). Допустимость диапазонов проверяет Rust.
budget_plan_run_ms() {
    python3 - "$1" "$DEFAULT_VIDEO_BUDGET_DURATION_MS" <<'PY'
import json
import sys

plan_text, default_ms = sys.argv[1], int(sys.argv[2])
if not plan_text.strip():
    print(default_ms)
    sys.exit(0)
try:
    plan = json.loads(plan_text)
except json.JSONDecodeError:
    sys.exit(1)
if not isinstance(plan, dict):
    sys.exit(1)
duration = plan.get("duration_ms", default_ms)
if isinstance(duration, bool) or not isinstance(duration, int) or duration < 0:
    sys.exit(1)
pre_record = plan.get("pre_record_ms", 0)
if isinstance(pre_record, bool) or not isinstance(pre_record, int) or pre_record < 0:
    sys.exit(1)
print(duration + pre_record)
PY
}

variant="debug"
should_build=true
timeout_seconds=30
artifacts_dir=""
stages=""
surface=""
scope_page=""
ab_window_ms=""
ab_pairs=""
unchanged_frame=""
stop_app_after=false
endurance_ms=""
exposure_controller=""
metering_period=""
saturation_workloads=""
saturation_measure_ms=""
saturation_warmup_ms=""
tone_base=""
mosaic_path=""
preview_scale=""
dng_mode=""
denoise_mode=""
video_probe_plan=""
video_budget_plan=""
video_path_ab=""
late_latch=""
encoder_operating_rate_percent=""
encoder_max_b_frames=""
encoder_muxer_write=""
flight_recorder=""
flight_recorder_layers=""
flight_recorder_layers_given=false
flight_recorder_grid=""
flight_recorder_grid_given=false
flight_recorder_warp_grid=""
flight_recorder_warp_grid_given=false
raw_scene=""
raw_scene_given=false
pause_preview=""
pause_preview_given=false
timeout_given=false
neutral_card=false
keep_captures=false
scenario=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --variant) variant="${2:-}"; shift 2 ;;
        --no-build) should_build=false; shift ;;
        --timeout) timeout_seconds="${2:-}"; timeout_given=true; shift 2 ;;
        --artifacts-dir) artifacts_dir="${2:-}"; shift 2 ;;
        --stages) stages="${2:-}"; shift 2 ;;
        --surface) surface="${2:-}"; shift 2 ;;
        --scope-page) scope_page="${2:-}"; shift 2 ;;
        --ab-window-ms) ab_window_ms="${2:-}"; shift 2 ;;
        --ab-pairs) ab_pairs="${2:-}"; shift 2 ;;
        --unchanged-frame) unchanged_frame="${2:-}"; shift 2 ;;
        --stop-app-after) stop_app_after=true; shift ;;
        --endurance-ms) endurance_ms="${2:-}"; shift 2 ;;
        --exposure-controller) exposure_controller="${2:-}"; shift 2 ;;
        --metering-period) metering_period="${2:-}"; shift 2 ;;
        --saturation-workloads) saturation_workloads="${2:-}"; shift 2 ;;
        --saturation-measure-ms) saturation_measure_ms="${2:-}"; shift 2 ;;
        --saturation-warmup-ms) saturation_warmup_ms="${2:-}"; shift 2 ;;
        --tone-base) tone_base="${2:-}"; shift 2 ;;
        --mosaic-path) mosaic_path="${2:-}"; shift 2 ;;
        --preview-scale) preview_scale="${2:-}"; shift 2 ;;
        --dng-mode) dng_mode="${2:-}"; shift 2 ;;
        --denoise-mode) denoise_mode="${2:-}"; shift 2 ;;
        --video-probe-plan) video_probe_plan="${2:-}"; shift 2 ;;
        --video-budget-plan) video_budget_plan="${2:-}"; shift 2 ;;
        --video-path-ab) video_path_ab="${2:-}"; shift 2 ;;
        --late-latch) late_latch="${2:-}"; shift 2 ;;
        --encoder-operating-rate-percent) encoder_operating_rate_percent="${2:-}"; shift 2 ;;
        --encoder-max-b-frames) encoder_max_b_frames="${2:-}"; shift 2 ;;
        --encoder-muxer-write) encoder_muxer_write="${2:-}"; shift 2 ;;
        --flight-recorder) flight_recorder="${2:-}"; shift 2 ;;
        --flight-recorder-layers) flight_recorder_layers="${2:-}"; flight_recorder_layers_given=true; shift 2 ;;
        --flight-recorder-grid) flight_recorder_grid="${2:-}"; flight_recorder_grid_given=true; shift 2 ;;
        --flight-recorder-warp-grid) flight_recorder_warp_grid="${2:-}"; flight_recorder_warp_grid_given=true; shift 2 ;;
        --raw-scene) raw_scene="${2:-}"; raw_scene_given=true; shift 2 ;;
        --pause-preview) pause_preview="${2:-}"; pause_preview_given=true; shift 2 ;;
        --neutral-card) neutral_card=true; shift ;;
        --keep-captures) keep_captures=true; shift ;;
        -h|--help) usage; exit "$EXIT_OK" ;;
        -*) log_error "неизвестный аргумент: $1"; usage; exit "$EXIT_USAGE" ;;
        *)
            if [[ -n "$scenario" ]]; then
                log_error "сценарий уже задан ($scenario), лишний аргумент: $1"
                exit "$EXIT_USAGE"
            fi
            scenario="$1"; shift ;;
    esac
done

if [[ -z "$scenario" ]]; then
    log_error "не задан сценарий"
    usage
    exit "$EXIT_USAGE"
fi
if ! package="$(package_for_variant "$variant")"; then
    log_error "вариант должен быть debug или release, а не '$variant'"
    exit "$EXIT_USAGE"
fi
if [[ "$scenario" == "video-probe" && "$timeout_given" == false ]]; then
    timeout_seconds=180
fi
if [[ "$scenario" == "video-record-matrix" && "$timeout_given" == false ]]; then
    timeout_seconds=240
fi
if [[ "$scenario" == "video-color-profiles" && "$timeout_given" == false ]]; then
    timeout_seconds=150
fi
if [[ "$scenario" =~ ^video-audio-(profiles|clap)$ && "$timeout_given" == false ]]; then
    timeout_seconds=150
fi
if [[ "$scenario" == "video-storage-otg" && "$timeout_given" == false ]]; then
    timeout_seconds=150
fi
if [[ "$scenario" == "video-stab-probe" && "$timeout_given" == false ]]; then
    timeout_seconds=180
fi
if [[ "$scenario" == "video-stab-handheld" && "$timeout_given" == false ]]; then
    timeout_seconds=240
fi
if [[ "$scenario" == "video-lens-flip" && "$timeout_given" == false ]]; then
    timeout_seconds=180
fi
if [[ "$scenario" == "video-dual-cam" && "$timeout_given" == false ]]; then
    timeout_seconds=180
fi
if [[ "$scenario" == "video" && "$timeout_given" == false ]]; then
    timeout_seconds=240
fi
if [[ "$scenario" =~ ^video-record-(pause-still|interrupt|sound-check)$ && "$timeout_given" == false ]]; then
    timeout_seconds=120
fi
if [[ -n "$video_probe_plan" && "$scenario" != "video-probe" ]]; then
    log_error "--video-probe-plan имеет смысл только для video-probe"
    exit "$EXIT_USAGE"
fi
if [[ "$video_probe_plan" == *"'"* ]]; then
    log_error "--video-probe-plan не может содержать одинарную кавычку"
    exit "$EXIT_USAGE"
fi
# План video-budget: JSON на устройстве разбирает оболочка, поэтому в одинарных кавычках без одинарной кавычки внутри.
if [[ -n "$video_budget_plan" && "$scenario" != "video-budget" ]]; then
    log_error "--video-budget-plan имеет смысл только для video-budget"
    exit "$EXIT_USAGE"
fi
if [[ "$video_budget_plan" == *"'"* ]]; then
    log_error "--video-budget-plan не может содержать одинарную кавычку"
    exit "$EXIT_USAGE"
fi
# Таймаут video-budget по умолчанию — длина записи из плана плюс запас на вход в режим, стоп и сохранение файла.
if [[ "$scenario" == "video-budget" && "$timeout_given" == false ]]; then
    if ! budget_run_ms="$(budget_plan_run_ms "$video_budget_plan")"; then
        log_error "--video-budget-plan: не JSON-объект, либо duration_ms или pre_record_ms не целое неотрицательное число: '$video_budget_plan'"
        exit "$EXIT_USAGE"
    fi
    timeout_seconds=$(( (budget_run_ms + 999) / 1000 + VIDEO_BUDGET_TIMEOUT_MARGIN_SECONDS ))
fi
# A/B видеопути и поздний захват — параметры конфига рендера; допустимость значений проверяет Rust при initialize.
video_family_pattern='^(video|video-.*)$'
if [[ -n "$video_path_ab" && ! "$scenario" =~ $video_family_pattern ]]; then
    log_error "--video-path-ab имеет смысл только для видеосценариев (video, video-*), а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ "$video_path_ab" == *"'"* ]]; then
    log_error "--video-path-ab не может содержать одинарную кавычку"
    exit "$EXIT_USAGE"
fi
if [[ -n "$late_latch" && ! "$late_latch" =~ ^(disabled|before_camera_poll)$ ]]; then
    log_error "--late-latch ждёт disabled или before_camera_poll, а не '$late_latch'"
    exit "$EXIT_USAGE"
fi
# Границы повторяют MIN/MAX_OPERATING_RATE_PERCENT из crates/android-shell/src/encoder_operating_rate.rs (сверяет тест
# scripts/tests/test_smoke_device_script_operating_rate.py); Rust всё равно отвергает значение вне границ, это лишь ранний отказ.
if [[ -n "$encoder_operating_rate_percent" ]] &&
    { [[ ! "$encoder_operating_rate_percent" =~ ^[0-9]+$ ]] || ((10#$encoder_operating_rate_percent < 100 || 10#$encoder_operating_rate_percent > 400)); }; then
    log_error "--encoder-operating-rate-percent ждёт целое от 100 до 400, а не '$encoder_operating_rate_percent'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$encoder_operating_rate_percent" && ! "$scenario" =~ ^(video|video-.*)$ ]]; then
    log_error "--encoder-operating-rate-percent имеет смысл только для сценариев видео, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
# Предел повторяет MAX_B_FRAMES_LIMIT из crates/android-shell/src/encoder_experiment.rs (сверяет тест
# scripts/tests/test_smoke_device_script_video_budget.py); Rust всё равно отвергает значение вне предела, это лишь ранний отказ.
if [[ -n "$encoder_max_b_frames" ]] &&
    { [[ ! "$encoder_max_b_frames" =~ ^[0-9]+$ ]] || ((10#$encoder_max_b_frames > 4)); }; then
    log_error "--encoder-max-b-frames ждёт целое от 0 до 4, а не '$encoder_max_b_frames'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$encoder_muxer_write" && ! "$encoder_muxer_write" =~ ^(inline|decoupled)$ ]]; then
    log_error "--encoder-muxer-write ждёт inline или decoupled, а не '$encoder_muxer_write'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$flight_recorder" && ! "$flight_recorder" =~ ^(on|off)$ ]]; then
    log_error "--flight-recorder ждёт on или off, а не '$flight_recorder'"
    exit "$EXIT_USAGE"
fi
# Пустое значение флага (`--flight-recorder-layers ""`) — тоже ошибка, а не «флаг не дан»: поэтому отдельные признаки `*_given`.
if [[ "$flight_recorder_layers_given" == true && ! "$flight_recorder_layers" =~ ^(all|none|[a-z][a-z0-9_]*(,[a-z][a-z0-9_]*)*)$ ]]; then
    log_error "--flight-recorder-layers ждёт all, none или имена слоёв через запятую (processing_zoom, speed_encoder, stabilization, denoise, exposure, white, focus), а не '$flight_recorder_layers'"
    exit "$EXIT_USAGE"
fi
if [[ "$flight_recorder_grid_given" == true && ! "$flight_recorder_grid" =~ ^(4|8|16|32)$ ]]; then
    log_error "--flight-recorder-grid ждёт 4, 8, 16 или 32, а не '$flight_recorder_grid'"
    exit "$EXIT_USAGE"
fi
if [[ "$flight_recorder_warp_grid_given" == true && ! "$flight_recorder_warp_grid" =~ ^(full|summary_only)$ ]]; then
    log_error "--flight-recorder-warp-grid ждёт full или summary_only, а не '$flight_recorder_warp_grid'"
    exit "$EXIT_USAGE"
fi
# Пустое значение — тоже ошибка (флаг дан, но без значения), как у слоёв и сетки журнала.
if [[ "$raw_scene_given" == true && ! "$raw_scene" =~ ^(on|off)$ ]]; then
    log_error "--raw-scene ждёт on или off, а не '$raw_scene'"
    exit "$EXIT_USAGE"
fi
if [[ "$pause_preview_given" == true && ! "$pause_preview" =~ ^(on|off)$ ]]; then
    log_error "--pause-preview ждёт on или off, а не '$pause_preview'"
    exit "$EXIT_USAGE"
fi
if [[ ( -n "$encoder_max_b_frames" || -n "$encoder_muxer_write" ) && ! "$scenario" =~ ^(video|video-.*)$ ]]; then
    log_error "--encoder-max-b-frames и --encoder-muxer-write имеют смысл только для сценариев видео, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$late_latch" && ! "$scenario" =~ ^(video|video-.*|viewfinder|viewfinder-.*|screen|zoom|3a|glass|capture|standby)$ ]]; then
    log_error "--late-latch имеет смысл только для сценариев с видоискателем камеры, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$stages" && ! "$stages" =~ ^[a-z0-9_]+(,[a-z0-9_]+)*$ ]]; then
    log_error "--stages ждёт имена строк через запятую (levels,tone,whole_viewfinder), а не '$stages'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$stages" && "$scenario" != "viewfinder-stage-budget" ]]; then
    log_error "--stages имеет смысл только для viewfinder-stage-budget"
    exit "$EXIT_USAGE"
fi
# Место замера — одно из трёх имён (их точный набор проверит и Rust при initialize).
if [[ -n "$surface" && ! "$surface" =~ ^(bare_viewfinder|photo_screen|calibrate_screen)$ ]]; then
    log_error "--surface ждёт bare_viewfinder, photo_screen или calibrate_screen, а не '$surface'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$surface" && "$scenario" != "viewfinder-stage-budget" ]]; then
    log_error "--surface имеет смысл только для viewfinder-stage-budget"
    exit "$EXIT_USAGE"
fi
# Страница прибора — одно из пяти имён словаря (точный набор и сочетание с местом замера проверит Rust при initialize).
if [[ -n "$scope_page" && ! "$scope_page" =~ ^(histogram|waveform|luma_waveform|rgb_parade|vectorscope|cie)$ ]]; then
    log_error "--scope-page ждёт histogram, waveform, luma_waveform, rgb_parade, vectorscope или cie, а не '$scope_page'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$scope_page" && "$scenario" != "viewfinder-stage-budget" ]]; then
    log_error "--scope-page имеет смысл только для viewfinder-stage-budget"
    exit "$EXIT_USAGE"
fi
# Политика пропуска тиков — только skip или always; имя поля Rust проверит ещё раз при initialize.
if [[ -n "$unchanged_frame" && "$unchanged_frame" != "skip" && "$unchanged_frame" != "always" ]]; then
    log_error "--unchanged-frame ждёт skip или always, а не '$unchanged_frame'"
    exit "$EXIT_USAGE"
fi
# Число пар A/B — только целое положительное число; границы проверит Rust при initialize.
if [[ -n "$ab_pairs" && ! "$ab_pairs" =~ ^[1-9][0-9]*$ ]]; then
    log_error "--ab-pairs ждёт целое число пар, а не '$ab_pairs'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$ab_pairs" && "$scenario" != "viewfinder-stage-budget" ]]; then
    log_error "--ab-pairs имеет смысл только для viewfinder-stage-budget"
    exit "$EXIT_USAGE"
fi
# Длина окна A/B — только целое число мс; границы (длиннее прогрева) проверит Rust при initialize.
if [[ -n "$ab_window_ms" && ! "$ab_window_ms" =~ ^[1-9][0-9]*$ ]]; then
    log_error "--ab-window-ms ждёт целое число миллисекунд, а не '$ab_window_ms'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$ab_window_ms" && "$scenario" != "viewfinder-stage-budget" ]]; then
    log_error "--ab-window-ms имеет смысл только для viewfinder-stage-budget"
    exit "$EXIT_USAGE"
fi
# Длина прогона на выносливость — только целое число мс; нижнюю границу (шаг снимков) проверит Rust при initialize.
if [[ -n "$endurance_ms" && ! "$endurance_ms" =~ ^[1-9][0-9]*$ ]]; then
    log_error "--endurance-ms ждёт целое число миллисекунд, а не '$endurance_ms'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$endurance_ms" && "$scenario" != "viewfinder-endurance" ]]; then
    log_error "--endurance-ms имеет смысл только для viewfinder-endurance"
    exit "$EXIT_USAGE"
fi
# Имя автоэкспозиции — own или vendor; точный набор значений и тут, и в Rust (ExposureControllerKind).
if [[ -n "$exposure_controller" && ! "$exposure_controller" =~ ^(own|vendor)$ ]]; then
    log_error "--exposure-controller ждёт own или vendor, а не '$exposure_controller'"
    exit "$EXIT_USAGE"
fi
# Частота замера автоматики — целое 1…15 без ведущих нулей (диапазон словаря настроек; Rust проверит ещё раз при initialize).
if [[ -n "$metering_period" && ! "$metering_period" =~ ^([1-9]|1[0-5])$ ]]; then
    log_error "--metering-period ждёт целое число от 1 до 15, а не '$metering_period'"
    exit "$EXIT_USAGE"
fi
# Стенд насыщения: имена работ — только строчные буквы, цифры и «_» через запятую (набор имён проверит Rust при initialize);
# длины окон — целые миллисекунды (границы проверит Rust).
if [[ -n "$saturation_workloads" && ! "$saturation_workloads" =~ ^[a-z0-9_]+(,[a-z0-9_]+)*$ ]]; then
    log_error "--saturation-workloads ждёт имена работ через запятую (viewfinder,compositor), а не '$saturation_workloads'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$saturation_measure_ms" && ! "$saturation_measure_ms" =~ ^[1-9][0-9]*$ ]]; then
    log_error "--saturation-measure-ms ждёт целое число миллисекунд, а не '$saturation_measure_ms'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$saturation_warmup_ms" && ! "$saturation_warmup_ms" =~ ^[1-9][0-9]*$ ]]; then
    log_error "--saturation-warmup-ms ждёт целое число миллисекунд, а не '$saturation_warmup_ms'"
    exit "$EXIT_USAGE"
fi
if [[ ( -n "$saturation_workloads" || -n "$saturation_measure_ms" || -n "$saturation_warmup_ms" ) && "$scenario" != "gpu-saturation-bench" ]]; then
    log_error "--saturation-* имеют смысл только для gpu-saturation-bench"
    exit "$EXIT_USAGE"
fi
# Модель основы — одно из четырёх имён (точный набор и тут, и в Rust: `ToneBaseModel`). Проверка «показана именно она» есть
# только у сценариев, чей отчёт несёт основу; остальным флаг отвергаем, чтобы он не оставался молчаливо непроверенным.
if [[ -n "$tone_base" && ! "$tone_base" =~ ^(agx|aces|filmic|legacy)$ ]]; then
    log_error "--tone-base ждёт agx, aces, filmic или legacy, а не '$tone_base'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$tone_base" && "$scenario" != "viewfinder" && "$scenario" != "viewfinder-stage-budget" ]]; then
    log_error "--tone-base имеет смысл только для viewfinder и viewfinder-stage-budget (их отчёт показывает основу)"
    exit "$EXIT_USAGE"
fi
if [[ -n "$mosaic_path" && ! "$mosaic_path" =~ ^(fused|cleaned_mosaic)$ ]]; then
    log_error "--mosaic-path ждёт fused или cleaned_mosaic, а не '$mosaic_path'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$mosaic_path" && ! "$scenario" =~ ^(viewfinder|viewfinder-latency|viewfinder-stage-budget|viewfinder-endurance|screen|zoom|3a|glass|capture|standby)$ ]]; then
    log_error "--mosaic-path имеет смысл только для сценариев с видоискателем камеры, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$dng_mode" && ! "$dng_mode" =~ ^(untouched|cleaned)$ ]]; then
    log_error "--dng-mode ждёт untouched или cleaned, а не '$dng_mode'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$dng_mode" && "$scenario" != "capture" ]]; then
    log_error "--dng-mode имеет смысл только для capture, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$denoise_mode" && ! "$denoise_mode" =~ ^(off|chroma_only_3x3|bilateral_3x3|chroma_only_5x5|bilateral_5x5|chroma_only)$ ]]; then
    log_error "--denoise-mode ждёт off, chroma_only_3x3, bilateral_3x3, chroma_only_5x5 или bilateral_5x5, а не '$denoise_mode'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$denoise_mode" && "$scenario" != "capture" ]]; then
    log_error "--denoise-mode имеет смысл только для capture, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$preview_scale" && ! "$preview_scale" =~ ^(full_sensor|screen_size)$ ]]; then
    log_error "--preview-scale ждёт full_sensor или screen_size, а не '$preview_scale'"
    exit "$EXIT_USAGE"
fi
if [[ -n "$preview_scale" && ! "$scenario" =~ ^(viewfinder|viewfinder-latency|viewfinder-stage-budget|viewfinder-endurance|screen|zoom|3a|glass|capture|standby)$ ]]; then
    log_error "--preview-scale имеет смысл только для сценариев с видоискателем камеры, а не '$scenario'"
    exit "$EXIT_USAGE"
fi
if [[ "$neutral_card" == true && "$scenario" != "viewfinder" && "$scenario" != "3a" ]]; then
    log_error "--neutral-card имеет смысл только для viewfinder и 3a"
    exit "$EXIT_USAGE"
fi
if [[ "$keep_captures" == true && "$scenario" != "capture" && "$scenario" != "video" && "$scenario" != "video-budget" ]]; then
    log_error "--keep-captures имеет смысл только для capture, video и video-budget"
    exit "$EXIT_USAGE"
fi
if [[ ! "$timeout_seconds" =~ ^[0-9]+$ ]]; then
    log_error "--timeout ждёт целое число секунд, а не '$timeout_seconds'"
    exit "$EXIT_USAGE"
fi

# Сценариям со скриншотами нужен каталог артефактов: без явного — свежий временный (вне репозитория).
if [[ -z "$artifacts_dir" ]] && scenario_takes_screenshots "$scenario"; then
    artifacts_dir="$(mktemp -d -t fasticamera-smoke-XXXXXX)" || {
        log_error "не удалось создать временный каталог артефактов"
        exit "$EXIT_USAGE"
    }
fi
if [[ -n "$artifacts_dir" ]]; then
    mkdir -p "$artifacts_dir" || {
        log_error "не удалось создать каталог артефактов '$artifacts_dir'"
        exit "$EXIT_USAGE"
    }
    log_step "каталог артефактов (скриншоты): $artifacts_dir"
fi

serial="$(find_device_serial)" || exit "$EXIT_NO_DEVICE"

if [[ "$should_build" == true ]]; then
    build_apk "$variant" || exit "$EXIT_BUILD_OR_INSTALL_FAILED"
fi
install_apk "$serial" "$variant" || exit "$EXIT_BUILD_OR_INSTALL_FAILED"

# Разрешение камеры возвращаем в любом исходе (в том числе по Ctrl+C). Ловушка ставится ДО сброса:
# частично выполненный сброс тоже надо откатить. Код выхода скрипта ловушка не меняет.
restore_permission_on_exit() {
    restore_camera_permission "$serial" "$package" ||
        log_error "не удалось вернуть разрешение камеры $package: выдайте вручную (adb -s $serial shell pm grant $package $CAMERA_PERMISSION)"
}
if scenario_resets_camera_permission "$scenario"; then
    trap restore_permission_on_exit EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    reset_camera_permission "$serial" "$package" || {
        log_error "не удалось сбросить разрешение камеры $package"
        exit "$EXIT_BUILD_OR_INSTALL_FAILED"
    }
fi

stop_other_variants "$serial" "$variant" || {
    log_error "не удалось остановить прочие варианты приложения перед запуском"
    exit "$EXIT_BUILD_OR_INSTALL_FAILED"
}
since_epoch="$(device_epoch_timestamp "$serial")"
start_activity "$serial" "$package" -e scenario "$scenario" ${stages:+-e stages "$stages"} \
    ${surface:+-e surface "$surface"} \
    ${scope_page:+-e scope_page "$scope_page"} \
    ${ab_window_ms:+-e ab_window_ms "$ab_window_ms"} \
    ${ab_pairs:+-e ab_pairs "$ab_pairs"} \
    ${unchanged_frame:+-e unchanged_frame "$unchanged_frame"} \
    ${endurance_ms:+-e endurance_ms "$endurance_ms"} \
    ${saturation_workloads:+-e saturation_workloads "$saturation_workloads"} \
    ${saturation_measure_ms:+-e saturation_measure_ms "$saturation_measure_ms"} \
    ${saturation_warmup_ms:+-e saturation_warmup_ms "$saturation_warmup_ms"} \
    ${exposure_controller:+-e exposure_controller "$exposure_controller"} \
    ${metering_period:+-e metering_period "$metering_period"} \
    ${tone_base:+-e tone_base "$tone_base"} \
    ${mosaic_path:+-e mosaic_path "$mosaic_path"} \
    ${preview_scale:+-e preview_scale "$preview_scale"} \
    ${dng_mode:+-e dng_mode "$dng_mode"} \
    ${denoise_mode:+-e denoise_mode "$denoise_mode"} \
    ${video_probe_plan:+-e video_probe_plan "'$video_probe_plan'"} \
    ${video_budget_plan:+-e video_budget_plan "'$video_budget_plan'"} \
    ${video_path_ab:+-e video_path_ab "'$video_path_ab'"} \
    ${late_latch:+-e late_latch "$late_latch"} \
    ${encoder_operating_rate_percent:+-e encoder_operating_rate_percent "$((10#$encoder_operating_rate_percent))"} \
    ${encoder_max_b_frames:+-e encoder_max_b_frames "$((10#$encoder_max_b_frames))"} \
    ${encoder_muxer_write:+-e encoder_muxer_write "$encoder_muxer_write"} \
    ${flight_recorder:+-e flight_recorder "$flight_recorder"} \
    ${flight_recorder_layers:+-e flight_recorder_layers "$flight_recorder_layers"} \
    ${flight_recorder_grid:+-e flight_recorder_grid "$flight_recorder_grid"} \
    ${flight_recorder_warp_grid:+-e flight_recorder_warp_grid "$flight_recorder_warp_grid"} \
    ${raw_scene:+-e raw_scene "$raw_scene"} \
    ${pause_preview:+-e pause_preview "$pause_preview"} \
    -e white_memory none \
    -e settings_memory none ||
    exit "$EXIT_BUILD_OR_INSTALL_FAILED"

# Дополнительные флаги проверки результата (пустой массив — без флагов).
wait_options=()
if [[ "$neutral_card" == true ]]; then
    wait_options+=(--neutral-card)
fi
if [[ "$keep_captures" == true ]]; then
    wait_options+=(--keep-captures)
fi
if [[ -n "$tone_base" ]]; then
    wait_options+=(--expect-tone-base "$tone_base")
fi
log_step "ожидание FASTICAMERA_RESULT сценария $scenario (до $timeout_seconds с)"
# Без exec: после проверки надо отработать ловушку восстановления разрешения.
if python3 "$FASTICAMERA_ROOT/scripts/smoke_wait.py" \
    --serial "$serial" \
    --since-epoch "$since_epoch" \
    --package "$package" \
    --scenario "$scenario" \
    --timeout "$timeout_seconds" \
    ${artifacts_dir:+--artifacts-dir "$artifacts_dir"} \
    "${wait_options[@]}"; then
    smoke_exit_code=0
else
    smoke_exit_code=$?
fi
# После результата (любого исхода) остановить НАШЕ приложение: оно остаётся на экране и греет телефон между замерами.
# Ошибка остановки печатается, но код выхода сценария не меняет.
if [[ "$stop_app_after" == true ]]; then
    log_step "остановка $package после результата"
    adb -s "$serial" shell am force-stop "$package" ||
        log_error "не удалось остановить $package: остановите вручную (adb -s $serial shell am force-stop $package)"
fi
exit "$smoke_exit_code"
