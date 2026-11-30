# Опись одного тика потока рендера (справка аудита 01)

Составлена аудитором поиска T2 по чтению кода, база `23fd7fd`. Сама опись независимо не перепроверялась построчно; проверены только вытекающие из неё находки T2-01…T2-05 (см. `T2.md`). Цены на телефоне не мерены. В конце файла — справочная таблица трафика памяти цепочки V4 от аудитора I3 (итог ≈ 1,6 ГБ на кадр; проверяющий пересчитал только строки находок I3-01 и I3-04).

## Опись тика

Обозначения в последней колонке: **К** — нужно каждый кадр; **Р** — можно реже или один раз; **В** — не нужно при выключенной функции. Байты — порядок величины.

### Сценарий А: экран PHOTO, пришёл новый кадр камеры

| # | шаг | место | аллокации кучи | замки/каналы | системные вызовы и ожидания | создание/уничтожение Vulkan | обновления descriptor set | загрузка в буферы | проходы GPU и барьеры | метка |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | Забрать ящик событий | `crates/render-loop/src/thread/worker.rs:150-162` | `Vec<bool>` флагов: при пустом пакете 0 | замок ящика | — | — | — | — | — | К |
| 2 | Ждать тик vsync | `crates/render-loop/src/thread/worker.rs:462` | не разбирал | подписка vsync | блокирующее ожидание тика (до `vsync_wait_timeout`) | — | — | — | — | К |
| 3 | «Не уничтожается ли surface» | `crates/render-loop/src/thread/worker.rs:474`, `crates/render-loop/src/mailbox.rs:267` | — | замок ящика (второй раз за тик) | — | — | — | — | — | К |
| 4 | План линии кадра | `crates/render-loop/src/thread/worker/frame_accounting.rs:23` | — | — | `clock_gettime`; `select_nth` по окну оценки | — | — | — | — | К |
| 5 | Выдача картинки swapchain | `crates/render-loop/src/vulkan_backend/session.rs:277-285`, `crates/gpu-vulkan/src/swapchain/state.rs:217-290` | — | — | `vkWaitForFences` по fence слота (блокирует), `vkAcquireNextImageKHR` (может блокировать), `vkResetCommandBuffer` + `vkBeginCommandBuffer` | — | — | — | барьер картинки → `COLOR_ATTACHMENT` | К |
| 6 | Поздний захват | `crates/render-loop/src/vulkan_backend/session.rs:304`, `crates/render-loop/src/vulkan_backend/session/timing.rs:14`, `crates/render-loop/src/thread/latch_sleep.rs` | — | — | сон до `latch_at`, затем активное ожидание `latch_spin_us` = 500 мкс (ядро CPU занято) | — | — | — | — | К (решение 07); **В**, когда поток камеры неактивен (T2-03) |
| 7 | Итоги слота | `crates/render-loop/src/vulkan_backend/camera/session.rs:408-414`, `crates/render-loop/src/vulkan_backend/camera/session/collect.rs:20-69`, `crates/isp-vulkan/src/viewfinder/isp.rs:483-503` | статистика AWB: `Vec<u8>` + `Vec<AwbTile>` + `Arc` публикации (`crates/isp-vulkan/src/viewfinder/statistics.rs:70,76`, `crates/render-loop/src/viewfinder/awb_feed.rs:79`); после `mem::take` очередь времён GPU выделяется заново (`collect.rs:111,116`) | замок `AwbStatisticsFeed`; очередь замеров AE | `vkGetQueryPoolResults` (метки ISP, кадра, UI, приборов); `vkGetFenceStatus` нет | уничтожение отложенных картинок и пайплайнов ISP, если их сабмиты завершены | — | чтение с GPU: плитки AWB (сетка × 20 байт) из `HOST_COHERENT` | — | К (статистика — только при потребности AE) |
| 8 | Опрос кадра камеры | `crates/render-loop/src/vulkan_backend/camera/session/prepare.rs:48`, `crates/raw-frame-stream/src/stream.rs:272`, `crates/raw-frame-stream/src/stream/hub.rs:41` | не разбирал | замок хаба потока (общий с потоком камеры) | `Deferred::finish` может вернуть кадры камере (не разбирал) | — | — | — | — | К |
| 9 | Белая, AE, расписание статистики, параметры ISP | `crates/render-loop/src/vulkan_backend/camera/session/prepare.rs:117-139`, `crates/render-loop/src/vulkan_backend/camera/isp_params.rs:385-501` | при неизменных входах — нет; пересчёт `IspParams::resolve` только при смене белой, `k` или вида | не разбирал | — | — | — | — | — | К (сравнение); пересчёт — Р |
| 10 | Параметры кадра для снимка | `crates/render-loop/src/vulkan_backend/camera/session/prepare.rs:146-153` | `Arc::clone` + `push` в `Vec` ленты, которая каждый кадр отдаётся через `mem::take` (≈ 1 выделение) | — | — | — | — | — | — | К |
| 11 | Геометрия и импорт AHB | `crates/render-loop/src/vulkan_backend/camera/session/prepare.rs:158-167,343-355`, `crates/render-loop/src/vulkan_backend/camera/android_importer.rs:73-108` | не разбирал (`layout_for`, кэш) | — | ссылка NDK на `AHardwareBuffer` (acquire/release) | при попадании в кэш — нет; acquire-fence приходит сигнальным → семафор НЕ создаётся (`crates/gpu-vulkan/src/sync/import.rs:60`, факты телефона) | — | — | — | К |
| 12 | План непрерывности нового кадра | `crates/render-loop/src/vulkan_backend/camera/session/prepare.rs:207-242` | `CameraId(String).clone()` в `FrameCropReport` (1 выделение) | — | — | — | — | — | — | К |
| 13 | UI тика: источник экрана | `crates/render-loop/src/vulkan_backend/camera/session/unchanged.rs:162-189`, `crates/render-loop/src/vulkan_backend/camera/pipelines/ui_pass.rs:228-264`, `crates/fasticamera-app/src/camera_screen_source.rs:566-603` | новый `DrawList` целиком (много `Vec`, не разбирал); клон `CameraStatus` (`Vec` внутри: `missing_keys`, `adjustments`) | **замок статуса движка камеры** (`crates/camera-core/src/handle.rs:120-121`, общий с потоком камеры); очередь касаний; доски подписей и упоров | — | — | — | — | — | К (контракт «раз на тик»); клон статуса камеры — Р (T2-04) |
| 14 | Решение «рисовать ли» | `crates/render-loop/src/vulkan_backend/camera/session/unchanged.rs:104-107` | — | — | — | — | — | — | — | при `always_redraw` сразу `Draw`, сравнения нет |
| 15 | Метки кадра | `crates/render-loop/src/vulkan_backend/camera/pipelines.rs:369-394` | — | — | — | — | — | — | сброс пула + точки START, COMPOSE_DONE, UI_DONE (`ALL_COMMANDS`) и ISP_DONE (`ComputeShaderDone`, `pipelines.rs:290`) | К (решение 50) |
| 16 | Приём кадра у камеры | `crates/render-loop/src/vulkan_backend/camera/pipelines.rs:264-266` | — | — | — | — | — | — | барьер `FOREIGN → наша очередь` (compute) | К |
| 17 | ISP видоискателя | `crates/isp-vulkan/src/viewfinder/isp.rs:347-478` | 3 `Vec` в `DescriptorRing::write` (`crates/gpu-vulkan/src/compute/descriptors.rs:191-226`) | `adopt_prewarmed` (очередь фона, не разбирал) | — | при смене ключа — вариант из кэша или заготовки | 8 привязок, `vkUpdateDescriptorSets` каждый кадр. Нужно: привязка 0 — буфер камеры, буферы пула меняются от кадра к кадру | uniform 288 Б + основа тона 1024 Б + вид (`LOOK_ROWS`×16 Б), host-coherent, пишутся и при `ParamsOutcome::Unchanged`; таблица вида и карта виньетирования — только при смене `Arc` | сброс меток ISP + 2 точки; `vkCmdFillBuffer` AWB (если статистика); барьер WAR картинки; 1 dispatch; барьер запись → чтение фрагментом; барьер AWB → хост | К; упаковка и запись uniform при неизменных параметрах — Р (T2-05) |
| 18 | Возврат кадра камере | `crates/render-loop/src/vulkan_backend/camera/pipelines.rs:287-289` | — | — | — | — | — | — | барьер `наша очередь → FOREIGN` | К |
| 19 | Компоновка на экран | `crates/render-loop/src/vulkan_backend/camera/pipelines.rs:397-463`, `crates/gpu-vulkan/src/compositor.rs:177-222` | `Vec<u8>` push-констант (`compositor.rs:257`) + 3 `Vec` в `write` | — | — | — | 1 привязка (та же картинка ISP), `vkUpdateDescriptorSets` каждый кадр — Р (T2-02) | push 80 Б | полноэкранный проход: очистка + 1 треугольник, чтение картинки ISP | К |
| 20 | UI: план, картинки, пирамида, экземпляры | `crates/ui-render-vulkan/src/renderer.rs:386-447,450-513,516-580` | `build_plan` (байты экземпляров, партии — не разбирал); `Vec` в `upload_and_bind_slot` (`renderer.rs:535,558`); `slots_in_flight()` (`renderer.rs:323`, через `finish_frame` в `renderer.rs:272`); 3 `Vec` на каждый `write` | — | — | пирамида создаётся только при смене размера | картинки UI: 1+N; стекло: 3 + `MAX_PYRAMID_LEVELS`; ступени пирамиды: по 1 на уровень при перестройке — **каждый кадр** | экземпляры фигур, глифов, групп, членов и картинок (по числу элементов, host-coherent); новые картинки — staging | новый кадр камеры → пирамида `Rebuilt`: барьер ISP → фрагмент + по уровню проход и барьер; проход UI с партиями (стекло) | К |
| 21 | Сабмит и показ | `crates/render-loop/src/vulkan_backend/camera/session.rs:486-501`, `crates/gpu-vulkan/src/swapchain/state.rs:360-454`, `crates/gpu-vulkan/src/frame_ring.rs:268-319`, `crates/gpu-vulkan/src/swapchain/present_fences.rs:191-223`, `crates/gpu-vulkan/src/sync/release.rs:133-147` | 2 `Vec` (`frame_ring.rs:287,301`) | замок очереди контекста (`with_queue`) | `vkEndCommandBuffer`, `vkResetFences`, `vkQueueSubmit2`, `vkGetSemaphoreFdKHR` (новый sync_fd), `vkGetFenceStatus` по каждому ждущему present-fence + `vkResetFences`, `vkQueuePresentKHR` (может блокировать) | present-fence: создаётся до заполнения пула, потом переиспользуется | — | — | барьер → `PRESENT_SRC` | К |
| 22 | Учёт сабмита | `crates/render-loop/src/vulkan_backend/camera/session.rs:523-548,608-649` | `waits_in_flight.push`; история показов: `Vec::drain(..1)` при полной ёмкости 128 сдвигает весь буфер (`crates/render-loop/src/camera_diagnostics.rs:84-87`) | — | возврат прежних лизингов по release-fence (не разбирал) | — | — | — | — | К |
| 23 | Между кадрами в бэкенде | `crates/render-loop/src/vulkan_backend.rs:525-529` | — | — | `Instant::now` | — | — | — | — | К (дёшево) |
| 24 | Продвижение снимков | `crates/render-loop/src/vulkan_backend.rs:653-661`, `crates/render-loop/src/vulkan_backend/camera/session/still_feed.rs:14-25` | `mem::take` ленты: 2–3 `Vec` (показы, параметры, уровни света) выделяются заново каждый кадр | не разбирал | — | — | — | — | — | К (лента), Р (выделения) |
| 25 | Учёт CPU/GPU кадра и ADPF | `crates/render-loop/src/thread/worker.rs:498-521`, `crates/render-loop/src/vulkan_backend/camera/session/collect.rs:115-117` | `Vec` времён GPU отдаётся через `take` | — | ADPF по умолчанию выкл. | — | — | — | — | К |
| 26 | Времена показа от драйвера | `crates/render-loop/src/thread/worker.rs:524`, `crates/render-loop/src/vulkan_backend/session.rs:606-628`, `crates/gpu-vulkan/src/swapchain/display_timing.rs:85-112` | 3 `Vec` (ash `read_into_uninitialized_vector`, `map().collect()`, `filter_map().collect()`); `RenderStatus::note_presentation` сдвигает буфер на 256 записей (`crates/render-loop/src/thread/status.rs:202-207`) | — | `vkGetPastPresentationTimingGOOGLE` ×2 | — | — | — | — | К (документировано, `worker.rs:522-523`) |
| 27 | Опрос диагностики | `crates/render-loop/src/thread/worker.rs:567-586` | раз в 250 мс: `census_by_kind` (`format!` на каждый вид объектов), клоны диагностики | — | `vkGetRefreshCycleDurationGOOGLE` | — | — | — | — | Р (уже так) |
| 28 | Публикация статуса | `crates/render-loop/src/thread/worker.rs:171,697-729` | **полный глубокий клон `RenderStatus`** и освобождение прежнего (T2-01) | замок `shared_status` (тот же замок берут читатели, которые тоже клонируют) | — | — | — | — | — | К только для счётчиков кадра; тяжёлая часть — Р |
| 29 | Блокировка гашения экрана | `crates/render-loop/src/thread/worker.rs:200-218` | — | — | команда только при смене режима | — | — | — | — | К (сравнение) |

Итог А (грубо, единый бюджет без двойного счёта): ≈ 70–110 выделений кучи на потоке рендера плюс источник UI (`DrawList` — не считал). Из них:
- клон статуса (T2-01) — ≈ 30–60;
- `Vec` в `DescriptorRing::write` (T2-02) — ≈ 20–30;
- прочие мелкие (T2-05) — ≈ 20.

Каждый кадр 7–12 вызовов `vkUpdateDescriptorSets`; из них лишние (те же ресурсы) — все, кроме ISP. Системные вызовы: 2 ожидания (fence слота, acquire), сон и 500 мкс активного ожидания, сабмит, экспорт sync_fd, показ, 2 запроса времён показа, 1–3 `vkGetFenceStatus`, несколько `vkGetQueryPoolResults`. Проходы GPU: ISP (1 dispatch) → компоновка → пирамида (L проходов) → UI. Барьеров ≈ 8 + 2 на уровень пирамиды. Меток `ALL_COMMANDS` 4–5.

### Сценарий Б: тик без нового кадра камеры (`always_redraw`, по умолчанию)

Когда случается: камера 60,04 к/с против экрана 60,00 Гц — тик без кадра редок, в основном от дрожания буфера на 1 кадр. Экран 120 Гц или поток камеры неактивен (пауза камеры экраном, смена объектива, старт): так проходит КАЖДЫЙ тик, содержимое — перекомпоновка живой или удержанной картинки либо чёрный с UI.

**Делается заново, хотя вход тот же:**
- шаги 1–5: ожидание vsync, ожидание fence слота, acquire, начало командного буфера;
- шаг 6, поздний захват: сон и 500 мкс активного ожидания. Захват ждёт, хотя при неактивном потоке кадра не будет (T2-03);
- шаг 7: итоги слота (метки), без статистики AWB;
- шаг 8: опрос кадра (`NoNewFrame`), план непрерывности (`prepare.rs:261-277`);
- шаг 13: источник UI целиком — клон статуса камеры под её замком и новый `DrawList`;
- шаг 14: решение сразу `Draw(PolicyAlwaysRedraw)`, сравнения нет;
- шаг 15: метки кадра (3 точки `ALL_COMMANDS`);
- шаг 19: компоновщик — снова `vkUpdateDescriptorSets` и полноэкранный проход. Он читает ту же картинку ISP и пишет весь swapchain (≈ 1080×2400×4 ≈ 10 МБ записи плюс чтение картинки ISP);
- шаг 20, UI: `build_plan`, загрузка всех экземпляров, `vkUpdateDescriptorSets` картинок и стекла, проход UI со стеклом;
- шаги 21–29: сабмит, показ, учёт, клон статуса.
- При неактивном потоке на каждом тике ещё вызываются `forget_stream` белой, AE, параметров и стенда, `look_stops.sync` (`prepare.rs:73-101`). Они идемпотентны и дёшевы (проверено: обнуление полей).

**Не делается (в порядке):**
- ISP не пишется;
- параметры не пересчитываются;
- импорта нет;
- пирамида стекла `Reused`: ключ — поколение и номер кадра картинки, `crates/ui-render-vulkan/src/pyramid.rs:57-63`, `renderer.rs:494-495`;
- приборы не пересчитываются: `record_scopes_for_frame` зовётся только для нового кадра, `pipelines.rs:291-297`;
- статистики AWB нет.

**Итог для владельца:** на тике Б GPU делает компоновку и UI-проход со стеклом целиком (≈ 10+ МБ записи и чтение картинки ISP плюс стекло), а CPU — полный источник UI, запись команд и показ. Это ровно та работа, которую убрал бы пропуск неизменных кадров (решения 214/219, выключен по умолчанию). Отдельно от решения — T2-03 (ожидание захвата без потока) и T2-02 (дескрипторы).

### Сценарий В: раздел калибровки с приборами (что добавляется к А)
- Шаг 17а, приборы (`crates/render-loop/src/vulkan_backend/camera/pipelines.rs:296`, `crates/isp-vulkan/src/scopes/color_scopes.rs:272-356`):
  - сброс меток + точка START (`ALL_COMMANDS`) + 2 точки;
  - `vkCmdFillBuffer` счётчиков;
  - dispatch накопления → глобальная зависимость → dispatch переноса → глобальная зависимость → барьер WAR картинки → dispatch рисования → барьер → фрагмент;
  - `vkUpdateDescriptorSets` у трёх пайплайнов каждый кадр (по T2-02).
- Шаг 7а: `ScopePass::collect_slot` — `vkGetQueryPoolResults` по набору и `push` в `ScopeEvents.gpu_times_ns`. Этот `Vec` каждый кадр забирается через `take` и выделяется заново (`scope_pass.rs:364`, `collect.rs:51`).
- Шаг 20: картинка прибора — живая картинка UI (+1 привязка сэмплера).
- Шаг 23: `prepare_scopes_between_frames` — только сравнения; объекты создаются при смене запроса.
- На тике Б приборы не пересчитываются (правильно: картинка ISP та же).

## Почему «захват → сабмит» p50 4–5 мс (`.serena/memories/device/oneplus11-camera-facts.md`)

Отрезок `latch_to_submit` (`crates/render-loop/src/vulkan_backend/session.rs:305-321`) — от конца позднего захвата до возврата из `draw_and_present_acquired`. Внутри по порядку:
1. итоги слота (шаг 7): чтение плиток AWB из некэшируемой памяти (если та без `HOST_CACHED`), AE;
2. опрос и подготовка кадра (шаги 8–12);
3. **весь источник UI** (шаг 13): логика экрана, клон статуса камеры, новый `DrawList`;
4. запись ISP, компоновки, пирамиды и UI (шаги 15–20);
5. `vkQueueSubmit2`, `vkGetSemaphoreFdKHR`;
6. **`vkQueuePresentKHR`** — уже известно: оценка завышена показом (`user/foundation/results/07.md`, «Известные ограничения»).

По коду назвать главного виновника нельзя: разбивки отрезка по шагам нет. Предлагаемый замер: метки `read_monotonic_clock()` после шагов 7, 12, 13, 20 и до/после `vkQueuePresentKHR`. Отдельные перцентили по каждому куску — в `FrameCpuTiming`, на телефоне. Подозрения по весу, без доказательств: источник UI (п. 3) и показ (п. 6).


## Полоса памяти цепочки V4 (справка, кадр 4096×2304, плоскость f32 = 37,7 МБ)

| Проход | Читает плоскостей | Пишет плоскостей |
|---|---|---|
| Уровни | RAW10 ≈ 11,8 МБ | 1 (`Mosaic`) |
| 1 зелёный H/V | 1 | 2 |
| 2а разности | 3 | 2 |
| 2б решение | 4 | 2 (`Green`, `Direction`) |
| 3 R/B в зелёных | 2 | 2 |
| 4 R↔B | 3 | 2 |
| 5 уточн. зелёный | 4 | 1 |
| 6 уточн. R/B в зелёных | 3 | 2 |
| 7 уточн. R↔B | 3 | 2 |
| Вывод | 3 | цель A2B10G10R10, 4 Б/пикс ≈ 1 |

Итого ≈ 26 чтений + 17 записей ≈ 43 плоскости-эквивалента ≈ 1,6 ГБ на кадр (сходится с «≈ 1,5 ГБ» в `16b-video-chain-4k60.md:27`). Все плоскости — f32. При выключенной стадии и выключенном шумодаве лишних проходов нет.

