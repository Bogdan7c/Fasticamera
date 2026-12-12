# «Чёрный ящик» (журнал покадрового состояния) — памятка агенту

План `user/flight-recorder/` (решения FR1–FR19, E1–E19). Сессия 01 (11–12.12.2026) построила скелет и ось времени видео. Следующие сессии (01a, 02–08) добавляют слои; эту памятку дополняет каждая.

## Как владелец приносит задачу
«Вот видос и журнал, на 1:05 началась ерунда» / «не нравится стаб тут». Журнал есть, только если в настройках включён Settings → Debug → Flight Recorder (на экране камеры жёлтый значок «Debug») или запуск шёл с `-e flight_recorder on`. Журнал пишется ТОЛЬКО во время записи видео (FR3; фото — с сессии 07), плюс предыстория 2 с до нажатия «Запись».

## Где взять
- Телефон: `/sdcard/Android/data/<пакет>/files/flight-recorder/<имя видео без расширения>.journal.jsonl` (release `dev.fasticamera`, debug `dev.fasticamera.debug`). Видео — `DCIM/Camera/<header.video.file_name>`.
- `python3 scripts/flight_recorder.py pull [--package P] [--with-video] [--dest DIR]` (умолчание `~/fasticamera-captures/flight-recorder/`; на телефоне ничего не удаляет — FR19, чистит владелец кнопкой «Clear Journals»).
- Сценарием без рук: `scripts/device-smoke.sh --flight-recorder on … <сценарий видео>` (E16).

## Путь «секунда в файле → кадр → система» (журнал целиком НЕ читать)
1. `flight_recorder.py summary <журнал>` — длительность, частоты, потери журнала (`records_lost`), оборван ли (нет `footer`).
2. `flight_recorder.py anomalies <журнал>` — по строке: время в файле, `seq`, вид (события сбоев FR4, разрывы кадров, долгие шаги, пропуски тиков экрана, повтор/пропуск кадра на экране, неровный показ, `screen_frame_dropped`). Пороги — `scripts/flight_recorder_thresholds.toml` (меняются без пересборки, E7); пороги шага — ДОЛИ периода кадра (годятся для 30/60/120 к/с), `wait_ns` судится как превышение медианы своего журнала. На ПК-стенде холодный первый шаг даёт `slow_cpu_ns` — это не дефект.
3. `flight_recorder.py at <журнал> --file-time СЕК --video <файл> --frame-out <png>` — пакет → подача в кодер → `seq`/`sensor_ns` → `camera_frame`, `video_step`, `video_step_gpu`, тики экрана с этим кадром, `screen_presented`, события и действия в окне + PNG этого кадра из файла (сравнить картинку с записями, FR5).
4. `flight_recorder.py reconcile <журнал> --video <файл>` — сверка пакетов файла с журналом один к одному (код 0 — сошлось).

## Схема v1 (одна JSON-запись на строку, поле вида `k`, `t` — CLOCK_BOOTTIME нс)
`header` (schema, app, device, video{file_name,container,muxer_backend,…}, layers, config, started_ns, prehistory_records, thermal_at_start?, settings) → записи → `footer` (counts, events, records_lost). Ключ связи: `seq` + `sensor_ns`; «время в файле ↔ кадр» — ТОЛЬКО явными записями `encoder_submit` (sensor_ns↔pts_ns) и `muxer_packet` (raw_pts_us↔file_pts_us), не арифметикой (E2). Виды основы: `camera_frame` (raw-frame-stream), `video_step`/`video_step_gpu`/`encoder_submit`/`screen_tick`/`screen_presented` (render-loop), `muxer_packet` (Rust-MOV/MP4: `mov_session.rs`; системный MP4: Kotlin `MuxerPacketJournal.kt` → JNI `journalMuxerPacket`), `event` (frame_lost, stop_tail_timeout, arm_failed, start_failed, attach_timeout, auto_stop, muxer_failure, thermal_changed, stream_degraded, isp_record_failed, …, journal_records_lost, panic), `action` (record_start/pause/resume/stop с boundary_ns, photo_in_recording, zoom, lens_switched, camera_stream_inactive, first_live_frame). Точный словарь — `crates/frame-journal/src/record/`.
- Потеря камерой: `frame_lost{camera_lost, lost_frames, frame_number}` перед `camera_frame` кадра после дыры (seq у потерянных кадров нет). Вытеснение из очереди: `frame_lost{queue_overflow|encoder_busy}` с `sensor_ns` (seq — через `camera_frame`). Busy при подаче — `encoder_submit{dropped}`.
- Экран: показанные тики в VIDEO почти все `outcome=deferred` (показ по готовности GPU) — «показан» = `presented|deferred`; `shown_seq` — кадр последнего шага видео, отправленного ДО тика (привязка по порядку отправок).

## Факты телефона (CPH2447, сессия 01, 12.12.2026) — не принимать за дефект журнала
- `wait_ns` шага = возраст кадра от прихода в узел потока до шага, ВКЛЮЧАЯ окно упреждения стабилизатора: ~69 мс всегда (и 1080p60, и 4K30). Пики 830–906 мс — у первых кадров при взводе видео.
- Системный MP4 (MPEG4Writer) сам подгоняет время кадров в файле ради короткой таблицы `stts` (AOSP `MPEG4Writer.cpp`, «fudge»): на телефоне отклонение от отданного pts до 349 мкс (1080p60) и 404 мкс (4K30). Журнал прав (в нём точное отданное время); `reconcile` берёт допуск по `header.video.muxer_backend`: `system_mp4` 1000 мкс, свои муксеры 12 мкс (там 0 мкс), плюс сверка размеров пакетов. Тождество доказывают размеры: 1786/1786 и 892/892 совпали.
- Не на каждый показ драйвер отдаёт время (`screen_presented`): 4,5 % в 1080p60, 22 % в 4K30 . Наш код отдаёт в журнал ВСЁ, что вернул драйвер (проверено разведкой); причина на стороне платформы — ГИПОТЕЗА, не проверено (Android держит мало записей времени, композитор выбрасывает опоздавший буфер). Правило инструмента: соседние показы через 1 период → кадр выброшен композитором (`screen_frame_dropped`, назван кадр камеры); иначе — «неизвестно», только сводным числом. `uneven_present` судит лишь соседние `present_id` с временем в одном `swapchain_gen`; оставшиеся — настоящие пропуски vsync (интервалы ровно 2P/3P).
- Объём журнала 1080p60: ~28 тыс. записей и ~4,7 МБ в минуту.
- `muxer_packet.size_bytes` = размер сэмпла В ФАЙЛЕ: Rust-муксер возвращает его из `QuickTimeMovMuxer::write_video_frame` (`WrittenVideoSample`; Annex-B с кодами по 3 байта в файле длиннее на 1 байт на NAL — так у кодера ПК-стенда); системный MP4 — размер, отданный `MediaMuxer` (совпадает с файлом при кодах по 4 байта, как у `MediaCodec`).

## Код (владельцы)
- `crates/frame-journal` (лист графа): `JournalSink` (горячий путь: атомарная проверка → `make()` → `try_send`, поток записи только `try_recv` по таймеру — `try_send` никогда не берёт замок), `JournalService` (begin/end записи, `set_desired`, `clear_journals`, `note_panic`), предыстория, сброс ≤ 250 мс, итог.
- Точки входа: `RawFrameStream::attach_journal`, `VulkanDisplayBackend::with_journal` (до attach), `CameraRuntime::spawn_with_journal`/`CameraEngine::with_journal`, приложение `crates/fasticamera-app/src/flight_recorder/` (служба создаётся в `NativeRuntime::initialize`, управляющий поток `fasticamera-journal-control` для set_desired/clear — не с потока рендера; begin/end — синхронно на `fasticamera-video-control`), `process_runtime().journal_sink()` для JNI.
- Настройка: `settings-contract::DebugSettings{flight_recorder}`, страница `camera-screen` `SettingsPage::Debug`, значок `widget/debug_badge.rs`; конфиг запуска — секция `flight_recorder` (`directory`, `launch_override`, `layers`, переопределения `JournalConfig`), Kotlin `NativeConfig.kt` даёт `getExternalFilesDir(null)/flight-recorder` всем сборкам.
- Слоёв в продукте пока нет (FR17): `JournalLayer::PRODUCT` пуст; механизм проверен пробным слоем в тестах crate-а.

## Тесты
`cargo test -p frame-journal`; `cargo test -p render-loop --all-features --test vulkan_flight_journal`; `cargo test -p raw-frame-stream journal`; `cargo test -p fasticamera-app --all-features --test video_gpu_mov_end_to_end -- --nocapture` (GPU-цепочка → MOV → инструмент: reconcile/anomalies/at); `--test video_recording_end_to_end flight_journal`; `python3 scripts/run-python-tests.py` (инструмент: `scripts/tests/test_flight_recorder.py` + `test_flight_recorder_backends.py` — допуски по муксеру, доли периода, перепись показов без времени); `bash scripts/kotlin-self-check.sh` (два класса).

## Новая система камеры
Отдаёт свои записи сама, в месте рождения состояния, через `emit_base`/слой (правило плана 7; в `AGENTS.md` — сессия 08). Новый вид записи или поле — через `crates/frame-journal/src/record/` + инструмент на ПК.
