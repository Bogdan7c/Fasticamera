# Итог сессии flight-recorder sim-09 — виртуальные часы

**Дата:** 22.12.2026  
**ПК:** Radeon 780M (RADV)  
**Телефон:** OnePlus CPH2447  
**Статус:** сделано с оговоркой: пять сценариев приёмки красные на обеих сборках, старой и новой, по одним и тем же порогам (раздел 3)

---

## Коротко

- **Вся программа берёт время в одном месте.** Движок камеры, рендер, поток кадров, снимок, запись и журнал читают порт часов. На телефоне за ним настоящие часы, на ПК — часы сцены.
- **Пауза — стоп-кадр RAW, а камера живая** (FR123, решение владельца): зум, меню, белое и снимок работают на стоящем кадре.
- **Есть шаг по кадрам, скорость 0,05–16× и предельная**, а для точных повторов — полная заморозка с подачей ровно одного кадра.
- **Прямое чтение часов запрещено проверкой границ.** Законные исключения перечислены поимённо, с причиной.

## 1. Архитектура

| Где | Что |
|---|---|
| `shell-contract::time_source` | Порт (E164): три шкалы одного момента — сроки, касания и такт, метки — и «сколько спать по-настоящему до срока». Здесь же настоящие часы, одни на Android и ПК |
| `PlatformParts.time` | Единственный вход: сборка приложения раздаёт часы всем частям |
| `frame-journal::JournalClock` | Узкий порт метки: журнал — лист графа и не знает, чьи это часы |
| `CameraSource::time()` | На ПК часы даёт источник кадров; без источника — настоящие |
| `replay-camera::SceneTime` | Часы сцены (E166): начинаются у первой метки сцены, сдвиг на первом витке нулевой; виток, стоп-кадр и простой вставляют время; назад не идут |

Мимо порта остались только замеры длительности и ожидания настоящего железа (E165).

**Отличие от файла сессии.** Файл предлагал останавливать на паузе всё. Владелец выбрал живую камеру на стоп-кадре, поэтому «стоит всё» стало отдельной командой `freeze`.

## 2. Темп на ПК

| Команда `ctl` | Что делает |
|---|---|
| `pause` / `resume` | Стоп-кадр: кадр подаётся снова в записанном темпе, датчики неподвижны, приложение живёт |
| `step [N]` | Сдвинуть стоп-кадр |
| `speed X` / `speed max` | Темп; флаг запуска `--speed` |
| `freeze` / `unfreeze` | Часы приложения стоят совсем |
| `step-exact` | На стоящих часах — ровно один следующий кадр |

Проверено на настоящей сцене 60 к/с: на паузе кадр 348 повторился 420 раз за 7 с; `step 5` дал 353; точный шаг — ровно следующий кадр (354 → 355); на 0,25× подача 15,0 к/с.

**Предельная скорость**, кадров сцены в секунду (release, без окна; параллельно шли другие сборки, поэтому это нижняя оценка):

| | Превью | Запись |
|---|---|---|
| Фото, сцена 60 к/с | 126 | — |
| Фото, сцена 30 к/с | 167–176 | — |
| 1080p60 | 333 / 314 | 272 / 232 |
| 4K60 | 156 / 153 | 153 / 143 |

На 4× сцена 60 к/с требует 240 к/с: 1080p дал 239, фото — 196, 4K — 164, дальше не пускает видеокарта. Записи без потерь.

## 3. Приёмка на телефоне

Только release, парами «старая → новая» (E151, FR111). Старая сборка — коммит `sim-08`, новая — рабочее дерево сессии. Скрипты приёмки в сессии не менялись.

### 3.1. Записи

`video-budget`, 30 с, стабилизация standard, журнал без слоёв, порядок A-B-B-A, старт на статусе 0.

| | Старая, 1 | Новая, 2 | Новая, 3 | Старая, 4 |
|---|---|---|---|---|
| **1080p60:** кадров / потерь | 1813 / 0 | 1813 / 0 | 1813 / 1 (камера) | 1813 / 0 |
| Видеошаг на GPU, p50 / p95, мс | 10,2 / 11,7 | 10,8 / 11,8 | 10,8 / 12,0 | 10,8 / 11,9 |
| Видеошаг на CPU, p50 / p95, мс | 0,9 / 3,0 | 0,8 / 2,3 | 0,9 / 2,7 | 0,9 / 2,4 |
| **4K60:** кадров / потерь | 1820 / 2 | 1816 / 0 | 1422 / 397 | 1423 / 393 |
| Нагрев на старте | нет | moderate | severe | severe |
| Видеошаг на GPU, p50 / p95, мс | 12,6 / 14,7 | 12,6 / 14,7 | 19,1 / 22,0 | 19,1 / 22,1 |
| Видеошаг на CPU, p50 / p95, мс | 0,7 / 2,5 | 0,8 / 2,4 | 1,5 / 6,3 | 1,4 / 6,6 |

На сильном нагреве обе сборки одинаково падают до 47 к/с. Время шага не выросло.

**Журналы** сверены у всех восьми записей: виды записей одни и те же, дыр в номерах нет, метка записи отстоит от метки сенсора одинаково (медиана 46–48 мс, на перегретой записи 55).

### 3.2. Набор сценариев (FR109)

Первый проход шёл сразу после 4K60, на статусе 3, и части сценариев был дан слишком короткий срок ожидания. Поэтому 11 сценариев повторены после остывания (старт: статус 0, батарея 35 °C), в обратном порядке: сначала новая.

| Сценарий | Старая | Новая | Причина красного |
|---|---|---|---|
| `platform`, `hello`, `motion`, `render`, `ahb-import`, `gpu-fence`, `camera-catalog`, `lifecycle`, `viewfinder`, `glass`, `3a`, `screen`, `camera-stream` | прошёл | прошёл | — |
| `zoom` | не прошёл | не прошёл | поток фронталки 26,8 / 26,6 к/с при пороге 27,0 |
| `standby` | не прошёл | не прошёл | 54,5–54,9 / 54,7 к/с при пороге 55 |
| `raw-stream` | не прошёл | не прошёл | на экране 3111 / 3113 кадров при пороге 3242 |
| `capture` | не прошёл | не прошёл | 4 / 4 отказа нажатия при допуске 3, задержка до 158 / 163 мс при 150 |
| `video` | зависание на `HoldFront` | не прошёл иначе | у новой все шаги пройдены, но частота файлов 45–47 к/с |

Числа — «старая / новая». В этих пяти строках критерий «набор зелёный» буквально не выполнен, но старая сборка краснеет там же и на столько же: поведение не изменилось. Почти те же пороги краснели в `sim-06`; `raw-stream` тогда проходил, причина не разбиралась.

**Зависание `HoldFront`** (бэклог `sim-06`, FR112) в обоих проходах случилось на старой сборке и ни разу на новой: дефект не привязан к одной сборке.

### 3.3. Остальное

Новые release и debug стоят на телефоне, контрольные суммы совпали с собранными, `hello` прошёл у обеих. После сборки APK менялись только части для ПК, в APK они не входят. `permission` и RAW-сцена на телефоне в этой сессии не прогонялись.

## 4. Что нашлось и починено

- **Точный шаг со стоп-кадра** подавал тот же кадр ещё раз.
- **Обычный кадр съедал заказанный шаг**, если часы останавливали посреди его подачи. Нашла сверка, гонка повторена тестом.
- **Точный шаг в фото** не исполнялся: на стоящих часах не было такта, рендер не забирал кадр, и очередь стояла. Теперь такт раз в период просит перерисовать тот же миг, время при этом не идёт.
- **Сроки двух камер и движка снимков** не были закрыты тестами — закрыты.

## 5. Тесты

| Что проверяется | Где |
|---|---|
| Срок срабатывает ровно в своё виртуальное время | `camera-core/src/runtime_time_tests.rs`, `render-loop/tests/render_thread_virtual_time.rs`, `photo-output/tests/service_deadline_clock.rs`, `raw-series-recorder/tests/scene_deadlines_clock.rs` |
| Одни часы доходят до всех частей собранного приложения | `fasticamera-app/tests/assembled_app/port_clock.rs` |
| Стоп-кадр: приложение живёт, снимок — именно этого кадра, дальше идёт следующий | `tools/desktop/tests/scene_tempo.rs` |
| Точный шаг: один кадр, между шагами время стоит — в записи и в фото | там же |
| 0,25×, 4× и предел: длительность жеста — по часам сцены, камера не перезапускается, новых пометок нет | там же |
| Такт на стоящих часах | `desktop-platform/src/vsync/vsync_tests.rs` |
| Проверка границ падает на новом прямом чтении | `scripts/tests/test_crate_boundaries.py` |

**Не закрыто тестом:** замена порта на настоящие часы внутри `video_control/driver.rs::now()`, `video_steps.rs`, `camera_painter.rs`, `frame_accounting.rs` и `journal/screen.rs` собранным стендом не ловится. Новое чтение в них ловит проверка границ.

## 6. Ограничения

Записаны в бэклог README: выход из видеорежима на ПК ≈3 с, стоп записи на замороженных часах, снимок в записи медленнее 0,6×, старт записи сцены на стоящих часах, возраст кадра в диагностике, порядок строк при равном `t`, длинный жест на медленном темпе.

Оконная панель с кнопками темпа проверена тестами, глазами её никто не смотрел.

## 7. Опись мест чтения времени

Прямых чтений в коде вне тестов осталось 291 в 95 файлах; ни одно из них не решает, когда сработать сроку сцены. Свежая опись: `python3 scripts/check-crate-boundaries.py --list-clock-reads`.

### Место, где часы создаются или подключаются

| Файл | Мест | Зачем |
|---|---|---|
| `android-shell/src/android/aaudio_capture.rs` | 2 | метка настоящего микрофона телефона |
| `camera-core/src/runtime.rs` | 3 | упрощённые конструкторы для стендов подставляют настоящие часы; продуктовый вход требует порт |
| `desktop-platform/src/app/launch.rs` | 2 | без источника с часами приложение идёт по настоящим |
| `fasticamera-app/src/android_platform/mod.rs` | 2 | здесь телефон подставляет за порт настоящие часы |
| `fasticamera-app/src/camera_wiring.rs` | 2 | вход для стендов без порта |
| `fasticamera-app/src/clock_offset.rs` | 3 | метки батареи и смещение часов по умолчанию |
| `fasticamera-app/src/flight_recorder/journal_time.rs` | 1 | часы журнала до привязки порта |
| `frame-journal/src/clock.rs` | 3 | настоящие часы меток по умолчанию |
| `replay-camera/src/scene_time.rs` | 5 | сами часы сцены: ведут виртуальное время от настоящего |
| `shell-contract/src/time_source.rs` | 9 | сам порт часов и ручные часы тестов |

### Ожидание настоящего железа, диска, сети или потока

| Файл | Мест | Зачем |
|---|---|---|
| `android-shell/src/android/power_sampler.rs` | 3 | темп опроса настоящей батареи |
| `app-config/src/writer.rs` | 4 | темп записи настроек на диск |
| `camera-android/src/android/cpu_frame_read.rs` | 4 | ожидание fence видеокарты или камеры |
| `camera-android/src/retired_readers.rs` | 3 | возврат буферов при закрытии бэкенда |
| `camera-core/src/handle.rs` | 2 | вызывающий ждёт ответа потока камеры |
| `desktop-platform/src/agent/app_clock.rs` | 3 | команда агента ждёт хода часов приложения не дольше настоящего предела |
| `desktop-platform/src/app/scenarios.rs` | 2 | страховка от зависшего сценария |
| `desktop-platform/src/stubs/silent_audio.rs` | 2 | предел ожидания блока тишины на стоящих часах |
| `fasticamera-app/src/flight_recorder/battery_current/worker.rs` | 2 | темп опроса настоящего датчика тока |
| `fasticamera-app/src/flight_recorder/control.rs` | 2 | ответ потока журнала |
| `fasticamera-app/src/flight_recorder/environment.rs` | 5 | свежесть показаний батареи и ответ её потока |
| `fasticamera-app/src/scenario/background_job.rs` | 2 | срок фоновой проверки сценария |
| `fasticamera-app/src/scene_platform/stream_control.rs` | 2 | пересборка потоков камеры |
| `fasticamera-app/src/scene_recording/start.rs` | 2 | ответ потока рендера |
| `fasticamera-app/src/video_control/service.rs` | 2 | завершение потока службы видео |
| `fasticamera-app/src/video_recording/mov_session.rs` | 2 | ответ аппаратного кодера |
| `fasticamera-app/src/video_recording/render_confirm.rs` | 6 | ответ потока рендера |
| `fasticamera-app/src/white_memory/writer.rs` | 2 | темп записи белого на диск |
| `frame-journal/src/writer/line_sink.rs` | 2 | темп сброса журнала на диск |
| `gpu-vulkan/src/saturation/slots.rs` | 3 | ожидание fence |
| `gpu-vulkan/src/swapchain/state.rs` | 10 | ожидание картинки экрана и замер отправки кадра |
| `isp-vulkan/src/viewfinder/background_prewarm.rs` | 8 | фоновая сборка шейдеров на процессоре и её замер |
| `lan-share/src/connection.rs` | 2 | сеть: сроки соединений |
| `lan-share/src/head_reader.rs` | 3 | сеть: сроки соединений |
| `lan-share/src/server.rs` | 2 | сеть: сроки соединений |
| `raw-frame-stream/src/stream/hub.rs` | 8 | поток-потребитель ждёт кадр; замер замка |
| `raw-series-recorder/src/stream_worker.rs` | 9 | возврат ячейки с диска и цена стадий |
| `raw-series-recorder/src/writer_stage.rs` | 10 | опрос колец датчиков и цена фаз |
| `render-loop/src/mailbox.rs` | 3 | сон на ящике команд и задержка квитанции |
| `render-loop/src/pipeline_cache_store.rs` | 7 | запись кэша пайплайнов на диск |
| `render-loop/src/thread/latch_sleep.rs` | 2 | предохранитель: на стоящих часах поток обязан вернуться к командам |
| `render-loop/src/thread/worker.rs` | 16 | темп статуса, повтор цепочки показа, замеры итерации |
| `render-loop/src/thread/worker/display_wait.rs` | 4 | ожидание такта: команды замечаются и на стоящих часах |
| `render-loop/src/vulkan_backend.rs` | 3 | темп сохранения кэша; настоящие часы до выдачи порта |
| `render-loop/src/vulkan_backend/camera/session/video_encoder_steps.rs` | 2 | простой видеокарты перед закрытием кодера |
| `render-loop/src/vulkan_backend/camera/session/video_teardown.rs` | 2 | простой видеокарты при разборе видеопути |
| `render-loop/src/vulkan_backend/camera/still/engine.rs` | 1 | зависание видеокарты на снимке |
| `render-loop/src/vulkan_backend/camera/video_still/heif_tail.rs` | 4 | предел жизни хвоста HEIF |
| `render-loop/src/vulkan_backend/screen_snapshot.rs` | 2 | ответ потока рендера на снимок экрана |
| `render-loop/src/vulkan_backend/session/screen_present.rs` | 2 | готовность кадра на видеокарте |
| `replay-camera/src/playback/reaper.rs` | 3 | возврат буферов при закрытии |
| `replay-camera/src/services/audio.rs` | 2 | чтение звука возвращается и на стоящих часах |
| `shell-contract/src/vsync.rs` | 4 | поток ждёт тика или толчка |

### Дата и время суток (имена файлов, EXIF), не темп

| Файл | Мест | Зачем |
|---|---|---|
| `app-config/src/file.rs` | 1 | имя карантинного файла настроек |
| `desktop-platform/src/storage.rs` | 1 | имя папки прогона |
| `fasticamera-app/src/scene_platform/recorder_ports.rs` | 1 | дата сцены |
| `fasticamera-app/src/still_wall_clock.rs` | 1 | дата снимка |
| `fasticamera-app/src/video_recording/encoder_port.rs` | 1 | имя видеофайла |
| `fasticamera-app/src/video_recording/still_worker.rs` | 1 | имя и дата видеофото |
| `fasticamera-app/src/white_memory/file.rs` | 1 | имя карантинного файла белого |
| `frame-journal/src/service.rs` | 1 | дата начала записи в заголовке |
| `look-presets/src/file.rs` | 1 | имя карантинного файла пресетов |

### Только замер длительности

| Файл | Мест | Зачем |
|---|---|---|
| `camera-android/src/android/full_result_copy.rs` | 2 | цена копии ответа камеры |
| `fasticamera-app/src/flight_recorder/mux_packets.rs` | 2 | длительность записи пакета |
| `fasticamera-app/src/saturation_bench/runner.rs` | 2 | окно стенда насыщения видеокарты |
| `fasticamera-app/src/scenario/gpu_saturation.rs` | 4 | окно стенда насыщения видеокарты |
| `fasticamera-app/src/scene_recording/running.rs` | 5 | длительность остановки и закрытия сцены |
| `gpu-vulkan/src/saturation.rs` | 5 | окно и кадры стенда насыщения |
| `gpu-vulkan/src/swapchain/present_fences.rs` | 2 | длительность ожидания показа |
| `gpu-vulkan/src/swapchain/state/deferred_present.rs` | 3 | длительность показа |
| `gpu-vulkan/src/video_encoder_target/attach_timing.rs` | 3 | стадии подключения кодера |
| `isp-vulkan/src/viewfinder/variants.rs` | 8 | время сборки вариантов шейдера |
| `motion-calibration/src/pipeline.rs` | 2 | время расчёта на ПК |
| `raw-series-recorder/src/timed_sink.rs` | 2 | время накопителя |
| `render-loop/src/path_timing/loop_timing.rs` | 2 | сводки стадий потока |
| `render-loop/src/path_timing/recorder.rs` | 1 | сводки стадий потока |
| `render-loop/src/thread/worker/video_steps.rs` | 1 | длительность шагов видео |
| `render-loop/src/vulkan_backend/camera/pipelines/denoise_summaries.rs` | 2 | время сборки пайплайнов |
| `render-loop/src/vulkan_backend/camera/pipelines/front_levels.rs` | 2 | время сборки пайплайнов |
| `render-loop/src/vulkan_backend/camera/pipelines/video_chain/tail_summary.rs` | 2 | время сборки пайплайнов |
| `render-loop/src/vulkan_backend/camera/session.rs` | 2 | время процессора на запись кадра |
| `render-loop/src/vulkan_backend/camera/session/encoder_attach.rs` | 2 | задержка подключения кодера |
| `render-loop/src/vulkan_backend/camera/session/record.rs` | 1 | прореживание текстового лога |
| `render-loop/src/vulkan_backend/camera/session/step_cpu_stages.rs` | 3 | стадии шага на процессоре |
| `render-loop/src/vulkan_backend/camera/session/video_path.rs` | 2 | длительность опроса видеофото |
| `render-loop/src/vulkan_backend/camera/session/video_step_meter.rs` | 6 | время процессора на шаг и отчёт системе |
| `render-loop/src/vulkan_backend/camera/session/video_steps.rs` | 1 | прореживание текстового лога |
| `render-loop/src/vulkan_backend/camera/still/vulkan_gpu/workshop.rs` | 2 | отладочный лог мастерской снимка |
| `render-loop/src/vulkan_backend/camera/video_path/encoder.rs` | 4 | длительности кодера |
| `render-loop/src/vulkan_backend/camera/video_path/encoder_attach.rs` | 6 | подключение кодера в отдельном потоке |
| `render-loop/src/vulkan_backend/session/camera_painter.rs` | 2 | приём команды подключения кодера |
| `render-loop/src/vulkan_backend/session/metered_frame.rs` | 1 | длительность кадра экрана |
| `render-loop/src/vulkan_backend/session/timing.rs` | 2 | время процессора кадра для выбора линии |
| `replay-camera/src/playback/feeder_report.rs` | 1 | достигнутая частота подачи |
| `replay-camera/src/playback/lag.rs` | 1 | сколько настоящего времени держится отставание |
