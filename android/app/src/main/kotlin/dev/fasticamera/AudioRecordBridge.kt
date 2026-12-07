package dev.fasticamera

import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaRecorder
import android.os.SystemClock

/**
 * Мост захвата PCM через `AudioRecord` (`TIMEBASE_BOOTTIME`): используется для
 * «Вендорской» системы (`CAMCORDER`) и как резервный путь «Своей» системы при отказе `AAudio`.
 */
class AudioRecordBridge(private val context: Context) {
    private val audioManager: AudioManager = context.getSystemService(AudioManager::class.java)

    fun hasAudioPermission(): Boolean =
        context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    @SuppressLint("MissingPermission")
    fun open(
        presetCode: Int,
        sampleRate: Int,
        channels: Int,
        prefer24Bit: Boolean,
        deviceId: Int,
    ): AudioRecordSession {
        if (!hasAudioPermission()) {
            throw SecurityException("RECORD_AUDIO permission denied")
        }
        val channelMask = if (channels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
        val encodings = if (prefer24Bit) {
            intArrayOf(AudioFormat.ENCODING_PCM_24BIT_PACKED, AudioFormat.ENCODING_PCM_16BIT)
        } else {
            intArrayOf(AudioFormat.ENCODING_PCM_16BIT)
        }
        val preferredDev = if (deviceId > 0) {
            audioManager.getDevices(AudioManager.GET_DEVICES_INPUTS).firstOrNull { it.id == deviceId }
        } else {
            null
        }

        var lastError: Throwable? = null
        for (enc in encodings) {
            try {
                val minBuf = AudioRecord.getMinBufferSize(sampleRate, channelMask, enc)
                if (minBuf <= 0) continue
                val frameAlign = channels * if (enc == AudioFormat.ENCODING_PCM_24BIT_PACKED) 3 else 2
                var bufSize = maxOf(minBuf * 4, 32_768)
                val rem = bufSize % frameAlign
                if (rem != 0) bufSize += frameAlign - rem

                val rec = AudioRecord(presetCode, sampleRate, channelMask, enc, bufSize)
                if (rec.state != AudioRecord.STATE_INITIALIZED) {
                    rec.release()
                    continue
                }
                if (preferredDev != null) {
                    rec.setPreferredDevice(preferredDev)
                }
                rec.startRecording()
                return AudioRecordSession(rec, sampleRate, channels, enc, presetCode)
            } catch (err: Throwable) {
                lastError = err
            }
        }
        throw IllegalStateException("не удалось открыть AudioRecord(preset=$presetCode): ${lastError?.message}")
    }
}

class AudioRecordSession(
    private val record: AudioRecord,
    private val sampleRate: Int,
    private val channels: Int,
    private val encoding: Int,
    private val presetCode: Int,
) {
    private val bytesPerFrame = channels * if (encoding == AudioFormat.ENCODING_PCM_24BIT_PACKED) 3 else 2
    private val ts = AudioTimestamp()
    private var totalFramesRead = 0L
    private var lastAnchorFrame: Long? = null
    private var lastAnchorNs: Long? = null

    fun sampleRate(): Int = sampleRate
    fun channels(): Int = channels
    fun encodingCode(): Int = encoding
    fun presetCode(): Int = presetCode

    /**
     * Читает очередной чанк в переданный `outBytes` без выделения массивов и возвращает
     * `[bytesRead, chunkBoottimeNs, tsAvailableFlag (1/0)]`.
     */
    fun readChunk(outBytes: ByteArray): LongArray {
        val alignedLen = outBytes.size - (outBytes.size % bytesPerFrame)
        if (alignedLen <= 0) return longArrayOf(0L, SystemClock.elapsedRealtimeNanos(), 0L)
        val read = record.read(outBytes, 0, alignedLen)
        if (read <= 0) return longArrayOf(read.toLong(), SystemClock.elapsedRealtimeNanos(), 0L)

        val chunkStartFrame = totalFramesRead
        totalFramesRead += read / bytesPerFrame

        val status = record.getTimestamp(ts, AudioTimestamp.TIMEBASE_BOOTTIME)
        val (boottimeNs, tsOk) = if (status == AudioRecord.SUCCESS && ts.nanoTime > 0) {
            lastAnchorFrame = ts.framePosition
            lastAnchorNs = ts.nanoTime
            val computed = ts.nanoTime + (chunkStartFrame - ts.framePosition) * 1_000_000_000L / sampleRate
            computed to 1L
        } else {
            val af = lastAnchorFrame
            val an = lastAnchorNs
            val fallbackNs = if (af != null && an != null) {
                an + (chunkStartFrame - af) * 1_000_000_000L / sampleRate
            } else {
                SystemClock.elapsedRealtimeNanos()
            }
            fallbackNs to 0L
        }
        return longArrayOf(read.toLong(), boottimeNs, tsOk)
    }

    fun close() {
        try {
            record.stop()
        } catch (_: Throwable) {}
        try {
            record.release()
        } catch (_: Throwable) {}
    }
}
