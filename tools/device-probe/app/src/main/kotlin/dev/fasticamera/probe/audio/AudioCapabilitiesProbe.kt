package dev.fasticamera.probe.audio

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaRecorder
import dev.fasticamera.probe.NativeBridge
import dev.fasticamera.probe.NativeJson
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.abs
import kotlin.math.log10
import kotlin.math.sqrt

/**
 * Проба подсистемы звука: инвентаризация микрофонов/устройств, проверка форматов PCM
 * (16/24-bit/float) и пресетов (`CAMCORDER` vs `UNPROCESSED`) в `AudioRecord` и `AAudio`,
 * а также проверка сохранения воспроизведения системной музыки (A2DP) во время захвата.
 */
object AudioCapabilitiesProbe {
    const val AAUDIO_FORMAT_PCM_I16 = 1
    const val AAUDIO_FORMAT_PCM_FLOAT = 2
    const val AAUDIO_FORMAT_PCM_I24_PACKED = 3

    const val AAUDIO_PRESET_CAMCORDER = 5
    const val AAUDIO_PRESET_UNPROCESSED = 9

    const val AAUDIO_PERF_NONE = 10
    const val AAUDIO_PERF_LOW_LATENCY = 12

    fun collectCaps(context: Context): JSONObject {
        val am = checkNotNull(context.getSystemService(AudioManager::class.java)) { "нет AudioManager" }
        val microphones = JSONArray()
        for (mic in am.microphones) {
            microphones.put(
                JSONObject()
                    .put("id", mic.id)
                    .put("description", mic.description)
                    .put("type", mic.type)
                    .put("address", mic.address)
                    .put("location", mic.location)
                    .put("directionality", mic.directionality)
                    .put("group", mic.group)
                    .put("index_in_group", mic.indexInTheGroup)
                    .put("sensitivity", if (mic.sensitivity.isFinite()) mic.sensitivity else JSONObject.NULL)
                    .put("max_spl", if (mic.maxSpl.isFinite()) mic.maxSpl else JSONObject.NULL)
                    .put("min_spl", if (mic.minSpl.isFinite()) mic.minSpl else JSONObject.NULL)
                    .put("channel_mapping", JSONArray(mic.channelMapping.map { "${it.first}:${it.second}" })),
            )
        }

        val audioRecordTests = JSONArray().apply {
            put(probeAudioRecord(MediaRecorder.AudioSource.CAMCORDER, 48_000, 1, AudioFormat.ENCODING_PCM_16BIT, 400))
            put(probeAudioRecord(MediaRecorder.AudioSource.UNPROCESSED, 48_000, 1, AudioFormat.ENCODING_PCM_16BIT, 400))
            put(probeAudioRecord(MediaRecorder.AudioSource.UNPROCESSED, 48_000, 2, AudioFormat.ENCODING_PCM_16BIT, 400))
            put(probeAudioRecord(MediaRecorder.AudioSource.UNPROCESSED, 48_000, 1, AudioFormat.ENCODING_PCM_24BIT_PACKED, 400))
            put(probeAudioRecord(MediaRecorder.AudioSource.UNPROCESSED, 48_000, 2, AudioFormat.ENCODING_PCM_24BIT_PACKED, 400))
            put(probeAudioRecord(MediaRecorder.AudioSource.UNPROCESSED, 48_000, 2, AudioFormat.ENCODING_PCM_FLOAT, 400))
        }

        val aaudioTests = JSONArray().apply {
            put(NativeJson.call { NativeBridge.aaudioProbe(48_000, 1, AAUDIO_FORMAT_PCM_I16, AAUDIO_PRESET_UNPROCESSED, AAUDIO_PERF_LOW_LATENCY, 0, 400, "") })
            put(NativeJson.call { NativeBridge.aaudioProbe(48_000, 2, AAUDIO_FORMAT_PCM_I16, AAUDIO_PRESET_UNPROCESSED, AAUDIO_PERF_LOW_LATENCY, 0, 400, "") })
            put(NativeJson.call { NativeBridge.aaudioProbe(48_000, 2, AAUDIO_FORMAT_PCM_I16, AAUDIO_PRESET_UNPROCESSED, AAUDIO_PERF_NONE, 0, 400, "") })
            put(NativeJson.call { NativeBridge.aaudioProbe(48_000, 2, AAUDIO_FORMAT_PCM_I16, AAUDIO_PRESET_CAMCORDER, AAUDIO_PERF_LOW_LATENCY, 0, 400, "") })
            put(NativeJson.call { NativeBridge.aaudioProbe(48_000, 2, AAUDIO_FORMAT_PCM_I24_PACKED, AAUDIO_PRESET_UNPROCESSED, AAUDIO_PERF_NONE, 0, 400, "") })
            put(NativeJson.call { NativeBridge.aaudioProbe(48_000, 2, AAUDIO_FORMAT_PCM_FLOAT, AAUDIO_PRESET_UNPROCESSED, AAUDIO_PERF_NONE, 0, 400, "") })
        }

        return JSONObject()
            .put("property_output_sample_rate", am.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE))
            .put("property_output_frames_per_buffer", am.getProperty(AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER))
            .put("property_support_mic_near_ultrasound", am.getProperty(AudioManager.PROPERTY_SUPPORT_MIC_NEAR_ULTRASOUND))
            .put("property_support_audio_source_unprocessed", am.getProperty(AudioManager.PROPERTY_SUPPORT_AUDIO_SOURCE_UNPROCESSED))
            .put("microphones", microphones)
            .put("input_devices", devicesJson(am.getDevices(AudioManager.GET_DEVICES_INPUTS)))
            .put("output_devices", devicesJson(am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)))
            .put("audio_record_tests", audioRecordTests)
            .put("aaudio_tests", aaudioTests)
    }

    /** Проверяет, глушится ли музыка в наушниках (A2DP) при старте захвата звука без AudioFocus. */
    fun probeA2dpMusicCoexistence(context: Context, windowMs: Int): JSONObject {
        val am = checkNotNull(context.getSystemService(AudioManager::class.java)) { "нет AudioManager" }
        val before = snapshotAudioState(am)
        val duringAudioRecordUnprocessed = probeAudioRecordWithMidSnapshot(
            am,
            MediaRecorder.AudioSource.UNPROCESSED,
            48_000,
            2,
            AudioFormat.ENCODING_PCM_16BIT,
            windowMs,
        )
        val duringAudioRecordCamcorder = probeAudioRecordWithMidSnapshot(
            am,
            MediaRecorder.AudioSource.CAMCORDER,
            48_000,
            2,
            AudioFormat.ENCODING_PCM_16BIT,
            windowMs,
        )
        var midAaudioState: JSONObject? = null
        val t = Thread {
            Thread.sleep((windowMs / 2).toLong())
            midAaudioState = snapshotAudioState(am)
        }
        t.start()
        val aaudioResult = NativeJson.call {
            NativeBridge.aaudioProbe(48_000, 2, AAUDIO_FORMAT_PCM_I16, AAUDIO_PRESET_UNPROCESSED, AAUDIO_PERF_LOW_LATENCY, 0, windowMs, "")
        }
        t.join()
        val after = snapshotAudioState(am)
        return JSONObject()
            .put("before", before)
            .put("during_audiorecord_unprocessed", duringAudioRecordUnprocessed)
            .put("during_audiorecord_camcorder", duringAudioRecordCamcorder)
            .put(
                "during_aaudio_unprocessed",
                JSONObject().put("aaudio", aaudioResult).put("audio_state_mid", midAaudioState ?: JSONObject.NULL),
            )
            .put("after", after)
    }

    private fun probeAudioRecordWithMidSnapshot(
        am: AudioManager,
        source: Int,
        sampleRate: Int,
        channels: Int,
        encoding: Int,
        durationMs: Int,
    ): JSONObject {
        var midState: JSONObject? = null
        val snapshotThread = Thread {
            Thread.sleep((durationMs / 2).toLong())
            midState = snapshotAudioState(am)
        }
        snapshotThread.start()
        val result = probeAudioRecord(source, sampleRate, channels, encoding, durationMs)
        snapshotThread.join()
        return result.put("audio_state_mid", midState ?: JSONObject.NULL)
    }

    fun snapshotAudioState(am: AudioManager): JSONObject {
        val playbacks = JSONArray()
        for (cfg in am.activePlaybackConfigurations) {
            playbacks.put(cfg.audioAttributes.toString())
        }
        val recordings = JSONArray()
        for (cfg in am.activeRecordingConfigurations) {
            recordings.put(
                JSONObject()
                    .put("source", cfg.clientAudioSource)
                    .put("device_type", cfg.audioDevice?.type ?: JSONObject.NULL),
            )
        }
        return JSONObject()
            .put("is_music_active", am.isMusicActive)
            .put("mode", am.mode)
            .put("is_bluetooth_sco_on", @Suppress("DEPRECATION") am.isBluetoothScoOn)
            .put("is_speakerphone_on", @Suppress("DEPRECATION") am.isSpeakerphoneOn)
            .put("active_playbacks", playbacks)
            .put("active_recordings", recordings)
            .put("output_devices", devicesJson(am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)))
    }

    @SuppressLint("MissingPermission")
    fun probeAudioRecord(
        source: Int,
        sampleRate: Int,
        channels: Int,
        encoding: Int,
        durationMs: Int,
        dumpPcmFile: File? = null,
    ): JSONObject {
        val channelMask = if (channels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
        val minBuf = AudioRecord.getMinBufferSize(sampleRate, channelMask, encoding)
        if (minBuf <= 0) {
            return JSONObject().put("ok", false).put("source", source).put("encoding", encoding)
                .put("error", "getMinBufferSize=$minBuf")
        }
        val bufSize = maxOf(minBuf * 4, 32_768)
        val record = try {
            AudioRecord.Builder()
                .setAudioSource(source)
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setSampleRate(sampleRate)
                        .setChannelMask(channelMask)
                        .setEncoding(encoding)
                        .build(),
                )
                .setBufferSizeInBytes(bufSize)
                .build()
        } catch (err: Exception) {
            return JSONObject().put("ok", false).put("source", source).put("encoding", encoding)
                .put("error", "${err.javaClass.simpleName}: ${err.message}")
        }
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            record.release()
            return JSONObject().put("ok", false).put("source", source).put("encoding", encoding)
                .put("error", "STATE_UNINITIALIZED")
        }

        val bytesPerSample = when (encoding) {
            AudioFormat.ENCODING_PCM_16BIT -> 2
            AudioFormat.ENCODING_PCM_24BIT_PACKED -> 3
            AudioFormat.ENCODING_PCM_FLOAT -> 4
            else -> 2
        }
        val frameBytes = bytesPerSample * channels
        val readBuf = ByteArray(maxOf(minBuf, 4096))
        val ts = AudioTimestamp()
        var tsOk = 0L
        var tsErr = 0L
        var framesRead = 0L
        var firstPos: Long? = null
        var firstTimeNs: Long? = null
        var firstAnchorNs: Long? = null
        var lastAnchorNs: Long? = null
        var peakAbs = 0.0
        var sumSq = 0.0
        var sampleCount = 0L
        val pcmOut = dumpPcmFile?.let { f ->
            f.parentFile?.mkdirs()
            BufferedOutputStream(FileOutputStream(f))
        }
        val startedMs = System.currentTimeMillis()
        try {
            record.startRecording()
            while (System.currentTimeMillis() - startedMs < durationMs) {
                val n = record.read(readBuf, 0, readBuf.size)
                if (n < 0) {
                    return JSONObject().put("ok", false).put("error", "read=$n")
                }
                if (n == 0) continue
                pcmOut?.write(readBuf, 0, n)
                framesRead += n / frameBytes
                val bb = ByteBuffer.wrap(readBuf, 0, n).order(ByteOrder.LITTLE_ENDIAN)
                when (encoding) {
                    AudioFormat.ENCODING_PCM_16BIT -> while (bb.remaining() >= 2) {
                        val s = bb.short / 32768.0
                        peakAbs = maxOf(peakAbs, abs(s))
                        sumSq += s * s
                        sampleCount++
                    }
                    AudioFormat.ENCODING_PCM_24BIT_PACKED -> while (bb.remaining() >= 3) {
                        val b0 = bb.get().toInt() and 0xFF
                        val b1 = bb.get().toInt() and 0xFF
                        val b2 = bb.get().toInt()
                        val v = (b2 shl 16) or (b1 shl 8) or b0
                        val s = v / 8_388_608.0
                        peakAbs = maxOf(peakAbs, abs(s))
                        sumSq += s * s
                        sampleCount++
                    }
                    AudioFormat.ENCODING_PCM_FLOAT -> while (bb.remaining() >= 4) {
                        val s = bb.float.toDouble()
                        if (s.isFinite()) {
                            peakAbs = maxOf(peakAbs, abs(s))
                            sumSq += s * s
                            sampleCount++
                        }
                    }
                }
                if (record.getTimestamp(ts, AudioTimestamp.TIMEBASE_BOOTTIME) == AudioRecord.SUCCESS) {
                    tsOk++
                    val anchor = ts.nanoTime - (ts.framePosition * 1_000_000_000L) / sampleRate
                    if (firstAnchorNs == null) {
                        firstPos = ts.framePosition
                        firstTimeNs = ts.nanoTime
                        firstAnchorNs = anchor
                    }
                    lastAnchorNs = anchor
                } else {
                    tsErr++
                }
            }
        } finally {
            runCatching { record.stop() }
            runCatching { record.release() }
            runCatching { pcmOut?.close() }
        }
        val peakDbfs = if (peakAbs > 0.0) 20.0 * log10(peakAbs) else null
        val rmsDbfs = if (sampleCount > 0 && sumSq > 0.0) 20.0 * log10(sqrt(sumSq / sampleCount)) else null
        return JSONObject()
            .put("ok", framesRead > 0)
            .put("source", source)
            .put("sample_rate", record.sampleRate)
            .put("channels", record.channelCount)
            .put("encoding", record.audioFormat)
            .put("frames_read", framesRead)
            .put("ts_ok", tsOk)
            .put("ts_err", tsErr)
            .put("first_ts_frame_pos", firstPos ?: JSONObject.NULL)
            .put("first_ts_boottime_ns", firstTimeNs ?: JSONObject.NULL)
            .put("first_frame_boottime_ns", firstAnchorNs ?: JSONObject.NULL)
            .put("last_anchor_boottime_ns", lastAnchorNs ?: JSONObject.NULL)
            .put("anchor_drift_ns", if (firstAnchorNs != null && lastAnchorNs != null) lastAnchorNs - firstAnchorNs else JSONObject.NULL)
            .put("peak_dbfs", peakDbfs ?: JSONObject.NULL)
            .put("rms_dbfs", rmsDbfs ?: JSONObject.NULL)
            .put("routed_device", record.routedDevice?.let { "${it.type}:${it.productName}:${it.id}" } ?: JSONObject.NULL)
    }

    private fun devicesJson(devices: Array<AudioDeviceInfo>): JSONArray = JSONArray().apply {
        for (dev in devices) {
            put(
                JSONObject()
                    .put("id", dev.id)
                    .put("type", dev.type)
                    .put("product_name", dev.productName.toString())
                    .put("address", dev.address)
                    .put("is_source", dev.isSource)
                    .put("is_sink", dev.isSink)
                    .put("sample_rates", JSONArray(dev.sampleRates.toList()))
                    .put("channel_counts", JSONArray(dev.channelCounts.toList()))
                    .put("encodings", JSONArray(dev.encodings.toList())),
            )
        }
    }
}
