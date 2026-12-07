package dev.fasticamera

import android.content.Context
import android.media.AudioManager
import android.media.MediaActionSound

/**
 * Звук затвора и звуки начала/окончания записи видео (`MediaActionSound`).
 *
 * Для видеосигналов проверяет системный беззвучный режим (`AudioManager.ringerMode == RINGER_MODE_NORMAL`),
 * чтобы не издавать звук в беззвучном режиме и не мешать записи (`VD19`).
 */
class StillShutterSound(context: Context) {
    private val sound = MediaActionSound()
    private val audioManager: AudioManager? = context.getSystemService(AudioManager::class.java)

    init {
        // Асинхронная предзагрузка звуков затвора и записи видео.
        sound.load(MediaActionSound.SHUTTER_CLICK)
        sound.load(MediaActionSound.START_VIDEO_RECORDING)
        sound.load(MediaActionSound.STOP_VIDEO_RECORDING)
    }

    fun play() = sound.play(MediaActionSound.SHUTTER_CLICK)

    fun playVideoStart() {
        if (isNormalRinger()) {
            sound.play(MediaActionSound.START_VIDEO_RECORDING)
        }
    }

    fun playVideoStop() {
        if (isNormalRinger()) {
            sound.play(MediaActionSound.STOP_VIDEO_RECORDING)
        }
    }

    private fun isNormalRinger(): Boolean =
        audioManager?.ringerMode == AudioManager.RINGER_MODE_NORMAL

    /** Отпускает звуковые ресурсы (Activity уничтожается). */
    fun release() = sound.release()
}
