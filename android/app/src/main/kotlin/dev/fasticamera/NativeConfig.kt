package dev.fasticamera

import android.content.ContentResolver
import android.content.Intent
import android.os.Build
import android.provider.Settings
import java.io.File
import org.json.JSONArray
import org.json.JSONObject

/**
 * Конфиг нативной части. Значения по умолчанию — из BuildConfig (то есть из
 * android/gradle.properties), фильтр логов можно переопределить intent-параметром на один запуск.
 * Проверяет значения Rust (`RuntimeConfig::from_json`): здесь только сборка JSON.
 *
 * `stageBudgetRows` — строки таблицы сценария `viewfinder-stage-budget` на один запуск
 * (intent-параметр `stages`, например `levels,tone,whole_viewfinder`). Неизвестное имя Rust
 * отвергает при initialize — опечатка видна сразу, а не после шести минут замера.
 *
 * `stageBudgetSurface` — место замера `viewfinder-stage-budget` на один запуск (intent-параметр `surface`, поле
 * `camera.scenarios.viewfinder.stage_budget.surface`, сессия 16a): `bare_viewfinder` (умолчание), `photo_screen` или
 * `calibrate_screen`. Kotlin значение не разбирает, а передаёт строкой как есть; неизвестное имя и строку таблицы, которая
 * на этом месте не мерится, Rust отвергает при initialize.
 *
 * `stageBudgetScopePage` — страница цветового прибора, которую `viewfinder-stage-budget` меряет на `calibrate_screen` (intent-параметр
 * `scope_page`, поле `camera.scenarios.viewfinder.stage_budget.scope_page`, сессия 14s): `histogram`, `waveform`,
 * `luma_waveform`, `rgb_parade`, `vectorscope` или `cie`. Нет параметра — меряется страница, на которой раздел открылся
 * (с 14s это HISTOGRAM, решение 335).
 * Kotlin значение не разбирает; неизвестное имя и место замера, где страниц нет, Rust отвергает при initialize.
 *
 * `abPairs` — число пар A/B замера тока на строку на один запуск (intent-параметр `ab_pairs`, поле
 * `camera.scenarios.power.ab.pairs`, 16a). Границы проверяет Rust.
 *
 * `abWindowMs` — длина одного окна A/B замера тока на один запуск (intent-параметр `ab_window_ms`,
 * секция `camera.scenarios.power.ab.window_ms`). Короткое окно (например 15000) годится, чтобы
 * быстро снять миллисекунды GPU всех стадий; ток в таком окне Rust честно пометит «не различим».
 * Границы (окно длиннее прогрева и периода выборки) проверяет Rust.
 *
 * `enduranceMs` — длина прогона `viewfinder-endurance` на один запуск (intent-параметр `endurance_ms`,
 * секция `camera.scenarios.power.endurance.duration_ms`). Короткий прогон (например 180000) годится для
 * A/B замера тока «наш AE / вендорский» перезапусками; нижнюю границу (шаг снимков) проверяет Rust.
 *
 * `exposureController` — какой автоэкспозицией управлять на один запуск (intent-параметр
 * `exposure_controller`, поле `camera.exposure_controller`: `own` или `vendor`). Kotlin значение не
 * разбирает, а передаёт как есть; неизвестное имя Rust отвергает при initialize.
 *
 * `whiteMemory` — режим памяти белой на один запуск (intent-параметр `white_memory`, поле `camera.white_memory.mode`:
 * `file` или `none`). `scripts/device-smoke.sh` ВСЕГДА шлёт `none`: прогон не читает белую владельца и не портит её.
 * `scripts/device-deploy.sh` параметр не шлёт, и память работает как в продукте (файл в папке приложения). Kotlin значение не
 * разбирает, а передаёт как есть; неизвестный режим Rust отвергает при initialize.
 *
 * `settingsMemory` — режим хранилища настроек пользователя на один запуск (intent-параметр `settings_memory`, поле
 * `app_config.mode`): `none` — настройки только в памяти процесса, `settings.json` не читается и не создаётся
 * (`none` → `in_memory`); `file` — как в продукте. `scripts/device-smoke.sh` ВСЕГДА шлёт `none` (вместе с
 * `white_memory none`): прогон не читает и не портит настройки владельца. Остальные значения уходят как есть: Rust
 * отвергает неизвестный режим при initialize. Правило возврата белого и скорость слежения — теперь пункты настроек
 * (решение 347), а не параметры запуска: `white_resume_rule` и `white_follow_ms` убраны.
 *
 * `meteringPeriod` — частота замера нашей автоматики экспозиции на один запуск (intent-параметр `metering_period`, поле
 * `app_config.launch_pins.metering_period`): автоматика меряет сцену на каждом N-м кадре, N = 1…15. Сильнее выбора в
 * настройках («Metering rate»), в `settings.json` не пишется: приёмка на телефоне идёт с `settings_memory none`, и
 * без закрепления настройка по умолчанию (4) молча затёрла бы флаг. Число уходит числом, нечисловая строка — как есть;
 * границы проверяет Rust при initialize (вне 1…15 — отказ с названием поля).
 *
 * `rawSceneDirectory` — внешний каталог сцен RAW (`getExternalFilesDir(null)/raw-scenes`, то есть
 * `Android/data/<пакет>/files/raw-scenes`: папку забирают по USB и из release). Передаётся ВСЕМ сборкам, секция верхнего
 * уровня `raw_scene` (`{"directory": ...}`). Внешнего каталога нет — секции нет, Rust сообщает «нет каталога», а камера
 * работает и пишет видео как обычно.
 *
 * `rawScene` — закрепление тумблера «RAW Scene» на один запуск (intent-параметр `raw_scene`: `on` или `off`, поле
 * `app_config.launch_pins.raw_scene`). Сильнее тумблера в настройках, в `settings.json` не пишется: приёмка на телефоне
 * идёт с `settings_memory none`, и без закрепления тумблер по умолчанию молча затёр бы флаг. Регистр и пробелы по краям
 * не важны (см. [OnOffLaunchPin]); другое значение — громкое исключение при запуске. Закреп `on` сам включает
 * журнал «чёрного ящика» даже при `flight_recorder off`.
 *
 * `pausePreview` — закрепление тумблера «Pause Preview» (камера на паузе, пока сцены раздаются, FR106) на один запуск
 * (intent-параметр `pause_preview`: `on` или `off`, поле `app_config.launch_pins.pause_preview`). Сильнее тумблера в
 * настройках, в `settings.json` не пишется: приёмка на телефоне идёт с `settings_memory none`, и без закрепления
 * умолчание настроек («включено») молча затёрло бы флаг. Разбор — общий с `raw_scene` ([OnOffLaunchPin]).
 *
 * `shareScenes` — закрепление раздачи сцен по домашней сети на один запуск (intent-параметр `share_scenes`: `on` или
 * `off`, поле `lan_share.start`). `on` включает раздачу без касания тумблера «Share Scenes»; в `settings.json` не
 * пишется, как и сам тумблер (он живёт до закрытия приложения). Разбор — общий с `raw_scene` ([OnOffLaunchPin]).
 *
 * `applicationId` — имя пакета запущенной сборки (`BuildConfig.APPLICATION_ID`, у debug с суффиксом `.debug`), поле
 * `lan_share.package`: приложение называет его в ответе раздачи `/v1/info`, чтобы ПК знал, с какой сборкой говорит.
 *
 * `flightRecorderDirectory` — каталог журналов «чёрного ящика» (`getExternalFilesDir(null)/flight-recorder`, то есть
 * `Android/data/<пакет>/files/flight-recorder`: папку забирают по USB и из release). Передаётся ВСЕМ сборкам, поле
 * `flight_recorder.directory`. Внешнего каталога нет — поля нет, Rust сообщает «журнал недоступен» и камера работает.
 *
 * `flightRecorder` — переопределение тумблера журнала на один запуск (intent-параметр `flight_recorder`, поле
 * `flight_recorder.launch_override`: `on` или `off`). Сильнее настройки, в `settings.json` не пишется. Kotlin значение
 * не разбирает, а передаёт как есть; неизвестное значение Rust отвергает при initialize. Нет параметра — решает
 * тумблер в настройках.
 *
 * `flightRecorderLayers` — слои журнала на один запуск (intent-параметр `flight_recorder_layers`, поле
 * `flight_recorder.layers`): `all`, `none` или имена слоёв через запятую (`processing_zoom,speed_encoder,stabilization,denoise`; `denoise` — «Denoise & Motion»). Слово уходит строкой,
 * список имён — массивом (см. [flightRecorderLayersJson]); пустая строка тоже уходит строкой, и Rust её отвергает, а не
 * принимает за «ни одного слоя». Сильнее набора слоёв из настроек; нет параметра — решают настройки.
 *
 * `flightRecorderGrid` — сторона сетки зон сводки шейдера на один запуск (intent-параметр `flight_recorder_grid`, поле
 * `flight_recorder.summary_grid_side`): число, как `4`, `8`, `16` или `32`. Не число — параметр не передаётся (так же, как
 * у других числовых параметров запуска; скрипт `device-smoke.sh` проверяет значение до телефона). Допустимость числа
 * проверяет Rust. Сильнее сетки из настроек.
 *
 * `flightRecorderWarpGrid` — подробность сетки искажения стабилизатора на один запуск (intent-параметр
 * `flight_recorder_warp_grid`, поле `flight_recorder.warp_grid`): `full` (полная сетка каждого кадра) или `summary_only`
 * (только сводка). Kotlin значение не разбирает, а передаёт как есть; неизвестное значение Rust отвергает при initialize
 * (в логе имя поля). Сильнее тумблера «Full Warp Grid» в настройках; нет параметра — решает настройка. Слой
 * `stabilization` сама не включает: без него полная сетка не пишется.
 *
 * `reduceMotion` — «Меньше движения» из системы (решение 346): `true`, когда Android выключил анимации
 * (`Settings.Global.ANIMATOR_DURATION_SCALE` = 0). Тогда в JSON уходит `camera_screen.motion = "reduced"`; иначе поле не
 * передаётся, и Rust берёт обычное движение. Своего пункта в настройках у этого нет.
 *
 * `toneContrast` / `toneDisplayMiddleGray` — ручки тона видоискателя на один запуск (intent-параметры
 * `tone_contrast` и `tone_display_middle_gray`, секция `render.viewfinder.tone`, сессия 12b): подбор контраста
 * и средних тонов глазами владельца без пересборки. Число уходит в JSON числом, а нечисловая строка — как
 * есть строкой: Rust отвергает её при initialize громко, а не берёт молча умолчание. Пределы (контраст > 0,
 * середина в 0…1, кривая строится при подтяжке AE) проверяет Rust.
 *
 * `toneBase` — модель основы тона на один запуск (intent-параметр `tone_base`, поле `render.viewfinder.tone.base`,
 * сессия 14a, решение 182): `agx`, `aces`, `filmic` или `legacy`. Kotlin значение не разбирает, а передаёт строкой как
 * есть; неизвестное имя и модель, которой ещё нет на GPU, Rust отвергает при initialize громко (ошибка называет поле
 * `viewfinder.tone`), а не берёт молча умолчание.
 *
 * `surfacePanelDensity` / `surfaceEdgeAlpha` / `surfaceEdgeWidthPt` — поверхность панелей экрана на один запуск
 * (intent-параметры `surface_panel_density`, `surface_edge_alpha`, `surface_edge_width_pt`, секция
 * `camera_screen.tokens.surface`, сессия 14p, решения 263, 297, 301): подбор плотности панелей и ободка PHOTO глазами
 * владельца без пересборки. Плотность панели общая у PHOTO и раздела калибровки. Число уходит в JSON числом, а
 * нечисловая строка — как есть строкой: Rust отвергает её при initialize громко, а не берёт молча умолчание.
 *
 * `unchangedFrame` — политика пропуска тиков без изменений на один запуск (intent-параметр `unchanged_frame`, поле
 * `render.unchanged_frame.policy`, решение 214, сессия 16a): `skip` (= `skip_when_unchanged`) или `always` (=
 * `always_redraw`, умолчание продукта до замера на телефоне). Kotlin значение не разбирает, а передаёт строкой как есть;
 * неверное значение Rust отвергает при initialize громко, ошибка называет поле `unchanged_frame.policy`.
 *
 * `saturationWorkloads` / `saturationMeasureMs` / `saturationWarmupMs` — список работ, окно замера и прогрев сценария
 * `gpu-saturation-bench` на один запуск (intent-параметры `saturation_workloads`, `saturation_measure_ms`,
 * `saturation_warmup_ms`, секция `camera.scenarios.saturation`, 16a P4b). Имена работ Kotlin не разбирает, а передаёт
 * как есть: неизвестное имя и неверные числа Rust отвергает при initialize.
 *
 * `stabBudgetStandardMs` / `stabBudgetActionMs` — бюджеты задержки видеостабилизатора на один запуск (intent-параметры
 * `stab_budget_standard_ms` и `stab_budget_action_ms`, секция `camera.video_stabilization.latency_budgets`, поля
 * `standard_ms` и `action_and_horizon_ms`): на сколько миллисекунд кадр показывается и пишется позже ради сглаживания
 * (режим `Standard` и режимы `Action`/`Horizon`). Нужны, чтобы владелец подобрал задержку сравнением A/B на телефоне
 * без пересборки. Число уходит в JSON числом, а нечисловая строка — как есть строкой: Rust отвергает её при initialize
 * громко, а не берёт молча умолчание. Пределы (≈ 17…200 мс) проверяет Rust, ошибка называет поле. Без параметра поля
 * нет, и Rust берёт умолчание (≈ 67 и ≈ 133 мс).
 *
 * `videoBudgetPlan` — план сценария `video-budget` одной строкой JSON (intent-параметр `video_budget_plan`, секция
 * `camera.scenarios.video_budget`, сессия video 11a): разрешение, частота, цвет, стабилизация, длина записи, действия,
 * подавление работ GPU, режим приёмки. Строку разбирает и проверяет Rust (неизвестное поле или значение — отказ
 * initialize, ошибка называет поле); Kotlin лишь проверяет, что это JSON-объект. Без параметра — план по умолчанию.
 *
 * `videoPathAb` — переключатели A/B видеопути одной строкой JSON (intent-параметр `video_path_ab`, секция
 * `render.video_path_ab`): ожидание картинки кодера, момент показа, предел шагов, число картинок, начальное
 * подавление работ GPU. Строку проверяет Rust (неизвестное поле — отказ initialize). Без параметра — продуктовый путь.
 *
 * `lateLatch` — поздний захват кадра камеры (intent-параметр `late_latch`, поле `render.present_target.late_latch`):
 * `disabled` или `before_camera_poll`. Значение — строкой как есть, проверяет Rust.
 *
 * `encoderOperatingRatePercent` — рабочая частота видеокодера в процентах от частоты файла (intent-параметр
 * `encoder_operating_rate_percent`, поле `shell.encoder_operating_rate_percent`): `KEY_OPERATING_RATE = fps × N / 100`,
 * `100..=400`. Число уходит в JSON числом, а нечисловая строка — как есть: Rust отвергает её при initialize громко, а
 * не берёт молча умолчание. Без параметра поля нет, и Rust берёт 100 (рабочая частота равна частоте файла).
 *
 * `encoderMaxBFrames` — максимум B-кадров между опорными (intent-параметр `encoder_max_b_frames`, поле
 * `shell.encoder_max_b_frames`): `KEY_MAX_B_FRAMES`, `0` — явный запрет. Без параметра ключ в формат кодера не
 * кладётся. Число уходит числом, нечисловая строка — как есть (Rust отвергает её при initialize).
 *
 * `encoderMuxerWrite` — как писать сжатые пакеты в `MediaMuxer` (intent-параметр `encoder_muxer_write`, поле
 * `shell.encoder_muxer_write`): `inline` (умолчание) или `decoupled`. Строка как есть, значение проверяет Rust.
 *
 * `untrustedOpticalAxisCameras` — ID камер, чьей оптической оси из калибровки HAL верить нельзя (профиль
 * телефона из `fasticamera.zoom.untrustedOpticalAxisCameras`, поле `camera.engine.zoom.untrusted_optical_axis_cameras`).
 * Пустой список в JSON не попадает: Rust берёт пустое умолчание. ID проверяет Rust.
 */
data class NativeConfig(
    val buildType: String,
    val logFilter: String,
    val stageBudgetRows: List<String>? = null,
    val stageBudgetSurface: String? = null,
    val stageBudgetScopePage: String? = null,
    val abWindowMs: Long? = null,
    val abPairs: Long? = null,
    val enduranceMs: Long? = null,
    val saturationWorkloads: List<String>? = null,
    val saturationMeasureMs: Long? = null,
    val saturationWarmupMs: Long? = null,
    val exposureController: String? = null,
    val whiteMemory: String? = null,
    val settingsMemory: String? = null,
    val meteringPeriod: String? = null,
    val rawScene: String? = null,
    val shareScenes: String? = null,
    val pausePreview: String? = null,
    val applicationId: String? = null,
    val rawSceneDirectory: String? = null,
    val flightRecorderDirectory: String? = null,
    val flightRecorder: String? = null,
    val flightRecorderLayers: String? = null,
    val flightRecorderGrid: Int? = null,
    val flightRecorderWarpGrid: String? = null,
    val reduceMotion: Boolean = false,
    val toneContrast: String? = null,
    val toneDisplayMiddleGray: String? = null,
    val toneBase: String? = null,
    val mosaicPath: String? = null,
    val previewScale: String? = null,
    val unchangedFrame: String? = null,
    val surfacePanelDensity: String? = null,
    val surfaceEdgeAlpha: String? = null,
    val surfaceEdgeWidthPt: String? = null,
    val stabBudgetStandardMs: String? = null,
    val stabBudgetActionMs: String? = null,
    val untrustedOpticalAxisCameras: List<String> = emptyList(),
    val videoProbeDirectory: String? = null,
    val videoProbePlan: String? = null,
    val videoBudgetPlan: String? = null,
    val videoPathAb: String? = null,
    val lateLatch: String? = null,
    val encoderOperatingRatePercent: String? = null,
    val encoderMaxBFrames: String? = null,
    val encoderMuxerWrite: String? = null,
    val dngMode: String? = null,
    val denoiseMode: String? = null,
) {
    fun toJson(): String {
        val json = JSONObject()
            .put("build_type", buildType)
            .put("log_filter", logFilter)
            // Паспорт телефона для Exif/DNG (`Make`/`Model`): Rust сам ничего не хардкодит (секция `device`).
            .put("device", JSONObject().put("make", Build.MANUFACTURER).put("model", Build.MODEL))
        // Частичные секции: остальные поля camera.* Rust берёт по умолчанию.
        val scenarios = JSONObject()
        // Строки и место замера живут в одной секции `stage_budget`: собираем её целиком, чтобы одно не затёрло другое.
        val stageBudget = JSONObject()
        stageBudgetRows?.let { rows -> stageBudget.put("rows", JSONArray(rows)) }
        stageBudgetSurface?.let { name -> stageBudget.put("surface", name.trim()) }
        stageBudgetScopePage?.let { name -> stageBudget.put("scope_page", name.trim()) }
        if (stageBudget.length() > 0) {
            scenarios.put("viewfinder", JSONObject().put("stage_budget", stageBudget))
        }
        // Настройки живут в одних секциях `power` и `power.ab`: собираем их целиком, чтобы одна не затёрла другую.
        val power = JSONObject()
        val ab = JSONObject()
        abWindowMs?.let { windowMs -> ab.put("window_ms", windowMs) }
        abPairs?.let { pairs -> ab.put("pairs", pairs) }
        if (ab.length() > 0) {
            power.put("ab", ab)
        }
        enduranceMs?.let { durationMs -> power.put("endurance", JSONObject().put("duration_ms", durationMs)) }
        if (power.length() > 0) {
            scenarios.put("power", power)
        }
        // Секция стенда насыщения: список работ и длины окон собираются в один объект.
        val saturation = JSONObject()
        saturationWorkloads?.let { names -> saturation.put("workloads", JSONArray(names)) }
        saturationMeasureMs?.let { measureMs -> saturation.put("measure_ms", measureMs) }
        saturationWarmupMs?.let { warmupMs -> saturation.put("warmup_ms", warmupMs) }
        if (saturation.length() > 0) {
            scenarios.put("saturation", saturation)
        }
        val camera = JSONObject()
        val captureScenario = JSONObject()
        dngMode?.let { mode -> captureScenario.put("dng_mode", mode.trim()) }
        denoiseMode?.let { mode -> captureScenario.put("denoise_mode", mode.trim()) }
        if (captureScenario.length() > 0) {
            scenarios.put("capture", captureScenario)
        }
        if (videoProbePlan != null || videoProbeDirectory != null) {
            val videoProbe = videoProbePlan?.let { JSONObject(it) } ?: JSONObject()
            videoProbeDirectory?.let { dir ->
                if (!videoProbe.has("output_dir")) {
                    videoProbe.put("output_dir", dir)
                }
            }
            scenarios.put("video_probe", videoProbe)
        }
        // План бюджета видеопути: объект целиком в секцию сценария, содержимое проверяет Rust.
        videoBudgetPlan?.let { plan -> scenarios.put("video_budget", JSONObject(plan)) }
        if (scenarios.length() > 0) {
            camera.put("scenarios", scenarios)
        }
        exposureController?.let { name -> camera.put("exposure_controller", name) }
        // Имя режима — строкой как есть: проверяет Rust (неизвестное имя — отказ initialize).
        whiteMemory?.let { mode -> camera.put("white_memory", JSONObject().put("mode", mode.trim())) }
        // Бюджеты задержки видеостабилизатора: число — числом, нечисловая строка — как есть (её отвергнет Rust).
        val stabBudgets = JSONObject()
        stabBudgetStandardMs?.let { value -> stabBudgets.put("standard_ms", numberOrRaw(value)) }
        stabBudgetActionMs?.let { value -> stabBudgets.put("action_and_horizon_ms", numberOrRaw(value)) }
        if (stabBudgets.length() > 0) {
            camera.put("video_stabilization", JSONObject().put("latency_budgets", stabBudgets))
        }
        if (untrustedOpticalAxisCameras.isNotEmpty()) {
            val zoom = JSONObject().put("untrusted_optical_axis_cameras", JSONArray(untrustedOpticalAxisCameras))
            camera.put("engine", JSONObject().put("zoom", zoom))
        }
        if (camera.length() > 0) {
            json.put("camera", camera)
        }
        val tone = JSONObject()
        toneContrast?.let { value -> tone.put("contrast", numberOrRaw(value)) }
        toneDisplayMiddleGray?.let { value -> tone.put("display_middle_gray", numberOrRaw(value)) }
        // Имя модели — строкой как есть: проверяет Rust (неизвестное имя — отказ initialize).
        toneBase?.let { value -> tone.put("base", value.trim()) }
        // Частичная секция render: остальные поля Rust берёт по умолчанию; настройки видоискателя (`tone`,
        // `mosaic_path`) собираются в один объект `viewfinder`, чтобы одно не затёрло другое.
        val render = JSONObject()
        val viewfinder = JSONObject()
        if (tone.length() > 0) {
            viewfinder.put("tone", tone)
        }
        mosaicPath?.let { value -> viewfinder.put("mosaic_path", value.trim()) }
        previewScale?.let { value -> viewfinder.put("preview_scale", value.trim()) }
        if (viewfinder.length() > 0) {
            render.put("viewfinder", viewfinder)
        }
        unchangedFrame?.let { value -> render.put("unchanged_frame", JSONObject().put("policy", value.trim())) }
        // A/B видеопути и поздний захват: содержимое и значения проверяет Rust (render-loop), здесь только форма JSON.
        videoPathAb?.let { value -> render.put("video_path_ab", JSONObject(value)) }
        lateLatch?.let { value -> render.put("present_target", JSONObject().put("late_latch", value.trim())) }
        if (render.length() > 0) {
            json.put("render", render)
        }
        // Переключатели видеокодера (все в одной секции `shell`, чтобы одно не затёрло другое): числа — числами,
        // нечисловая строка — как есть (её отвергнет Rust). Остальные поля секции Rust берёт по умолчанию.
        val shell = JSONObject()
        encoderOperatingRatePercent?.let { value -> shell.put("encoder_operating_rate_percent", numberOrRaw(value)) }
        encoderMaxBFrames?.let { value -> shell.put("encoder_max_b_frames", numberOrRaw(value)) }
        encoderMuxerWrite?.let { value -> shell.put("encoder_muxer_write", value.trim()) }
        if (shell.length() > 0) {
            json.put("shell", shell)
        }
        // Токены поверхности и «меньше движения» живут в одной секции `camera_screen`: собираем её целиком, чтобы одно
        // не затёрло другое.
        val cameraScreen = JSONObject()
        surfaceTokens()?.let { surface -> cameraScreen.put("tokens", JSONObject().put("surface", surface)) }
        if (reduceMotion) {
            cameraScreen.put("motion", "reduced")
        }
        if (cameraScreen.length() > 0) {
            json.put("camera_screen", cameraScreen)
        }
        // Хранилище настроек: `none` → «только память»; остальное — как есть (проверяет Rust).
        // Секция `app_config` собирается целиком: режим хранилища и закрепление частоты замера не затирают друг друга.
        val appConfig = JSONObject()
        settingsMemory?.let { mode -> appConfig.put("mode", appConfigMode(mode)) }
        meteringPeriod?.let { value ->
            appConfig.put("launch_pins", JSONObject().put("metering_period", numberOrRaw(value)))
        }
        // Закрепление тумблера «RAW Scene» (уже нормализовано в `fromIntent`: `on` или `off`).
        rawScene?.let { value ->
            val pins = appConfig.optJSONObject("launch_pins") ?: JSONObject().also { appConfig.put("launch_pins", it) }
            pins.put("raw_scene", value)
        }
        // Закрепление тумблера «Pause Preview» (уже нормализовано в `fromIntent`: `on` или `off`); тот же объект
        // `launch_pins`, что у частоты замера и «RAW Scene»: одно не затирает другое.
        pausePreview?.let { value ->
            val pins = appConfig.optJSONObject("launch_pins") ?: JSONObject().also { appConfig.put("launch_pins", it) }
            pins.put("pause_preview", value)
        }
        if (appConfig.length() > 0) {
            json.put("app_config", appConfig)
        }
        // Раздача сцен по сети: имя пакета есть у всех сборок, закреп `start` — только если дан параметр запуска.
        if (shareScenes != null || applicationId != null) {
            val lanShare = JSONObject()
            shareScenes?.let { value -> lanShare.put("start", value) }
            applicationId?.let { value -> lanShare.put("package", value) }
            json.put("lan_share", lanShare)
        }
        // Запись RAW-сцен: каталог есть у всех сборок (тумблер включает человек или приёмка, а не сборка).
        rawSceneDirectory?.let { directory -> json.put("raw_scene", JSONObject().put("directory", directory)) }
        // Журнал «чёрный ящик»: каталог всем сборкам, переопределение тумблера — только если дан параметр запуска.
        val flightRecorderSection = JSONObject()
        flightRecorderDirectory?.let { directory -> flightRecorderSection.put("directory", directory) }
        flightRecorder?.let { mode -> flightRecorderSection.put("launch_override", mode.trim()) }
        flightRecorderLayers?.let { layers -> flightRecorderSection.put("layers", flightRecorderLayersJson(layers)) }
        flightRecorderGrid?.let { side -> flightRecorderSection.put("summary_grid_side", side) }
        flightRecorderWarpGrid?.let { detail -> flightRecorderSection.put("warp_grid", detail.trim()) }
        if (flightRecorderSection.length() > 0) {
            json.put("flight_recorder", flightRecorderSection)
        }
        return json.toString()
    }

    /**
     * Значение `flight_recorder.layers`: слова `all` и `none` и пустая строка идут строкой (Rust пустую отвергнет),
     * всё остальное — список имён слоёв через запятую, массивом. Имена не проверяются: неизвестное отвергает Rust.
     */
    private fun flightRecorderLayersJson(layers: String): Any {
        val trimmed = layers.trim()
        if (trimmed.isEmpty() || trimmed == "all" || trimmed == "none") {
            return trimmed
        }
        return JSONArray(trimmed.split(',').map { name -> name.trim() })
    }

    /**
     * Частичная секция `camera_screen.tokens.surface` из параметров запуска; `null` — ни один не задан, и Rust берёт
     * токены по умолчанию. Плотность и ободок живут в одной секции: собираем её целиком, чтобы одно не затёрло другое.
     */
    private fun surfaceTokens(): JSONObject? {
        val surface = JSONObject()
        surfacePanelDensity?.let { value -> surface.put("panel_density", numberOrRaw(value)) }
        val edge = JSONObject()
        surfaceEdgeAlpha?.let { value -> edge.put("alpha", numberOrRaw(value)) }
        surfaceEdgeWidthPt?.let { value -> edge.put("width_pt", numberOrRaw(value)) }
        if (edge.length() > 0) {
            surface.put("edge", edge)
        }
        return surface.takeIf { it.length() > 0 }
    }

    /** Число — числом; иначе исходная строка, чтобы Rust отверг её с понятной ошибкой. */
    private fun numberOrRaw(value: String): Any = value.trim().toDoubleOrNull() ?: value

    /** Параметр запуска `settings_memory` → режим хранилища Rust: `none` — только память, остальное — как есть. */
    private fun appConfigMode(settingsMemory: String): String =
        when (val mode = settingsMemory.trim()) {
            "none" -> "in_memory"
            else -> mode
        }

    companion object {
        /** Intent-параметр с фильтром логов, например `info,fasticamera::scenario=trace`. */
        const val EXTRA_LOG_FILTER = "log_filter"

        /** Intent-параметр со строками таблицы `viewfinder-stage-budget` через запятую. */
        const val EXTRA_STAGE_BUDGET_ROWS = "stages"

        /** Intent-параметр с местом замера `viewfinder-stage-budget` (`bare_viewfinder`, `photo_screen`, `calibrate_screen`). */
        const val EXTRA_STAGE_BUDGET_SURFACE = "surface"

        /** Intent-параметр со страницей прибора, которую меряет `viewfinder-stage-budget` на `calibrate_screen`. */
        const val EXTRA_STAGE_BUDGET_SCOPE_PAGE = "scope_page"

        /** Intent-параметр с длиной окна A/B замера тока, мс (строка с целым числом). */
        const val EXTRA_AB_WINDOW_MS = "ab_window_ms"

        /** Intent-параметр с числом пар A/B замера тока на строку (строка с целым числом). */
        const val EXTRA_AB_PAIRS = "ab_pairs"

        /** Intent-параметр с планом сценария `video-probe` (одна строка JSON, проба 06a). */
        const val EXTRA_VIDEO_PROBE_PLAN = "video_probe_plan"

        /** Intent-параметр с планом сценария `video-budget` (одна строка JSON, бюджет видеопути 11a). */
        const val EXTRA_VIDEO_BUDGET_PLAN = "video_budget_plan"

        /** Intent-параметр с переключателями A/B видеопути (одна строка JSON, секция `render.video_path_ab`). */
        const val EXTRA_VIDEO_PATH_AB = "video_path_ab"

        /** Intent-параметр позднего захвата кадра камеры (`disabled` | `before_camera_poll`). */
        const val EXTRA_LATE_LATCH = "late_latch"

        /** Intent-параметр рабочей частоты видеокодера, % от частоты файла (строка с целым `100..=400`, проверяет Rust). */
        const val EXTRA_ENCODER_OPERATING_RATE_PERCENT = "encoder_operating_rate_percent"

        /** Intent-параметр максимума B-кадров кодера (строка с целым, проверяет Rust; без параметра ключ не кладётся). */
        const val EXTRA_ENCODER_MAX_B_FRAMES = "encoder_max_b_frames"

        /** Intent-параметр режима записи пакетов в муксер (`inline` | `decoupled`, проверяет Rust). */
        const val EXTRA_ENCODER_MUXER_WRITE = "encoder_muxer_write"

        /** Intent-параметр со списком работ `gpu-saturation-bench` через запятую (имена каталога). */
        const val EXTRA_SATURATION_WORKLOADS = "saturation_workloads"

        /** Intent-параметр с окном замера каждой работы `gpu-saturation-bench`, мс (строка с целым числом). */
        const val EXTRA_SATURATION_MEASURE_MS = "saturation_measure_ms"

        /** Intent-параметр с прогревом каждой работы `gpu-saturation-bench`, мс (строка с целым числом). */
        const val EXTRA_SATURATION_WARMUP_MS = "saturation_warmup_ms"

        /** Intent-параметр с длиной прогона `viewfinder-endurance`, мс (строка с целым числом). */
        const val EXTRA_ENDURANCE_MS = "endurance_ms"

        /** Intent-параметр с именем автоэкспозиции: `own` или `vendor` (проверяет Rust). */
        const val EXTRA_EXPOSURE_CONTROLLER = "exposure_controller"

        /** Intent-параметр с режимом памяти белой: `file` или `none` (проверяет Rust). Smoke-прогоны шлют `none`. */
        const val EXTRA_WHITE_MEMORY = "white_memory"

        /** Intent-параметр с режимом хранилища настроек: `file` или `none` (`none` → только память; smoke-прогоны шлют `none`). */
        const val EXTRA_SETTINGS_MEMORY = "settings_memory"

        /** Intent-параметр с частотой замера автоматики на один запуск: 1…15 кадров (границы проверяет Rust). */
        const val EXTRA_METERING_PERIOD = "metering_period"

        /** Intent-параметр с закреплением тумблера «RAW Scene» на один запуск: `on` или `off` (разбор — [OnOffLaunchPin]). */
        const val EXTRA_RAW_SCENE = "raw_scene"

        /** Intent-параметр с закреплением раздачи сцен по сети на один запуск: `on` или `off` (разбор — [OnOffLaunchPin]). */
        const val EXTRA_SHARE_SCENES = "share_scenes"

        /** Intent-параметр с закреплением тумблера «Pause Preview» на один запуск: `on` или `off` (разбор — [OnOffLaunchPin]). */
        const val EXTRA_PAUSE_PREVIEW = "pause_preview"

        /** Подкаталог внешней папки приложения для сцен RAW. */
        private const val RAW_SCENE_DIRECTORY_NAME = "raw-scenes"

        /** Intent-параметр с переопределением тумблера журнала «чёрный ящик» на один запуск: `on` или `off` (проверяет Rust). */
        const val EXTRA_FLIGHT_RECORDER = "flight_recorder"

        /** Intent-параметр со слоями журнала на один запуск: `all`, `none` или имена через запятую (проверяет Rust). */
        const val EXTRA_FLIGHT_RECORDER_LAYERS = "flight_recorder_layers"

        /** Intent-параметр со стороной сетки зон сводки шейдера на один запуск (число, допустимость проверяет Rust). */
        const val EXTRA_FLIGHT_RECORDER_GRID = "flight_recorder_grid"

        /** Intent-параметр с подробностью сетки искажения стабилизатора на один запуск: `full` или `summary_only` (проверяет Rust). */
        const val EXTRA_FLIGHT_RECORDER_WARP_GRID = "flight_recorder_warp_grid"

        /** Подкаталог внешней папки приложения для журналов «чёрного ящика». */
        private const val FLIGHT_RECORDER_DIRECTORY_NAME = "flight-recorder"

        /** Intent-параметр с контрастом тона видоискателя (строка с числом, проверяет Rust). */
        const val EXTRA_TONE_CONTRAST = "tone_contrast"

        /** Intent-параметр со средним серым экрана, линейная яркость 0…1 (строка с числом, проверяет Rust). */
        const val EXTRA_TONE_DISPLAY_MIDDLE_GRAY = "tone_display_middle_gray"

        /** Intent-параметр с моделью основы тона: `agx`, `aces`, `filmic` или `legacy` (проверяет Rust). */
        const val EXTRA_TONE_BASE = "tone_base"
        /** Intent-параметр пути мозаики видоискателя: `fused` или `cleaned_mosaic` (проверяет Rust). */
        const val EXTRA_MOSAIC_PATH = "mosaic_path"

        /** Intent-параметр масштаба сетки превью видоискателя: `full_sensor` или `screen_size` (проверяет Rust). */
        const val EXTRA_PREVIEW_SCALE = "preview_scale"
        /** Intent-параметр режима DNG сценария `capture`: `untouched` или `cleaned` (проверяет Rust). */
        const val EXTRA_DNG_MODE = "dng_mode"
        /** Intent-параметр режима шумодава сценария `capture`: `off`, `bilateral_5x5` или `chroma_only` (проверяет Rust). */
        const val EXTRA_DENOISE_MODE = "denoise_mode"
        /** Intent-параметр с политикой пропуска тиков без изменений: `skip` или `always` (проверяет Rust). */
        const val EXTRA_UNCHANGED_FRAME = "unchanged_frame"

        /** Intent-параметр с плотностью панелей экрана, 0…1 (строка с числом, проверяет Rust). */
        const val EXTRA_SURFACE_PANEL_DENSITY = "surface_panel_density"

        /** Intent-параметр с непрозрачностью ободка панелей PHOTO, 0…1 (строка с числом, проверяет Rust). */
        const val EXTRA_SURFACE_EDGE_ALPHA = "surface_edge_alpha"

        /** Intent-параметр с толщиной ободка панелей PHOTO, pt (строка с числом, проверяет Rust). */
        const val EXTRA_SURFACE_EDGE_WIDTH_PT = "surface_edge_width_pt"

        /** Intent-параметр с бюджетом задержки стабилизатора режима Standard, мс (строка с числом, проверяет Rust). */
        const val EXTRA_STAB_BUDGET_STANDARD_MS = "stab_budget_standard_ms"

        /** Intent-параметр с бюджетом задержки стабилизатора режимов Action и Horizon, мс (строка с числом, проверяет Rust). */
        const val EXTRA_STAB_BUDGET_ACTION_MS = "stab_budget_action_ms"

        /**
         * «Меньше движения» из системы: Android выключил анимации, если масштаб анимаций равен нулю. Нет значения в
         * настройках — по умолчанию 1.0 (анимации есть), поэтому без явного нуля движение обычное.
         */
        fun systemReducesMotion(contentResolver: ContentResolver): Boolean =
            Settings.Global.getFloat(contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1.0f) == 0.0f

        fun fromIntent(
            intent: Intent,
            contentResolver: ContentResolver,
            externalFilesDirectory: File?,
        ): NativeConfig = NativeConfig(
            buildType = BuildConfig.BUILD_TYPE,
            logFilter = intent.getStringExtra(EXTRA_LOG_FILTER) ?: BuildConfig.LOG_FILTER,
            stageBudgetRows = intent.getStringExtra(EXTRA_STAGE_BUDGET_ROWS)
                ?.split(',')
                ?.map { it.trim() }
                ?.filter { it.isNotEmpty() },
            // Нет параметра — null, место замера не попадает в JSON, Rust берёт `bare_viewfinder`.
            stageBudgetSurface = intent.getStringExtra(EXTRA_STAGE_BUDGET_SURFACE),
            // Нет параметра — null, страница не попадает в JSON, меряется та, на которой раздел открылся.
            stageBudgetScopePage = intent.getStringExtra(EXTRA_STAGE_BUDGET_SCOPE_PAGE),
            // Не число — параметр не применяется, а initialize идёт с окном по умолчанию: скрипт
            // device-smoke.sh пропускает сюда только цифры, так что это лишь защита от ручного вызова.
            abWindowMs = intent.getStringExtra(EXTRA_AB_WINDOW_MS)?.toLongOrNull(),
            // Так же, как окно A/B: не число — умолчание конфига (скрипт пропускает только цифры).
            abPairs = intent.getStringExtra(EXTRA_AB_PAIRS)?.toLongOrNull(),
            // Так же, как окно A/B: не число — умолчание конфига (скрипт пропускает только цифры).
            enduranceMs = intent.getStringExtra(EXTRA_ENDURANCE_MS)?.toLongOrNull(),
            // Нет параметра — null, поле в JSON не попадает, Rust берёт умолчание (все работы каталога).
            saturationWorkloads = intent.getStringExtra(EXTRA_SATURATION_WORKLOADS)
                ?.split(',')
                ?.map { it.trim() }
                ?.filter { it.isNotEmpty() },
            // Так же, как окно A/B: не число — умолчание конфига (скрипт пропускает только цифры).
            saturationMeasureMs = intent.getStringExtra(EXTRA_SATURATION_MEASURE_MS)?.toLongOrNull(),
            saturationWarmupMs = intent.getStringExtra(EXTRA_SATURATION_WARMUP_MS)?.toLongOrNull(),
            // Нет параметра — null, поле в JSON не попадает, Rust берёт умолчание (own).
            exposureController = intent.getStringExtra(EXTRA_EXPOSURE_CONTROLLER),
            // Нет параметра — null, поле в JSON не попадает, Rust берёт умолчание (file).
            whiteMemory = intent.getStringExtra(EXTRA_WHITE_MEMORY),
            // Нет параметра — null, секция в JSON не попадает, Rust берёт умолчание (файл настроек).
            settingsMemory = intent.getStringExtra(EXTRA_SETTINGS_MEMORY),
            // Нет параметра — null, закрепления нет, частоту замера решает настройка.
            meteringPeriod = intent.getStringExtra(EXTRA_METERING_PERIOD),
            // Нет параметра — null, закрепления нет, тумблер решает настройка; неверное значение — исключение.
            rawScene = intent.getStringExtra(EXTRA_RAW_SCENE)?.let { OnOffLaunchPin.normalize(EXTRA_RAW_SCENE, it) },
            // Нет параметра — null, закрепа нет, раздачу включает человек; неверное значение — исключение.
            shareScenes = intent.getStringExtra(EXTRA_SHARE_SCENES)?.let { OnOffLaunchPin.normalize(EXTRA_SHARE_SCENES, it) },
            // Нет параметра — null, закрепа нет, паузу решает настройка; неверное значение — исключение.
            pausePreview = intent.getStringExtra(EXTRA_PAUSE_PREVIEW)?.let { OnOffLaunchPin.normalize(EXTRA_PAUSE_PREVIEW, it) },
            // Пакет есть у каждой сборки: раздача называет его в `/v1/info`.
            applicationId = BuildConfig.APPLICATION_ID,
            // Каталог сцен есть у всех сборок; нет внешней папки — null, секции в JSON нет.
            rawSceneDirectory = externalFilesDirectory?.let { File(it, RAW_SCENE_DIRECTORY_NAME).absolutePath },
            // Каталог журналов есть у всех сборок; нет внешней папки — null, поле в JSON не попадает.
            flightRecorderDirectory = externalFilesDirectory?.let { File(it, FLIGHT_RECORDER_DIRECTORY_NAME).absolutePath },
            // Нет параметра — null, поле в JSON не попадает, решает тумблер настроек.
            flightRecorder = intent.getStringExtra(EXTRA_FLIGHT_RECORDER),
            // Нет параметра — null, поле в JSON не попадает, слои решают настройки.
            flightRecorderLayers = intent.getStringExtra(EXTRA_FLIGHT_RECORDER_LAYERS),
            // Нет параметра или не число — null, сетку решает настройка.
            flightRecorderGrid = intent.getStringExtra(EXTRA_FLIGHT_RECORDER_GRID)?.toIntOrNull(),
            // Нет параметра — null, поле в JSON не попадает, подробность решает настройка.
            flightRecorderWarpGrid = intent.getStringExtra(EXTRA_FLIGHT_RECORDER_WARP_GRID),
            reduceMotion = systemReducesMotion(contentResolver),
            // Нет параметра — null, секция тона в JSON не попадает, Rust берёт умолчание.
            toneContrast = intent.getStringExtra(EXTRA_TONE_CONTRAST),
            toneDisplayMiddleGray = intent.getStringExtra(EXTRA_TONE_DISPLAY_MIDDLE_GRAY),
            toneBase = intent.getStringExtra(EXTRA_TONE_BASE),
            mosaicPath = intent.getStringExtra(EXTRA_MOSAIC_PATH),
            previewScale = intent.getStringExtra(EXTRA_PREVIEW_SCALE),
            // Нет параметра — null, секция в JSON не попадает, Rust берёт умолчание (always_redraw).
            unchangedFrame = intent.getStringExtra(EXTRA_UNCHANGED_FRAME),
            // Нет параметров — null, секция токенов в JSON не попадает, Rust берёт умолчание (решения 263, 297).
            surfacePanelDensity = intent.getStringExtra(EXTRA_SURFACE_PANEL_DENSITY),
            surfaceEdgeAlpha = intent.getStringExtra(EXTRA_SURFACE_EDGE_ALPHA),
            surfaceEdgeWidthPt = intent.getStringExtra(EXTRA_SURFACE_EDGE_WIDTH_PT),
            // Нет параметров — null, секция бюджетов в JSON не попадает, Rust берёт умолчание (≈ 67 и ≈ 133 мс).
            stabBudgetStandardMs = intent.getStringExtra(EXTRA_STAB_BUDGET_STANDARD_MS),
            stabBudgetActionMs = intent.getStringExtra(EXTRA_STAB_BUDGET_ACTION_MS),
            // Профиль телефона из gradle.properties: пустая строка — список пуст.
            untrustedOpticalAxisCameras = BuildConfig.UNTRUSTED_OPTICAL_AXIS_CAMERAS
                .split(',')
                .map { it.trim() }
                .filter { it.isNotEmpty() },
            videoProbeDirectory = videoProbeDirectoryFor(intent, externalFilesDirectory),
            videoProbePlan = intent.getStringExtra(EXTRA_VIDEO_PROBE_PLAN),
            videoBudgetPlan = intent.getStringExtra(EXTRA_VIDEO_BUDGET_PLAN),
            videoPathAb = intent.getStringExtra(EXTRA_VIDEO_PATH_AB),
            lateLatch = intent.getStringExtra(EXTRA_LATE_LATCH),
            encoderOperatingRatePercent = intent.getStringExtra(EXTRA_ENCODER_OPERATING_RATE_PERCENT),
            encoderMaxBFrames = intent.getStringExtra(EXTRA_ENCODER_MAX_B_FRAMES),
            encoderMuxerWrite = intent.getStringExtra(EXTRA_ENCODER_MUXER_WRITE),
            dngMode = intent.getStringExtra(EXTRA_DNG_MODE),
            denoiseMode = intent.getStringExtra(EXTRA_DENOISE_MODE),
        )

        /** Каталог видеопробы 06a (`Android/data/<пакет>/files/video-probe`): передаётся только при запуске пробы. */
        fun videoProbeDirectoryFor(intent: Intent, externalFilesDirectory: File?): String? {
            val isProbeScenario = intent.getStringExtra(MainActivity.EXTRA_SCENARIO) == "video-probe"
            val hasPlan = intent.getStringExtra(EXTRA_VIDEO_PROBE_PLAN) != null
            if (!isProbeScenario && !hasPlan) {
                return null
            }
            return externalFilesDirectory?.let { File(it, "video-probe").absolutePath }
        }
    }
}
