package dev.fasticamera

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.graphics.Insets
import android.os.Bundle
import android.util.Log
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import org.json.JSONObject

/**
 * Единственный экран: полноэкранный `SurfaceView` (на нём будет рисовать Rust/Vulkan, сессия 03)
 * и, только у smoke-сценариев, текстовая строка статуса. Логики здесь нет — только маршрутизация
 * событий Android в Rust (`ShellBridge`) и вызовов Rust в Android (`ShellPlatform`).
 * Портрет зафиксирован в манифесте: как в камере iOS, поворачиваются иконки, а не раскладка.
 */
class MainActivity : Activity() {
    private lateinit var platform: ShellPlatform

    /** Последние отправленные в Rust зоны системных жестов: повтор тех же чисел не пересылаем. */
    private var lastSystemGestureZones: Insets? = null

    /** Последняя отправленная в Rust безопасная зона: повтор тех же чисел не пересылаем. */
    private var lastSafeArea: Insets? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Повтор старого интента (из недавних или восстановление) не исполняет параметры прошлого запуска: иначе
        // интент smoke-сценария запустил бы сценарий снова, вплоть до записи сцены (`LaunchReplayGuard`).
        if (LaunchReplayGuard.isReplayOfEarlierLaunch(intent.flags, restoredFromSavedState = savedInstanceState != null)) {
            if (intent.extras?.isEmpty == false) {
                Log.i(LOG_TAG, "повтор старого запуска: параметры запуска не исполняются, обычная камера")
            }
            intent = Intent(this, MainActivity::class.java)
        }
        val surfaceView = SurfaceView(this)
        // Строка статуса — только у smoke-сценариев: при обычном запуске поверх экрана камеры нет ничего (решение
        // владельца 230), отчёт `initialize` (и ошибка запуска) уходит в logcat.
        val scenario = intent.getStringExtra(EXTRA_SCENARIO)
        val scenarioStatusView = scenario?.let { createScenarioStatusView() }
        // Плашка подсказок владельцу (внизу, GONE в покое) поверх видоискателя и строки статуса.
        val promptView = OperatorPromptView(this)
        setContentView(FrameLayout(this).apply {
            addView(surfaceView)
            scenarioStatusView?.let { addView(it) }
            addView(promptView)
            // Зоны обязательных системных жестов уходят в Rust: свайп от края, вытягивающий скрытую панель
            // навигации, приходит в окно и обычными касаниями, а экран камеры не должен считать его своим.
            setOnApplyWindowInsetsListener { _, insets ->
                forwardSystemGestureZones(insets)
                forwardSafeArea(insets)
                insets
            }
        })
        // После setContentView: контроллер панелей живёт у DecorView, а её создаёт setContentView.
        enterFullscreen()

        val initReport = NativeBridge.initialize(NativeConfig.fromIntent(intent, contentResolver, getExternalFilesDir(null)).toJson(), packageName, filesDir.absolutePath)
        logIfInitFailed(initReport)

        platform = ShellPlatform(this, promptView)
        ShellBridge.nativeAttach(platform)
        surfaceView.holder.addCallback(SurfaceCallbacks)
        surfaceView.setOnTouchListener { _, event ->
            ShellBridge.nativeTouch(event)
            true
        }

        if (scenario != null) {
            scenarioStatusView?.text = NativeBridge.runScenario(scenario)
        }
    }

    /** Текст отчёта сценария с отступом от выреза: панели скрыты, но вырез камеры остаётся. */
    private fun createScenarioStatusView(): TextView = TextView(this).apply {
        setOnApplyWindowInsetsListener { view, insets ->
            val safe = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            view.setPadding(
                safe.left + STATUS_PADDING_PX,
                safe.top + STATUS_PADDING_PX,
                safe.right + STATUS_PADDING_PX,
                safe.bottom + STATUS_PADDING_PX,
            )
            insets
        }
    }

    /**
     * Пересылает зоны системных жестов в Rust при каждом изменении. `getInsetsIgnoringVisibility` даёт зону
     * и при скрытой панели (обычный `getInsets` вернул бы ноль). Окно с `SurfaceView` на весь экран, поэтому
     * толщины от краёв окна — это толщины от краёв surface. Решений здесь нет: только пересылка.
     */
    private fun forwardSystemGestureZones(insets: WindowInsets) {
        val zones = insets.getInsetsIgnoringVisibility(WindowInsets.Type.mandatorySystemGestures())
        if (zones == lastSystemGestureZones) return
        lastSystemGestureZones = zones
        ShellBridge.nativeSystemGestureZones(zones.left, zones.top, zones.right, zones.bottom)
    }

    /**
     * Пересылает безопасную зону в Rust при каждом изменении: одно объединение всего, что мешает управлению у края —
     * системные панели, вырез камеры, полосы обязательных жестов (объединяет сама платформа, по наибольшей толщине).
     * `getInsetsIgnoringVisibility` — чтобы скрытые панели не обнулили числа и раскладка не прыгала, когда их
     * вытягивают свайпом.
     */
    private fun forwardSafeArea(insets: WindowInsets) {
        val safeArea = insets.getInsetsIgnoringVisibility(
            WindowInsets.Type.systemBars() or
                WindowInsets.Type.displayCutout() or
                WindowInsets.Type.mandatorySystemGestures(),
        )
        if (safeArea == lastSafeArea) return
        lastSafeArea = safeArea
        ShellBridge.nativeSafeArea(safeArea.left, safeArea.top, safeArea.right, safeArea.bottom)
    }

    /**
     * Вернувшись в фокус (после шторки уведомлений, другого приложения), панели снова скрываем: иначе они
     * остаются висеть (рекомендация документации immersive).
     */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            enterFullscreen()
        }
    }

    override fun onResume() {
        super.onResume()
        // Android доставляет `onActivityResult` ДО `onResume`: если системный пикер папки всё ещё числится открытым
        // после ухода Activity на паузу, ответа не будет никогда. Закрываем его (итог «недоступно» с настоящим
        // номером запроса) ДО `nativeResumed`: тогда Rust к моменту «Activity на экране» уже видит запрос закрытым
        // обычным путём, а не получает возобновление поверх зависшего «пикер открыт». Не в `onCreate`/`onDestroy`:
        // при пересоздании Activity под пикером ответ всё равно придёт в новый экземпляр.
        if (::platform.isInitialized) {
            platform.abandonSafPickerIfStillWaiting()
        }
        ShellBridge.nativeResumed()
    }

    override fun onPause() {
        // Диалог ввода текста не переживает уход с переднего плана: Rust получает «отмена».
        if (::platform.isInitialized) {
            platform.cancelTextInput()
            // Пока пикер папки открыт, Activity закономерно на паузе; признак нужен onResume, чтобы отличить
            // «пикер закрыт без ответа» от «пикер ещё запускается».
            platform.noteActivityPausedForSafPicker()
        }
        ShellBridge.nativePaused()
        super.onPause()
    }

    override fun onDestroy() {
        // onCreate мог упасть раньше, чем создал платформу: тогда отключать нечего.
        if (::platform.isInitialized) {
            ShellBridge.nativeDetach(platform)
            platform.release()
        }
        super.onDestroy()
    }

    /**
     * Все клавиши идут в Rust как есть; решает он. `true` от Rust — клавиша громкости наша, событие
     * потребляется (громкость не меняется, системный ползунок не всплывает). Остальные клавиши
     * и клавиши, которые Rust не принял, обрабатываются системой как обычно (`super`).
     * `dispatchKeyEvent`, а не `onKeyDown`/`onKeyUp`: один вход для нажатия, автоповтора и отпускания.
     */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val consumedByRust = ShellBridge.nativeHardwareKey(event.keyCode, event.action, event.repeatCount, event.eventTime)
        return consumedByRust || super.dispatchKeyEvent(event)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == ShellPlatform.CAMERA_PERMISSION_REQUEST) {
            // Значение rationale — после ответа: по нему Rust отличает первый отказ от постоянного.
            val showRationale = shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)
            ShellBridge.nativeCameraPermissionResult(grantResults, showRationale)
        } else if (requestCode == ShellPlatform.AUDIO_PERMISSION_REQUEST) {
            val showRationale = shouldShowRequestPermissionRationale(Manifest.permission.RECORD_AUDIO)
            ShellBridge.nativeAudioPermissionResult(grantResults, showRationale)
        }
    }

    @Deprecated("Activity.onActivityResult используется для SAF ACTION_OPEN_DOCUMENT_TREE без AndroidX")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == ShellPlatform.SAF_TREE_PICKER_REQUEST && ::platform.isInitialized) {
            platform.onSafDirectoryPickerResult(resultCode, data)
        }
    }

    /** Окно под вырезом камеры, системные панели скрыты и появляются свайпом от края. */
    private fun enterFullscreen() {
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }
        window.insetsController?.let { controller ->
            controller.hide(WindowInsets.Type.systemBars())
            controller.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
    }

    /**
     * Если initialize не прошёл, нативное логирование может быть не установлено, и отказ
     * не дошёл бы до logcat. Поэтому его дублирует Kotlin.
     */
    private fun logIfInitFailed(initReport: String) {
        val status = JSONObject(initReport).optString("status")
        if (status == "failed") {
            Log.e(LOG_TAG, "native initialize failed: $initReport")
        } else {
            Log.i(LOG_TAG, "native initialize: $initReport")
        }
    }

    /** Колбэки surface → Rust без обработки. */
    private object SurfaceCallbacks : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) = ShellBridge.nativeSurfaceCreated(holder.surface)

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
            ShellBridge.nativeSurfaceChanged(width, height)

        override fun surfaceDestroyed(holder: SurfaceHolder) = ShellBridge.nativeSurfaceDestroyed()
    }

    companion object {
        /** Intent-параметр с именем smoke-сценария (`scripts/device-smoke.sh`). */
        const val EXTRA_SCENARIO = "scenario"

        /** Тот же тег, что у нативных логов: скрипты фильтруют logcat по нему. */
        private const val LOG_TAG = "Fasticamera"

        private const val STATUS_PADDING_PX = 48
    }
}
