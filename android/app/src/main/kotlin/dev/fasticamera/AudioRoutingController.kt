package dev.fasticamera

import android.content.Context
import android.media.AudioDeviceInfo
import android.media.AudioManager
import org.json.JSONObject

/**
 * Выбор микрофона (`setPreferredDevice` / `deviceId`) и защита системной музыки (`VD13`, `A1`, `A3`).
 *
 * Инвариант `VD13`: никогда не запрашивает `AudioFocus` и не трогает голосовой профиль
 * Bluetooth SCO/HFP при выборе `Auto`, `BuiltIn` или `UsbC`, чтобы музыка в A2DP-наушниках
 * играла непрерывно.
 */
class AudioRoutingController(context: Context) {
    private val audioManager: AudioManager =
        context.getSystemService(AudioManager::class.java)

    @Volatile
    private var btRouteActivated = false

    fun resolveRouteJson(requestedSourceCode: Int): String {
        val inputs = audioManager.getDevices(AudioManager.GET_DEVICES_INPUTS)
        val builtIn = inputs.firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_MIC }
        val usb = inputs.firstOrNull {
            it.type == AudioDeviceInfo.TYPE_USB_HEADSET || it.type == AudioDeviceInfo.TYPE_USB_DEVICE
        }
        val bluetooth = inputs.firstOrNull {
            it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO || it.type == AudioDeviceInfo.TYPE_BLE_HEADSET
        }

        var actualSource = requestedSourceCode
        var chosen: AudioDeviceInfo? = null
        var fellBackToBuiltIn = false
        var bluetoothHfpWarning = false

        when (requestedSourceCode) {
            SOURCE_AUTO -> {
                // Автовыбор ОС (`deviceId = 0`): без вмешательства в SCO и без фокуса.
                actualSource = SOURCE_AUTO
                chosen = null
            }
            SOURCE_BUILTIN -> {
                actualSource = SOURCE_BUILTIN
                chosen = builtIn
            }
            SOURCE_USBC -> {
                if (usb != null) {
                    actualSource = SOURCE_USBC
                    chosen = usb
                } else {
                    // Решение A1: выбранный USB-C микрофон отключён — переходим на встроенные.
                    actualSource = SOURCE_BUILTIN
                    chosen = builtIn
                    fellBackToBuiltIn = true
                }
            }
            SOURCE_BLUETOOTH -> {
                if (bluetooth != null && activateBluetoothCommunication(bluetooth)) {
                    actualSource = SOURCE_BLUETOOTH
                    chosen = bluetooth
                    bluetoothHfpWarning = true
                } else {
                    // Решение A1: гарнитура недоступна — возвращаемся на встроенные, без HFP-предупреждения.
                    actualSource = SOURCE_BUILTIN
                    chosen = builtIn
                    fellBackToBuiltIn = true
                }
            }
            else -> {
                actualSource = SOURCE_AUTO
            }
        }

        val deviceId = chosen?.id ?: 0
        val deviceName = chosen?.productName?.toString()?.takeIf { it.isNotBlank() }

        return JSONObject()
            .put("requested_source", requestedSourceCode)
            .put("actual_source", actualSource)
            .put("device_id", deviceId)
            .put("device_name", deviceName ?: JSONObject.NULL)
            .put("fell_back_to_built_in", fellBackToBuiltIn)
            .put("bluetooth_hfp_warning", bluetoothHfpWarning)
            .put("coexistence", buildCoexistenceJson())
            .toString()
    }

    fun releaseBluetoothRouteIfActive() {
        if (btRouteActivated) {
            btRouteActivated = false
            try {
                audioManager.clearCommunicationDevice()
            } catch (_: Throwable) {}
        }
    }

    fun queryCoexistenceJson(): String = buildCoexistenceJson().toString()

    private fun activateBluetoothCommunication(inputDevice: AudioDeviceInfo): Boolean {
        val commDevices = audioManager.availableCommunicationDevices
        val commMatch = commDevices.firstOrNull { it.id == inputDevice.id }
            ?: commDevices.firstOrNull {
                it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO || it.type == AudioDeviceInfo.TYPE_BLE_HEADSET
            }
            ?: return false
        return try {
            val ok = audioManager.setCommunicationDevice(commMatch)
            btRouteActivated = ok
            ok
        } catch (_: Throwable) {
            false
        }
    }

    private fun buildCoexistenceJson(): JSONObject {
        val commType = audioManager.communicationDevice?.type
        val scoActive = commType == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
            commType == AudioDeviceInfo.TYPE_BLE_HEADSET
        return JSONObject()
            .put("a2dp_music_active", audioManager.isMusicActive)
            .put("bluetooth_sco_on", scoActive)
            .put("audio_mode", audioManager.mode)
    }

    companion object {
        const val SOURCE_AUTO = 0
        const val SOURCE_BUILTIN = 1
        const val SOURCE_USBC = 2
        const val SOURCE_BLUETOOTH = 3
    }
}
