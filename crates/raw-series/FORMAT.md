# Формат сцены (версия 2)

Сцена — каталог с непрерывной записью сырых кадров и всего, что нужно, чтобы проиграть её на компьютере: ответы
камеры, паспорта потоков, гироскоп и гравитация, звук, настройки и журнал. Хозяин формата — crate `raw-series`,
модуль `scene`. Серия версии 1 (короткая пачка кадров одного потока) описана в шапке `src/lib.rs`; читатель сцены
открывает и её.

Таблицы ниже сверяет с кодом тест `tests/scene_format_doc.rs`: он падает, если поле добавили и не описали, если
описали то, чего код не пишет, и если у слова появилось новое значение.

## Каталог

Каталог плоский, вложенных папок нет. Имя каталога — номер сцены.

| файл | что внутри |
|---|---|
| `series.json` | манифест; пишется в начале без итога и ещё раз при закрытии |
| `main-0000.segment.json` | заголовок сегмента: паспорт потока и раскладка кадра |
| `main-0000.frames.bin` | байты кадров сегмента подряд |
| `main-0000.frames.jsonl` | индекс кадров: строка на кадр |
| `secondary-0000.*` | те же три файла для второй камеры |
| `gyro.jsonl`, `gravity.jsonl` | показания датчиков |
| `audio.pcm`, `audio.jsonl` | звук микрофона и его индекс; без звука оба пусты |
| `config-app-settings.json`, `config-launch-config.json`, `config-look.json`, `config-device-profile-<имя>.json` | снимок конфигурации; содержание этот crate не разбирает |
| журнал, например `<номер>.journal.jsonl` | имя и сумма — в манифесте; содержание этот crate не разбирает |

## Правила

1. **Сегмент** — отрезок кадров одного потока в одном файле. Новый начинается, когда сменился поток камеры, когда
   запись сняли с паузы и когда файл кадров дорос до предела. Причина записана в `opening`.
2. **Непрерывный поток** (`run`) — сегменты с одним паспортом. Разрез по размеру и пауза поток не меняют: для
   камеры и алгоритмов этой границы нет. Читатель отдаёт на весь непрерывный поток один и тот же паспорт.
3. **Кадр** — байты буфера камеры как есть. В файле кадры стоят с шагом `frame_record_bytes`; хвост шага после
   `frame_bytes` добит нулями. Способ хранения назван в `frame_encoding`: сжатие добавится новым словом.
4. **Номера.** `index` — номер кадра в сцене, без пропусков через все сегменты потока. `sequence` — номер кадра
   камеры: им кадр назван в журнале (`seq`); через смену объектива не обнуляется. У каждой камеры номера свои,
   поэтому ключ кадра — «поток и номер».
5. **Время** — наносекунды `CLOCK_BOOTTIME`: одна шкала у кадров обеих камер, датчиков, звука и журнала. Внутри
   непрерывного потока метки кадров растут; сразу после смены объектива метка новой камеры может быть чуть раньше
   последней метки старой.
6. **Потеря камерой** отмечена в строке кадра, ПЕРЕД которым дыра (`camera_loss_before`). Ни номера, ни времени
   потерянного кадра камера не сообщает. Потеря перед первым кадром после смены потока или паузы к сцене не
   относится: в счётчики она не входит.
7. **Потеря рекордером** сцену кончает: последним стоит последний целый кадр, а потерянный назван в
   `outcome.ending`. Внутри сцены таких дыр нет; пропуск в `sequence` между соседними кадрами без паузы и смены потока — порча.
   После отказа накопителя за последним кадром в файле кадров (и за последним блоком в `audio.pcm`) может лежать
   обрывок: конец данных определяет индекс, а не длина файла.
8. **Гироскоп и гравитация** живут только здесь: при записи сцены журнал сырых отсчётов не пишет.
9. **Память видеокарты** перед первым кадром: `gpu_memory`. Числа памяти на процессоре — в журнале.

## Целостность

- **Печать.** Первое поле каждой строки `*.jsonl`, каждого `*.segment.json` и манифеста — `text_crc32c`: сумма всех
  байтов текста после этого поля (после `",`) и до конца строки или файла, без завершающего перевода строки.
  Испорченный байт находится и тогда, когда JSON всё ещё разбирается.
- **Кадр** — сумма полезных байтов в строке индекса; **блок звука** — в строке индекса звука.
- **Файлы** — длина и сумма каждого текстового файла, снимка конфигурации и журнала в `files` манифеста.
- Все суммы — CRC32C, восемь цифр `0-9a-f`.
- Проверка: `raw-series-check <каталог>`. Код 0 — годна, 1 — есть проблемы, 2 — не читается. Сцена годна, если она
  закрыта и всё записанное цело; причина конца годности не отнимает.

## Оборванная запись

Если приложение убили, в манифесте остаётся `outcome.state = "in_progress"`, а списка сегментов нет. Читатель находит
сегменты по именам файлов, читает поток до последнего целого кадра и называет место, где остановился.

## Версии

`format` и `version` читаются раньше остальных полей. Версия 1 читается как сцена из одного сегмента: памяти
видеокарты, журнала и мест потерь камеры в ней нет, и читатель так и говорит. Неизвестная версия отвергается.
Несовместимое изменение любого файла увеличивает `version`.

## Поля

Тип «слово: …» перечисляет все возможные значения. «Слово словаря X» — перечисление `X` из `camera-contract`.
Пустое значение — `null`.

### Общие типы

- **размер** — `{"width", "height"}`, пиксели;
- **прямоугольник** — `{"left", "top", "size"}`, пиксели; `size` — размер;
- **дробь** — `{"numerator", "denominator"}`: точное число из метаданных камеры;
- **длительность** — `{"secs", "nanos"}`.

### `series.json` — манифест

| поле | тип | смысл |
|---|---|---|
| `text_crc32c` | сумма | печать манифеста |
| `format` | текст | всегда `fasticamera-raw-series` |
| `version` | число | 2 |
| `scene_id` | текст | номер сцены: имя каталога, он же — в заголовке журнала |
| `origin` | объект | что запустило запись |
| `origin.kind` | слово: `shutter`, `scenario` | кнопка или сценарий |
| `origin.name` | текст | имя сценария; только у `scenario` |
| `environment` | объект | чем записано |
| `environment.app_build` | текст | сборка приложения |
| `environment.device` | текст | устройство и версия системы |
| `build_revision` | текст или пусто | ревизия исходников сборки |
| `started` | объект | начало записи |
| `started.boottime` | время | на общей шкале |
| `started.wall_clock_millis` | число | по стенным часам, мс от эпохи Unix; для человека, не для расчётов |
| `start_facts` | объект | окружение в начале |
| `start_facts.thermal` | объект или пусто | нагрев |
| `start_facts.thermal.status` | текст | статус платформы |
| `start_facts.thermal.headroom` | число или пусто | запас по нагреву |
| `start_facts.free_space_bytes` | число или пусто | свободно на накопителе |
| `limits` | объект | пределы записи, с которыми она шла |
| `limits.scene_bytes` | число | предел суммы файлов кадров |
| `limits.segment_bytes` | число | предел одного файла кадров |
| `gpu_memory` | слово: `reset_before_first_frame`, `not_reset`, `not_recorded` | память шумодава и совмещения на видеокарте перед первым кадром: сброшена, не сброшена, неизвестно |
| `outcome` | объект | исход |
| `outcome.state` | слово: `in_progress`, `ended` | итога нет или сцена закрыта |
| `outcome.ending` | объект | почему кончилась; только у `ended` |
| `outcome.ending.kind` | слово: `stopped`, `size_limit`, `out_of_space`, `recorder_lost`, `write_failed`, `camera_interrupted` | остановили; предел объёма; нет места; потеря рекордера; отказ накопителя; камера перестала отдавать кадры |
| `outcome.ending.stream` | слово: `main`, `secondary` | чей кадр потерян; только у `recorder_lost` |
| `outcome.ending.sequence` | число или пусто | номер потерянного кадра камеры |
| `outcome.ending.sensor_timestamp` | время или пусто | метка потерянного кадра |
| `outcome.ending.reason` | слово: `queue_overflow`, `buffer_read_failed`, `write_failed`, `out_of_space` | почему потерян |
| `outcome.ending.message` | текст | что сказал накопитель; только у `write_failed` |
| `outcome.ending.cause` | объект | что случилось с камерой; только у `camera_interrupted` |
| `outcome.ending.cause.kind` | слово: `camera_switched`, `stream_restarted`, `camera_disconnected`, `other` | причина |
| `outcome.ending.cause.message` | текст | словами; только у `other` |
| `end_facts` | объект или пусто | окружение в конце; пусто, пока сцена не закрыта |
| `end_facts.thermal` | объект или пусто | нагрев |
| `end_facts.thermal.status` | текст | статус платформы |
| `end_facts.thermal.headroom` | число или пусто | запас по нагреву |
| `end_facts.free_space_bytes` | число или пусто | свободно на накопителе |
| `data_sync` | объект | дошли ли данные до носителя при закрытии |
| `data_sync.state` | слово: `not_finished`, `synced`, `failed` | сцена не закрыта; дошли; сброс не удался |
| `data_sync.message` | текст | что сказал накопитель; только у `failed` |
| `counters` | объект | счётчики сцены |
| `counters.written` | число | кадров записано, все потоки |
| `counters.camera_lost_frames` | число | кадров потеряла камера внутри сцены |
| `counters.frames_file_bytes` | число | занято файлами кадров |
| `counters.reader_pool_exhaustions` | число | сколько раз приёмник камеры упёрся в предел пула; кадры при этом задержаны, не потеряны |
| `segments` | список | сегменты: сначала основной поток, внутри потока по порядку |
| `segments[].segment` | объект | чей сегмент |
| `segments[].segment.stream` | слово: `main`, `secondary` | основная или вторая камера |
| `segments[].segment.number` | число | номер внутри потока, с нуля |
| `segments[].run` | число | номер непрерывного потока |
| `segments[].opening` | объект | почему начался |
| `segments[].opening.kind` | слово: `stream_opened`, `stream_changed`, `resumed`, `file_size_limit` | первый сегмент потока; поток сменился; сняли с паузы; прошлый файл дорос до предела |
| `segments[].opening.cause` | объект | почему сменился поток; только у `stream_changed` |
| `segments[].opening.cause.kind` | слово: `camera_switched`, `stream_restarted`, `camera_disconnected`, `other` | причина |
| `segments[].opening.cause.message` | текст | словами; только у `other` |
| `segments[].opening.paused_at` | время | встали на паузу; только у `resumed` |
| `segments[].opening.resumed_at` | время | сняли с паузы; только у `resumed` |
| `segments[].first_frame` | число | `index` первого кадра |
| `segments[].frames` | число | кадров в сегменте, может быть ноль |
| `segments[].span` | объект или пусто | первый и последний кадр; пусто, если кадров нет |
| `segments[].span.first_sequence` | число | номер первого кадра камеры |
| `segments[].span.last_sequence` | число | номер последнего кадра камеры |
| `segments[].span.first_timestamp` | время | метка первого кадра |
| `segments[].span.last_timestamp` | время | метка последнего кадра |
| `segments[].frames_file_bytes` | число | длина файла кадров |
| `segments[].camera_lost_frames` | число | кадров потеряла камера внутри сегмента |
| `gyro` | объект | итог по гироскопу |
| `gyro.samples` | число | показаний записано |
| `gyro.lost_samples` | число | показаний потеряно |
| `gyro.first` | время или пусто | первое показание |
| `gyro.last` | время или пусто | последнее показание |
| `gyro.largest_gap_nanos` | число или пусто | самая длинная пауза между соседними показаниями, нс |
| `gravity` | объект | итог по гравитации, поля те же |
| `gravity.samples` | число | показаний записано |
| `gravity.lost_samples` | число | показаний потеряно |
| `gravity.first` | время или пусто | первое показание |
| `gravity.last` | время или пусто | последнее показание |
| `gravity.largest_gap_nanos` | число или пусто | самая длинная пауза, нс |
| `audio` | объект | итог по звуку; все нули — микрофон не писали |
| `audio.openings` | число | сколько раз микрофон открывали |
| `audio.blocks` | число | блоков записано |
| `audio.frames` | число | звуковых кадров записано |
| `audio.gaps` | число | дыр в звуке |
| `config` | список | сохранённые части конфигурации |
| `config[].part` | объект | что за часть |
| `config[].part.part` | слово: `app_settings`, `launch_config`, `look`, `device_profile` | настройки приложения; конфиг запуска; вид картинки; профиль устройства |
| `config[].part.name` | текст | имя профиля; только у `device_profile` |
| `config[].file_name` | текст | файл в каталоге сцены |
| `journal` | объект | связь с журналом |
| `journal.state` | слово: `linked`, `missing` | журнал лежит рядом или его нет |
| `journal.file` | объект | печать файла журнала; только у `linked` |
| `journal.file.name` | текст | имя файла |
| `journal.file.bytes` | число | длина |
| `journal.file.crc32c` | сумма | сумма всех байтов |
| `journal.reason` | текст | почему журнала нет; только у `missing` |
| `files` | список | печати файлов: всех, кроме манифеста, файлов кадров и звука |
| `files[].name` | текст | имя файла |
| `files[].bytes` | число | длина |
| `files[].crc32c` | сумма | сумма всех байтов |

### `*.segment.json` — заголовок сегмента

| поле | тип | смысл |
|---|---|---|
| `text_crc32c` | сумма | печать заголовка |
| `scene_id` | текст | номер сцены |
| `segment` | объект | чей сегмент |
| `segment.stream` | слово: `main`, `secondary` | основная или вторая камера |
| `segment.number` | число | номер внутри потока, с нуля |
| `run` | число | номер непрерывного потока |
| `opening` | объект | почему начался |
| `opening.kind` | слово: `stream_opened`, `stream_changed`, `resumed`, `file_size_limit` | как в манифесте |
| `opening.cause` | объект | почему сменился поток; только у `stream_changed` |
| `opening.cause.kind` | слово: `camera_switched`, `stream_restarted`, `camera_disconnected`, `other` | причина |
| `opening.cause.message` | текст | словами; только у `other` |
| `opening.paused_at` | время | встали на паузу; только у `resumed` |
| `opening.resumed_at` | время | сняли с паузы; только у `resumed` |
| `first_frame` | число | `index` первого кадра |
| `passport` | объект | паспорт потока: всё, что конвейер знает о камере и режиме |
| `passport.camera` | текст | имя камеры в системе |
| `passport.raw_format` | слово словаря `RawFormat` | упаковка пикселей |
| `passport.buffer_size` | размер | размер кадра |
| `passport.readout` | слово словаря `ReadoutAspect` | режим считывания сенсора |
| `passport.valid_area` | прямоугольник | область кадра с настоящими пикселями |
| `passport.sensor_area` | объект | где эта область на сенсоре |
| `passport.sensor_area.active_array` | размер | активная область сенсора |
| `passport.sensor_area.rect` | прямоугольник | место на ней |
| `passport.mosaic` | объект | мозаика цветового фильтра |
| `passport.mosaic.kind` | слово словаря `MosaicKind` | вид |
| `passport.mosaic.layout` | слово словаря `CfaLayout` | порядок цветов |
| `passport.static_levels` | объект | уровни сенсора |
| `passport.static_levels.black_level_pattern` | список чисел | чёрный по четырём каналам |
| `passport.static_levels.white_level` | число | белый |
| `passport.vendor_processing` | объект | что телефон уже сделал с кадром до нас |
| `passport.vendor_processing.lens_shading` | слово словаря `LensShading` | правил ли он виньетирование |
| `passport.lens_shading` | объект | наша калибровка виньетирования |
| `passport.lens_shading.state` | слово: `calibrated`, `not_calibrated` | есть или нет |
| `passport.lens_shading.camera` | текст | для какой камеры; только у `calibrated` |
| `passport.lens_shading.active_array` | размер | для какого сенсора |
| `passport.lens_shading.grid_columns` | число | столбцов сетки |
| `passport.lens_shading.grid_rows` | число | строк сетки |
| `passport.lens_shading.points` | список | усиления по строкам сетки, в точке `[R, G чётных строк, G нечётных, B]` |
| `passport.lens_shading.reason` | объект | почему калибровки нет; только у `not_calibrated` |
| `passport.lens_shading.reason.reason` | слово: `no_calibration_for_camera`, `active_array_mismatch`, `device_not_in_profile` | нет для этой камеры; снята для другой области сенсора; профиль чужого устройства |
| `passport.lens_shading.reason.calibration` | размер | область калибровки; только у `active_array_mismatch` |
| `passport.lens_shading.reason.camera` | размер | область камеры; только у `active_array_mismatch` |
| `passport.sensor_orientation` | слово словаря `SensorOrientation` | как сенсор повёрнут в телефоне |
| `passport.frame_rate` | число | кадров в секунду, которые просили |
| `passport.frame_rate_mechanism` | объект | каким способом |
| `passport.frame_rate_mechanism.kind` | слово: `hal_default`, `public_ae_target_range`, `vendor_sensor_frame_duration_override` | не просили; обычным ключом системы; ключом производителя |
| `passport.frame_rate_mechanism.range` | объект | границы частоты; только у `public_ae_target_range` |
| `passport.frame_rate_mechanism.range.min` | число | нижняя |
| `passport.frame_rate_mechanism.range.max` | число | верхняя |
| `passport.frame_rate_mechanism.frame_duration` | число | длительность кадра, нс; только у `vendor_sensor_frame_duration_override` |
| `passport.color_calibration` | список | цветовая калибровка сенсора под эталонные источники света |
| `passport.color_calibration[].illuminant` | объект | источник света |
| `passport.color_calibration[].illuminant.kind` | слово словаря `ReferenceIlluminant` | какой |
| `passport.color_calibration[].color_matrix` | список дробей | матрица 3×3 по строкам: XYZ → цвет сенсора |
| `passport.color_calibration[].forward_matrix` | список дробей | матрица 3×3: цвет сенсора → XYZ D50 |
| `passport.color_calibration[].calibration_transform` | список дробей | матрица 3×3: поправка этого экземпляра |
| `buffer` | объект | раскладка буфера камеры |
| `buffer.format` | слово словаря `RawFormat` | упаковка пикселей |
| `buffer.width` | число | ширина, пиксели |
| `buffer.height` | число | высота, строки |
| `buffer.row_stride_bytes` | число | шаг строки; больше строки пикселей, если буфер добит |
| `buffer.buffer_bytes` | число | весь буфер |
| `regions` | список | что из буфера записано; кадр в файле — эти области подряд |
| `regions[].name` | текст | имя области |
| `regions[].kind` | слово: `whole_buffer`, `crop` | весь буфер с шагом строки или плотная вырезка |
| `regions[].rect` | прямоугольник | место в буфере |
| `regions[].stored_row_bytes` | число | байт на строку в файле |
| `regions[].stored_rows` | число | строк в файле |
| `regions[].bytes_per_frame` | число | байт области на кадр |
| `frame_encoding` | слово: `as_is` | как лежит кадр: байты буфера без сжатия и перепаковки |
| `frame_bytes` | число | полезных байтов в кадре |
| `record_alignment` | число | кратность записи: блок накопителя при записи мимо кэша, иначе 1 |
| `frame_record_bytes` | число | шаг кадров в файле |
| `write_mode` | объект | как писался файл кадров |
| `write_mode.mode` | слово: `direct`, `buffered` | мимо кэша или через него |
| `write_mode.reason` | текст | почему через кэш; только у `buffered` |

### `*.frames.jsonl` — индекс кадров

| поле | тип | смысл |
|---|---|---|
| `text_crc32c` | сумма | печать строки |
| `index` | число | номер кадра в сцене |
| `sequence` | число | номер кадра камеры, он же `seq` журнала |
| `sensor_timestamp` | время | начало экспозиции |
| `offset` | число | смещение в файле кадров сегмента |
| `length` | число | полезных байтов, равно `frame_bytes` |
| `crc32c` | сумма | сумма полезных байтов |
| `camera_loss_before` | объект | потеряла ли камера кадры прямо перед этим |
| `camera_loss_before.state` | слово: `not_judged`, `on_pace`, `lost` | судить было не по чему; кадр в темпе; дыра |
| `camera_loss_before.frames` | число | сколько кадров не хватает; только у `lost` |
| `capture` | объект | ответ камеры на этот кадр |
| `capture.state` | слово: `paired`, `missing` | ответ есть или нет |
| `capture.reason` | слово: `pairing_timed_out`, `stream_stopped` | почему ответа нет; только у `missing`. Происхождение такого кадра неизвестно |
| `capture.result` | объект | что камера сообщила о съёмке |
| `capture.result.frame_number` | число | номер кадра в счёте Camera2 |
| `capture.result.sensor_timestamp` | время или пусто | метка из ответа |
| `capture.result.exposure_time` | длительность или пусто | выдержка |
| `capture.result.sensitivity_iso` | число или пусто | ISO |
| `capture.result.reported_frame_duration` | число или пусто | длительность кадра по словам камеры, нс; на OnePlus 11 неверна |
| `capture.result.rolling_shutter_skew` | длительность или пусто | время считывания кадра |
| `capture.result.three_a` | объект | автоматика и происхождение запроса |
| `capture.result.three_a.af_state` | слово словаря `AfState` или пусто | автофокус |
| `capture.result.three_a.ae_state` | слово словаря `AeState` или пусто | экспозиция производителя |
| `capture.result.three_a.lens_state` | слово словаря `LensState` или пусто | движется ли объектив |
| `capture.result.three_a.focus_distance_diopters` | число или пусто | дистанция фокуса, диоптрии |
| `capture.result.three_a.scene_flicker` | слово словаря `SceneFlicker` или пусто | мерцание света |
| `capture.result.three_a.flash` | объект | вспышка |
| `capture.result.three_a.flash.mode` | слово словаря `FlashModeEcho` или пусто | режим |
| `capture.result.three_a.flash.state` | слово словаря `FlashState` или пусто | горела ли на этом кадре |
| `capture.result.three_a.origin` | объект | каким запросом снят кадр |
| `capture.result.three_a.origin.kind` | слово: `repeating`, `focus_trigger`, `burst`, `flash_still`, `unknown` | обычный поток; тап фокуса; серия; снимок со вспышкой; запрос не опознан |
| `capture.result.three_a.origin.request` | число | номер тапа; только у `focus_trigger` |
| `capture.result.three_a.origin.burst` | число | номер серии; только у `burst` |
| `capture.result.three_a.origin.index` | число | номер кадра в серии; только у `burst` |
| `capture.result.three_a.origin.shot` | число | номер снимка; только у `flash_still` |
| `capture.result.three_a.exposure_stamp` | объект | с какой поправкой посчитана экспозиция запроса |
| `capture.result.three_a.exposure_stamp.state` | слово: `echoed`, `lost` | метка вернулась или потеряна |
| `capture.result.three_a.exposure_stamp.stamp` | объект | сама метка; только у `echoed` |
| `capture.result.three_a.exposure_stamp.stamp.kind` | слово: `from_target`, `explicit` | от цели автоматики или задана явно |
| `capture.result.three_a.exposure_stamp.stamp.compensation` | число | поправка EV; только у `from_target` |
| `capture.result.three_a.request_ticket` | число | номер запроса к камере; поля нет у кадров, снятых разовым запросом |
| `capture.result.three_a.lens_echo` | объект | что сообщил объектив; поля нет, если ничего |
| `capture.result.three_a.lens_echo.optical_stabilization` | слово словаря `OpticalStabilizationEcho` | оптическая стабилизация |
| `capture.result.three_a.lens_echo.focal_length` | число | фокусное расстояние, мм |
| `capture.color` | объект | цветовые подсказки камеры |
| `capture.color.dynamic_black_level` | список чисел или пусто | чёрный этого кадра по каналам |
| `capture.color.dynamic_white_level` | число или пусто | белый этого кадра |
| `capture.color.color_gains` | список чисел или пусто | усиления белого `[R, G чётных строк, G нечётных, B]` |
| `capture.color.neutral_color_point` | список дробей или пусто | нейтральный цвет в цветах сенсора |
| `capture.color.noise_profile` | список или пусто | модель шума по четырём каналам: дисперсия = scale·x + offset |
| `capture.color.noise_profile[].scale` | число | часть, растущая с сигналом |
| `capture.color.noise_profile[].offset` | число | постоянная часть |

### `gyro.jsonl` — гироскоп

Строка — показание (`sample`) или потеря (`lost`). Времена не убывают.

| поле | тип | смысл |
|---|---|---|
| `text_crc32c` | сумма | печать строки |
| `event` | слово: `sample`, `lost` | показание или потеря |
| `time` | время | когда снято; только у `sample` |
| `velocity` | объект | угловая скорость в осях телефона, рад/с; только у `sample` |
| `velocity.x_rad_per_s` | число | вокруг оси вправо по экрану |
| `velocity.y_rad_per_s` | число | вокруг оси вверх по экрану |
| `velocity.z_rad_per_s` | число | вокруг оси из экрана |
| `after` | время или пусто | последнее показание перед потерей; только у `lost` |
| `before` | время | с какого момента показания снова идут; только у `lost` |
| `samples` | число | сколько показаний потеряно; только у `lost` |

### `gravity.jsonl` — гравитация

| поле | тип | смысл |
|---|---|---|
| `text_crc32c` | сумма | печать строки |
| `event` | слово: `sample`, `lost` | показание или потеря |
| `time` | время | когда снято; только у `sample` |
| `vector` | объект | вектор в осях телефона, м/с²; только у `sample` |
| `vector.x` | число | вправо по экрану |
| `vector.y` | число | вверх по экрану |
| `vector.z` | число | из экрана |
| `after` | время или пусто | последнее показание перед потерей; только у `lost` |
| `before` | время | с какого момента показания снова идут; только у `lost` |
| `samples` | число | сколько показаний потеряно; только у `lost` |

### `audio.jsonl` — индекс звука

Звук — то, что отдал микрофон, до обработки приложения. Строка `opened` объявляет формат следующих блоков; микрофон
открыли заново — в файле ещё одна такая строка.

| поле | тип | смысл |
|---|---|---|
| `text_crc32c` | сумма | печать строки |
| `event` | слово: `opened`, `block`, `gap` | микрофон открыт; блок звука; дыра |
| `format` | объект | формат звука; только у `opened` |
| `format.encoding` | слово: `pcm16_le`, `pcm24_packed_le`, `pcm_float_le` | отсчёты: 16 бит, 24 бита подряд, дробные 32 бита |
| `format.sample_rate_hz` | число | частота |
| `format.channel_count` | число | каналов, отсчёты вперемежку |
| `format.backend` | слово: `a_audio_unprocessed`, `audio_record_unprocessed`, `audio_record_voice_recognition`, `audio_record_mic`, `audio_record_camcorder` | какой источник системы открылся |
| `format.source` | слово: `auto`, `built_in`, `usb_c`, `bluetooth` | какой микрофон |
| `time` | время | первый звуковой кадр блока; только у `block` |
| `time_source` | слово: `platform`, `extrapolated` | время назвала система или оно продолжено по частоте |
| `frames` | число | звуковых кадров в блоке |
| `offset` | число | смещение в `audio.pcm` |
| `length` | число | байтов |
| `crc32c` | сумма | сумма байтов блока |
| `cause` | объект | почему дыра; только у `gap` |
| `cause.kind` | слово: `recorder_overflow`, `capture_failed` | не успел рекордер; отказал микрофон |
| `cause.message` | текст | что сказала система; только у `capture_failed` |
| `lost_frames` | число или пусто | сколько звуковых кадров потеряно; только у `gap` |
