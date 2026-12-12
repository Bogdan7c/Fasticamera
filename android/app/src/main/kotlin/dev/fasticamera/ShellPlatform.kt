package dev.fasticamera

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.VibrationAttributes
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.WindowManager

/**
 * Команды Rust → Android (crate `android-shell`, модули `android::platform_calls` и
 * `android::haptic_query`). Rust вызывает эти методы со своего потока команд.
 *
 * Здесь нет решений: какой эффект играть, когда просить разрешение — решает Rust. Методы только
 * переводят вызов в API платформы. Вибромотор потокобезопасен и вызывается сразу; операции с
 * окном и Activity переносятся на главный поток, а их отказ сообщается в Rust кодом `COMMAND_*`.
 */
class ShellPlatform(private val activity: Activity, private val promptView: OperatorPromptView) {
    private val vibrator: Vibrator =
        activity.getSystemService(VibratorManager::class.java).defaultVibrator

    private val batteryManager: BatteryManager =
        activity.getSystemService(BatteryManager::class.java)

    /** Вибрация как «отклик на касание»: система применяет пользовательскую силу и выключатель. */
    private val touchFeedback: VibrationAttributes =
        VibrationAttributes.createForUsage(VibrationAttributes.USAGE_TOUCH)

    // Сервисы снимка (сессия 14): только обёртки над API платформы, живут вместе с Activity.
    // Контекст приложения, а не Activity: запись снимка не должна держать Activity в памяти.
    private val mediaStore = StillMediaStore(activity.applicationContext).also { it.startOrphanSweepOnce() }
    private val heifEncoder = StillHeifEncoder(mediaStore)
    private val jpegCompressor = StillJpegCompressor()
    private val shutterSound = StillShutterSound(activity.applicationContext)
    private val videoProbeRecorder = VideoProbeRecorder(activity.applicationContext)
    private val safStorage = SafStorageBridge(activity.applicationContext)
    private val videoRecorder = VideoMediaCodecBridge(activity.applicationContext, safStorage)
    private val audioRouter = AudioRoutingController(activity.applicationContext)
    private val audioRecordBridge = AudioRecordBridge(activity.applicationContext)

    /** Диалог ввода текста с системной клавиатурой (решение 197). */
    private val textInput = TextInputDialog(activity)

    /** Хранилище фото снимка (Rust: `still_media_store`). */
    fun stillMediaStore(): StillMediaStore = mediaStore

    /** Фабрика кодеров HEIF снимка (Rust: `still_heif_encoder`). */
    fun stillHeifEncoder(): StillHeifEncoder = heifEncoder

    /** Сжатие JPEG снимка (Rust: `still_jpeg`). */
    fun stillJpegCompressor(): StillJpegCompressor = jpegCompressor

    /** Прибор пробы записи видео 06a (Rust: `video_probe_recorder`). */
    fun videoProbeRecorder(): VideoProbeRecorder = videoProbeRecorder

    /** Продуктовый видеорекордер (Rust: `video_recorder`). */
    fun videoRecorder(): VideoMediaCodecBridge = videoRecorder

    /** Платформенный мост SAF-папок и USB OTG (Rust: `saf_storage`). */
    fun safStorage(): SafStorageBridge = safStorage

    /** Маршрутизатор микрофонов и защита музыки (`VD13`, `A1`, `A3`). */
    fun audioRouter(): AudioRoutingController = audioRouter

    /** Запасной захват звука `AudioRecord` (`Vendor` CAMCORDER + фоллбэк `OwnDsp`). */
    fun audioRecordBridge(): AudioRecordBridge = audioRecordBridge

    /**
     * Звук затвора. Вызывается с потока `fasticamera-platform`; исключение уходит в Rust как отказ
     * команды [COMMAND_PLAY_SHUTTER_SOUND] (`PlatformCommandFailed`).
     */
    fun playShutterSound() = shutterSound.play()

    fun playVideoStartSound() = shutterSound.playVideoStart()

    fun playVideoStopSound() = shutterSound.playVideoStop()

    fun startVideoForegroundService(includeMicrophone: Boolean) =
        VideoRecordingForegroundService.start(activity.applicationContext, includeMicrophone)

    fun stopVideoForegroundService() =
        VideoRecordingForegroundService.stop(activity.applicationContext)

    /**
     * Rust: `PlatformCall::RequestSafDirectoryTree` (условия приёма — `SafPickAcceptance`). JNI-сигнатура
     * `(JLjava/lang/String;Z)V`. Права прочих каталогов здесь больше не отпускаются: это решает Rust, по одному
     * каталогу, через [releaseSafGrant].
     */
    fun requestSafDirectoryTree(
        id: Long,
        initialTreeUri: String?,
        expectRemovableUsb: Boolean,
    ) = onMainThread(COMMAND_REQUEST_SAF_TREE) {
        safStorage.openDirectoryPicker(
            activity,
            id,
            initialTreeUri,
            expectRemovableUsb = expectRemovableUsb,
        )
    }

    /**
     * Rust: отпустить постоянное право РОВНО этого каталога (он перестал быть местом записи, отклонён или его никто
     * не принял). JNI-сигнатура `(Ljava/lang/String;)V`. Работа идёт на рабочем потоке SAF (не пересекается с
     * взятием права) и не блокирует вызывающего; сбой уходит в Rust как отказ команды [COMMAND_RELEASE_SAF_GRANT]
     * (`PlatformCommandFailed`), а не глотается.
     */
    fun releaseSafGrant(treeUri: String) = safStorage.releasePersistedGrant(treeUri) { error ->
        ShellBridge.nativePlatformCommandFailed(COMMAND_RELEASE_SAF_GRANT, error.toString())
    }

    fun onSafDirectoryPickerResult(resultCode: Int, data: Intent?) =
        safStorage.handleActivityResult(resultCode, data)

    /** `MainActivity.onPause`: Activity ушла (возможно, под системный пикер папки). Главный поток. */
    fun noteActivityPausedForSafPicker() = safStorage.noteActivityPaused()

    /**
     * `MainActivity.onResume`: пикер папки, ответ которого так и не пришёл, закрывается итогом «недоступно» с его
     * настоящим номером запроса (см. [SafStorageBridge.abandonPickerIfStillWaiting]). Главный поток.
     */
    fun abandonSafPickerIfStillWaiting() = safStorage.abandonPickerIfStillWaiting()

    /**
     * Показывает диалог ввода текста; ответ уходит в Rust сам (`ShellBridge.nativeTextInputResult`), включая сбой
     * показа, поэтому здесь отказ команды не используется.
     */
    fun requestText(id: Long, purpose: Int, initialText: String, maxChars: Int) =
        onMainThread(COMMAND_REQUEST_TEXT_INPUT) { textInput.show(id, purpose, initialText, maxChars) }

    /** Activity уходит с переднего плана: открытый диалог ввода закрывается как «отмена». Главный поток. */
    fun cancelTextInput() = textInput.cancelOpenDialog()

    /** Отпускает ресурсы, не зависящие от сборщика мусора (Activity уничтожается). */
    fun release() = shutterSound.release()

    fun hasVibrator(): Boolean = vibrator.hasVibrator()

    fun hasAmplitudeControl(): Boolean = vibrator.hasAmplitudeControl()

    /** [primitive] — `VibrationEffect.Composition.PRIMITIVE_*`. */
    fun isPrimitiveSupported(primitive: Int): Boolean = vibrator.arePrimitivesSupported(primitive)[0]

    /** [effect] — `VibrationEffect.EFFECT_*`; ответ — `Vibrator.VIBRATION_EFFECT_SUPPORT_*`. */
    fun effectSupport(effect: Int): Int = vibrator.areEffectsSupported(effect)[0]

    fun playPrimitive(primitive: Int, scale: Float) {
        val effect = VibrationEffect.startComposition().addPrimitive(primitive, scale).compose()
        vibrator.vibrate(effect, touchFeedback)
    }

    fun playPredefinedEffect(effect: Int) {
        vibrator.vibrate(VibrationEffect.createPredefined(effect), touchFeedback)
    }

    /** Волна: длительности шагов в мс и амплитуды 0–255 (0 — пауза), без повтора. */
    fun playWaveform(timings: LongArray, amplitudes: IntArray) {
        vibrator.vibrate(VibrationEffect.createWaveform(timings, amplitudes, NO_REPEAT), touchFeedback)
    }

    /**
     * Сырой снимок батареи одним вызовом (Rust: `android::power_sampler`, раскладка слотов —
     * `crates/android-shell/src/battery_snapshot.rs`, модуль `slot`). Вызывается с потока
     * `fasticamera-power`, не с главного. Толкований здесь нет: «не поддержано» передаётся как
     * есть (`Long.MIN_VALUE` от `getLongProperty`, `Int.MIN_VALUE` вместо отсутствующего extra).
     */
    fun readBatterySnapshot(): LongArray {
        val currentMicroamps = batteryManager.getLongProperty(BatteryManager.BATTERY_PROPERTY_CURRENT_NOW)
        val sampledAtNanos = System.nanoTime()
        val chargeCounter = batteryManager.getLongProperty(BatteryManager.BATTERY_PROPERTY_CHARGE_COUNTER)
        val isCharging = batteryManager.isCharging
        val sticky = stickyBatteryIntent()
        fun extra(name: String): Long = stickyExtra(sticky, name)
        return longArrayOf(
            BATTERY_SNAPSHOT_LAYOUT_VERSION,
            sampledAtNanos,
            currentMicroamps,
            chargeCounter,
            extra(BatteryManager.EXTRA_STATUS),
            extra(BatteryManager.EXTRA_PLUGGED),
            extra(BatteryManager.EXTRA_TEMPERATURE),
            extra(BatteryManager.EXTRA_LEVEL),
            extra(BatteryManager.EXTRA_SCALE),
            extra(BatteryManager.EXTRA_VOLTAGE),
            if (isCharging) 1L else 0L,
        )
    }

    /**
     * Лёгкое состояние батареи для журнала «чёрный ящик» (Rust: `android::battery_state_reader`, раскладка слотов —
     * `crates/android-shell/src/battery_state_wire.rs`, модуль `slot`). Только липкое `ACTION_BATTERY_CHANGED`:
     * без тока (`CURRENT_NOW`), счётчика заряда и `isCharging()` — это отдельные вызовы системы, нужные замеру тока.
     * Вызывается с собственного потока журнала, не с главного. Толкований нет: отсутствующий extra передаётся как
     * `Int.MIN_VALUE`.
     */
    fun readBatteryState(): LongArray {
        val sticky = stickyBatteryIntent()
        return longArrayOf(
            BATTERY_STATE_LAYOUT_VERSION,
            stickyExtra(sticky, BatteryManager.EXTRA_STATUS),
            stickyExtra(sticky, BatteryManager.EXTRA_PLUGGED),
            stickyExtra(sticky, BatteryManager.EXTRA_TEMPERATURE),
            stickyExtra(sticky, BatteryManager.EXTRA_LEVEL),
            stickyExtra(sticky, BatteryManager.EXTRA_SCALE),
        )
    }

    /**
     * Липкое намерение батареи: `receiver = null` только читает последнее состояние и ничего не регистрирует.
     * Флаг экспорта для системной рассылки (`ACTION_BATTERY_CHANGED`) не обязателен, но явный флаг не даёт lint гадать
     * и защищает от `SecurityException` на API 34+, если фильтр однажды перестанет быть системным.
     */
    private fun stickyBatteryIntent(): Intent? = activity.registerReceiver(
        null,
        IntentFilter(Intent.ACTION_BATTERY_CHANGED),
        Context.RECEIVER_NOT_EXPORTED,
    )

    /** Целый extra липкого намерения как `Long`; нет намерения или extra — `Int.MIN_VALUE` (маркер «нет значения»). */
    private fun stickyExtra(sticky: Intent?, name: String): Long =
        (sticky?.getIntExtra(name, Int.MIN_VALUE) ?: Int.MIN_VALUE).toLong()

    /** Ответ придёт в `MainActivity.onRequestPermissionsResult` → `ShellBridge`. */
    fun requestCameraPermission() = onMainThread(COMMAND_REQUEST_CAMERA_PERMISSION) {
        activity.requestPermissions(arrayOf(Manifest.permission.CAMERA), CAMERA_PERMISSION_REQUEST)
    }

    /** Запрос разрешения микрофона (только проба 06a, DN73). Ответ придёт в `MainActivity.onRequestPermissionsResult`. */
    fun requestAudioPermission() = onMainThread(COMMAND_REQUEST_AUDIO_PERMISSION) {
        activity.requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), AUDIO_PERMISSION_REQUEST)
    }

    fun openSystemGallery() = onMainThread(COMMAND_OPEN_SYSTEM_GALLERY) {
        val gallery = Intent.makeMainSelectorActivity(Intent.ACTION_MAIN, Intent.CATEGORY_APP_GALLERY)
        activity.startActivity(gallery.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    fun setKeepScreenOn(keep: Boolean) = onMainThread(COMMAND_KEEP_SCREEN_ON) {
        if (keep) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    /** Подсказка владельцу: тексты и вид готовит Rust, здесь только показ (см. [OperatorPromptView]). */
    fun showOperatorPrompt(headline: String, detail: String, kind: Int) =
        onMainThread(COMMAND_SHOW_OPERATOR_PROMPT) { promptView.show(headline, detail, kind) }

    fun clearOperatorPrompt() = onMainThread(COMMAND_CLEAR_OPERATOR_PROMPT) { promptView.clear() }

    /** Выполняет [action] на главном потоке; исключение уходит в Rust как отказ команды [command]. */
    private fun onMainThread(command: Int, action: () -> Unit) {
        activity.runOnUiThread {
            try {
                action()
            } catch (error: RuntimeException) {
                ShellBridge.nativePlatformCommandFailed(command, error.toString())
            }
        }
    }

    companion object {
        /** Коды команд — контракт с `crates/android-shell/src/command_codes.rs`. */
        const val COMMAND_REQUEST_CAMERA_PERMISSION = 1
        const val COMMAND_PLAY_HAPTIC = 2
        const val COMMAND_OPEN_SYSTEM_GALLERY = 3
        const val COMMAND_KEEP_SCREEN_ON = 4
        const val COMMAND_SHOW_OPERATOR_PROMPT = 5
        const val COMMAND_CLEAR_OPERATOR_PROMPT = 6
        const val COMMAND_PLAY_SHUTTER_SOUND = 7
        const val COMMAND_REQUEST_TEXT_INPUT = 8
        const val COMMAND_REQUEST_AUDIO_PERMISSION = 9
        const val COMMAND_PLAY_VIDEO_START_SOUND = 10
        const val COMMAND_PLAY_VIDEO_STOP_SOUND = 11
        const val COMMAND_START_VIDEO_FGS = 12
        const val COMMAND_STOP_VIDEO_FGS = 13
        const val COMMAND_REQUEST_SAF_TREE = 14
        const val COMMAND_RELEASE_SAF_GRANT = 15

        /** Версия раскладки `readBatterySnapshot` — контракт с `BATTERY_SNAPSHOT_LAYOUT_VERSION` в Rust. */
        const val BATTERY_SNAPSHOT_LAYOUT_VERSION = 1L

        /** Версия раскладки `readBatteryState` — контракт с `BATTERY_STATE_LAYOUT_VERSION` в Rust. */
        const val BATTERY_STATE_LAYOUT_VERSION = 1L

        /** requestCode запроса разрешения камеры (MainActivity маршрутизирует ответ по нему). */
        const val CAMERA_PERMISSION_REQUEST = 1001
        /** requestCode запроса разрешения микрофона для пробы 06a. */
        const val AUDIO_PERMISSION_REQUEST = 1002
        /** requestCode системного SAF-пикера папки / USB OTG. */
        const val SAF_TREE_PICKER_REQUEST = 1003

        /** `createWaveform(..., repeat = -1)`: волна играет один раз. */
        private const val NO_REPEAT = -1
    }
}
