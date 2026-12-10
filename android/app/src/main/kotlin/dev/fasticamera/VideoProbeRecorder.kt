package dev.fasticamera

import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import android.media.MediaRecorder
import android.os.Process
import android.os.StatFs
import android.os.SystemClock
import android.view.Surface
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * Платформенный прибор замера для сессии 06a (`android-shell::android::video_probe_recorder`).
 *
 * Создаёт аппаратный видеокодер (`MediaCodec` с `createInputSurface()`), при включённом звуке —
 * `AudioRecord` (`TIMEBASE_BOOTTIME`) + AAC-кодер, и собирает дорожки в MP4 через `MediaMuxer`.
 * Никакой бизнес-логики пробы здесь нет: только обёртка над API Android.
 */
class VideoProbeRecorder(private val context: Context) {

    fun hasAudioPermission(): Boolean =
        context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    fun open(
        outputPath: String,
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        orientationHintDegrees: Int,
        codecName: String,
        tenBitHlg: Boolean,
        audioEnabled: Boolean,
        audioSampleRate: Int,
        audioChannels: Int,
        audioBitrateBps: Int,
        operatingRateFps: Int,
    ): VideoProbeSession {
        val outFile = File(outputPath)
        outFile.parentFile?.mkdirs()
        val parentDir = outFile.parentFile ?: throw IllegalArgumentException("нет родительского каталога: $outputPath")
        val availableBytes = StatFs(parentDir.absolutePath).availableBytes
        if (availableBytes < MIN_FREE_SPACE_BYTES) {
            throw StorageFullException("мало свободного места: ${availableBytes / (1024 * 1024)} МиБ")
        }
        if (audioEnabled && !hasAudioPermission()) {
            throw AudioPermissionMissingException("нет разрешения RECORD_AUDIO")
        }

        var videoCodec: MediaCodec? = null
        var audioCodec: MediaCodec? = null
        var audioRecord: AudioRecord? = null
        var muxer: MediaMuxer? = null
        var surface: Surface? = null
        try {
            val vCodec = MediaCodec.createByCodecName(codecName)
            videoCodec = vCodec
            val vFormat = buildVideoFormat(width, height, fps, bitrateBps, iFrameIntervalS, tenBitHlg, operatingRateFps)
            vCodec.configure(vFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val inputSurface = vCodec.createInputSurface()
            surface = inputSurface
            vCodec.start()

            if (audioEnabled) {
                val channelMask = if (audioChannels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
                val minBuf = AudioRecord.getMinBufferSize(audioSampleRate, channelMask, AudioFormat.ENCODING_PCM_16BIT)
                if (minBuf <= 0) {
                    throw AudioInitException("AudioRecord.getMinBufferSize вернул $minBuf")
                }
                val recordBufSize = maxOf(minBuf * 4, MIN_AUDIO_BUFFER_BYTES)
                @SuppressLint("MissingPermission")
                val rec = AudioRecord(
                    MediaRecorder.AudioSource.CAMCORDER,
                    audioSampleRate,
                    channelMask,
                    AudioFormat.ENCODING_PCM_16BIT,
                    recordBufSize,
                )
                if (rec.state != AudioRecord.STATE_INITIALIZED) {
                    rec.release()
                    throw AudioInitException("AudioRecord не инициализирован (state=${rec.state})")
                }
                audioRecord = rec

                val aCodec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
                audioCodec = aCodec
                val aFormat = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, audioSampleRate, audioChannels).apply {
                    setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
                    setInteger(MediaFormat.KEY_BIT_RATE, audioBitrateBps)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, recordBufSize)
                }
                aCodec.configure(aFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                aCodec.start()
                rec.startRecording()
            }

            val m = MediaMuxer(outFile.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
            m.setOrientationHint(orientationHintDegrees)
            muxer = m

            return VideoProbeSession(
                outputFile = outFile,
                videoCodec = vCodec,
                inputSurface = inputSurface,
                audioRecord = audioRecord,
                audioCodec = audioCodec,
                audioSampleRate = audioSampleRate,
                audioChannels = audioChannels,
                muxer = m,
            )
        } catch (error: Throwable) {
            closeSuppressingInto(error) { audioRecord?.stop(); audioRecord?.release() }
            closeSuppressingInto(error) { audioCodec?.stop(); audioCodec?.release() }
            closeSuppressingInto(error) { videoCodec?.stop(); videoCodec?.release() }
            closeSuppressingInto(error) { surface?.release() }
            closeSuppressingInto(error) { muxer?.release() }
            outFile.delete()
            throw error
        }
    }

    private fun buildVideoFormat(
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        tenBitHlg: Boolean,
        operatingRateFps: Int,
    ): MediaFormat = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_HEVC, width, height).apply {
        setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
        setInteger(MediaFormat.KEY_BIT_RATE, bitrateBps)
        setInteger(MediaFormat.KEY_FRAME_RATE, fps)
        // Задаём целевую частоту работы и realtime-приоритет, чтобы аппаратный кодек сразу
        // поднимал частоты с первого кадра без просадки на стартовом разгоне DVFS. Рабочая частота — отдельное число
        // от частоты файла: запас задаёт запуск (по умолчанию равна `fps`).
        setInteger(MediaFormat.KEY_OPERATING_RATE, operatingRateFps)
        setInteger(MediaFormat.KEY_PRIORITY, 0)
        setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameIntervalS)
        if (tenBitHlg) {
            setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
            setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
            setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_HLG)
            setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            setFeatureEnabled(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing, true)
        } else {
            setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
            setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
            setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
            setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
        }
    }

    class StorageFullException(message: String) : RuntimeException(message)
    class AudioInitException(message: String) : RuntimeException(message)
    class AudioPermissionMissingException(message: String) : RuntimeException(message)

    companion object {
        private const val MIN_FREE_SPACE_BYTES = 64L * 1024L * 1024L
        private const val MIN_AUDIO_BUFFER_BYTES = 32_768
    }
}

private data class BufferedSample(
    val isVideo: Boolean,
    val rawPtsUs: Long,
    val flags: Int,
    val bytes: ByteArray,
)

/**
 * Активная сессия записи пробы 06a.
 */
class VideoProbeSession internal constructor(
    private val outputFile: File,
    private val videoCodec: MediaCodec,
    private val inputSurface: Surface,
    private val audioRecord: AudioRecord?,
    private val audioCodec: MediaCodec?,
    private val audioSampleRate: Int,
    private val audioChannels: Int,
    private val muxer: MediaMuxer,
) {
    private val audioEnabled = audioRecord != null && audioCodec != null
    private val stopRequested = AtomicBoolean(false)
    private val aborted = AtomicBoolean(false)
    private val runtimeFailure = AtomicReference<String?>(null)

    private val muxerLock = Object()
    private var videoTrackIndex = -1
    private var audioTrackIndex = -1
    private var muxerStarted = false
    private var originBoottimeUs: Long? = null
    private val pendingSamples = ArrayList<BufferedSample>()

    private var encodedVideoFrames = 0L
    private var encodedVideoBytes = 0L
    private var videoKeyFrames = 0L
    private var videoFirstPtsUs: Long? = null
    private var videoLastPtsUs: Long? = null
    private val videoRawPtsUs = ArrayList<Long>(2048)
    private var reachedVideoEos = false

    private var encodedAudioFrames = 0L
    private var encodedAudioBytes = 0L
    private var audioFirstPtsUs: Long? = null
    private var audioLastPtsUs: Long? = null
    private var audioTimestampsAvailable = 0L
    private var audioTimestampsUnavailable = 0L

    private val videoThread = Thread(::runVideoDrain, "fasticamera-vprobe-video").apply { start() }
    private val audioInThread = if (audioEnabled) {
        Thread(::runAudioCapture, "fasticamera-vprobe-audio-in").apply { start() }
    } else null
    private val audioOutThread = if (audioEnabled) {
        Thread(::runAudioDrain, "fasticamera-vprobe-audio-out").apply { start() }
    } else null

    fun inputSurface(): Surface = inputSurface

    /** Возвращает `null`, если всё работает, или строку вида `"<KIND>:<сообщение>"`. */
    fun pollFailure(): String? = runtimeFailure.get()

    fun finish(timeoutMillis: Long): String {
        stopRequested.set(true)
        try {
            videoCodec.signalEndOfInputStream()
        } catch (error: Throwable) {
            recordFailure("ENCODER_FAILED_MID_STREAM", error)
        }
        val deadlineMs = SystemClock.uptimeMillis() + timeoutMillis
        joinWithin(audioInThread, deadlineMs)
        joinWithin(audioOutThread, deadlineMs)
        joinWithin(videoThread, deadlineMs)
        releaseResources(stopMuxer = true)

        val failure = runtimeFailure.get()
        if (failure != null) {
            throw IllegalStateException(failure)
        }
        return statsJson()
    }

    fun abort() {
        aborted.set(true)
        stopRequested.set(true)
        videoThread.interrupt()
        audioInThread?.interrupt()
        audioOutThread?.interrupt()
        val deadlineMs = SystemClock.uptimeMillis() + 500L
        joinWithin(audioInThread, deadlineMs)
        joinWithin(audioOutThread, deadlineMs)
        joinWithin(videoThread, deadlineMs)
        releaseResources(stopMuxer = false)
        outputFile.delete()
    }

    private fun joinWithin(thread: Thread?, deadlineMs: Long) {
        if (thread == null) return
        val remaining = (deadlineMs - SystemClock.uptimeMillis()).coerceAtLeast(1L)
        try {
            thread.join(remaining)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    private fun runVideoDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_VIDEO)
        val info = MediaCodec.BufferInfo()
        try {
            while (!aborted.get()) {
                val idx = videoCodec.dequeueOutputBuffer(info, DEQUEUE_TIMEOUT_US)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    synchronized(muxerLock) {
                        videoTrackIndex = muxer.addTrack(videoCodec.outputFormat)
                        tryStartMuxerLocked()
                    }
                    continue
                }
                if (idx < 0) {
                    if (stopRequested.get() && reachedVideoEos) break
                    continue
                }
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                if (!isConfig && info.size > 0) {
                    val buf = videoCodec.getOutputBuffer(idx)
                    if (buf != null) {
                        handleEncodedSample(isVideo = true, buf = buf, info = info)
                    }
                }
                videoCodec.releaseOutputBuffer(idx, false)
                if (isEos) {
                    reachedVideoEos = true
                    break
                }
            }
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure(classifyError(error), error)
        }
    }

    private fun runAudioCapture() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val rec = audioRecord ?: return
        val codec = audioCodec ?: return
        val bytesPerFrame = 2 * audioChannels
        val chunkBytes = 1024 * bytesPerFrame
        val pcm = ByteArray(chunkBytes)
        val ts = AudioTimestamp()
        var totalFramesRead = 0L
        var lastAnchorFrame: Long? = null
        var lastAnchorNs: Long? = null
        try {
            while (!stopRequested.get() && !aborted.get()) {
                val read = rec.read(pcm, 0, pcm.size)
                if (read <= 0) continue
                val chunkStartFrame = totalFramesRead
                totalFramesRead += read / bytesPerFrame
                val tsStatus = rec.getTimestamp(ts, AudioTimestamp.TIMEBASE_BOOTTIME)
                val chunkBoottimeNs = if (tsStatus == AudioRecord.SUCCESS && ts.nanoTime > 0) {
                    lastAnchorFrame = ts.framePosition
                    lastAnchorNs = ts.nanoTime
                    synchronized(muxerLock) { audioTimestampsAvailable += 1 }
                    ts.nanoTime + (chunkStartFrame - ts.framePosition) * 1_000_000_000L / audioSampleRate
                } else {
                    synchronized(muxerLock) { audioTimestampsUnavailable += 1 }
                    val af = lastAnchorFrame
                    val an = lastAnchorNs
                    if (af != null && an != null) {
                        an + (chunkStartFrame - af) * 1_000_000_000L / audioSampleRate
                    } else {
                        SystemClock.elapsedRealtimeNanos()
                    }
                }
                val inIdx = codec.dequeueInputBuffer(DEQUEUE_TIMEOUT_US)
                if (inIdx >= 0) {
                    val inBuf = codec.getInputBuffer(inIdx)
                    if (inBuf != null) {
                        inBuf.clear()
                        inBuf.put(pcm, 0, read)
                        codec.queueInputBuffer(inIdx, 0, read, chunkBoottimeNs / 1_000L, 0)
                    }
                }
            }
            val eosIdx = codec.dequeueInputBuffer(50_000L)
            if (eosIdx >= 0) {
                codec.queueInputBuffer(eosIdx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            }
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure(classifyError(error), error)
        }
    }

    private fun runAudioDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val codec = audioCodec ?: return
        val info = MediaCodec.BufferInfo()
        try {
            while (!aborted.get()) {
                val idx = codec.dequeueOutputBuffer(info, DEQUEUE_TIMEOUT_US)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    synchronized(muxerLock) {
                        audioTrackIndex = muxer.addTrack(codec.outputFormat)
                        tryStartMuxerLocked()
                    }
                    continue
                }
                if (idx < 0) continue
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                if (!isConfig && info.size > 0) {
                    val buf = codec.getOutputBuffer(idx)
                    if (buf != null) {
                        handleEncodedSample(isVideo = false, buf = buf, info = info)
                    }
                }
                codec.releaseOutputBuffer(idx, false)
                if (isEos) break
            }
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure(classifyError(error), error)
        }
    }

    private fun handleEncodedSample(isVideo: Boolean, buf: ByteBuffer, info: MediaCodec.BufferInfo) {
        buf.position(info.offset)
        buf.limit(info.offset + info.size)
        synchronized(muxerLock) {
            if (isVideo && originBoottimeUs == null) {
                originBoottimeUs = info.presentationTimeUs
            }
            if (!muxerStarted || originBoottimeUs == null) {
                val copy = ByteArray(info.size)
                buf.get(copy)
                pendingSamples.add(BufferedSample(isVideo, info.presentationTimeUs, info.flags, copy))
                tryStartMuxerLocked()
                return
            }
            writeSampleLocked(isVideo, info.presentationTimeUs, info.flags, buf, info.size)
        }
    }

    private fun tryStartMuxerLocked() {
        if (muxerStarted) return
        val ready = videoTrackIndex >= 0 && (!audioEnabled || audioTrackIndex >= 0) && originBoottimeUs != null
        if (!ready) return
        muxer.start()
        muxerStarted = true
        for (sample in pendingSamples) {
            val wrapped = ByteBuffer.wrap(sample.bytes)
            writeSampleLocked(sample.isVideo, sample.rawPtsUs, sample.flags, wrapped, sample.bytes.size)
        }
        pendingSamples.clear()
    }

    private fun writeSampleLocked(
        isVideo: Boolean,
        rawPtsUs: Long,
        flags: Int,
        data: ByteBuffer,
        size: Int,
    ) {
        val originUs = originBoottimeUs ?: return
        var relativePtsUs = rawPtsUs - originUs
        if (relativePtsUs < 0L) {
            // Аудиосэмпл, записанный до первого кадра видео: отбрасываем, чтобы MP4 начинался с t >= 0.
            return
        }
        if (!isVideo) {
            val prevAudio = audioLastPtsUs
            if (prevAudio != null && relativePtsUs <= prevAudio) {
                // При обновлении якоря AudioTimestamp метка может слегка отступить: MediaMuxer требует монотонность.
                relativePtsUs = prevAudio + 1L
            }
        }
        val outInfo = MediaCodec.BufferInfo().apply {
            set(0, size, relativePtsUs, flags)
        }
        val track = if (isVideo) videoTrackIndex else audioTrackIndex
        muxer.writeSampleData(track, data, outInfo)
        if (isVideo) {
            encodedVideoFrames += 1
            encodedVideoBytes += size
            if ((flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0) videoKeyFrames += 1
            if (videoFirstPtsUs == null) videoFirstPtsUs = relativePtsUs
            videoLastPtsUs = relativePtsUs
            videoRawPtsUs.add(rawPtsUs)
        } else {
            encodedAudioFrames += 1
            encodedAudioBytes += size
            if (audioFirstPtsUs == null) audioFirstPtsUs = relativePtsUs
            audioLastPtsUs = relativePtsUs
        }
    }

    private fun releaseResources(stopMuxer: Boolean) {
        try {
            audioRecord?.stop()
        } catch (_: Throwable) {}
        try {
            audioRecord?.release()
        } catch (_: Throwable) {}
        try {
            audioCodec?.stop()
        } catch (_: Throwable) {}
        try {
            audioCodec?.release()
        } catch (_: Throwable) {}
        try {
            videoCodec.stop()
        } catch (_: Throwable) {}
        try {
            videoCodec.release()
        } catch (_: Throwable) {}
        try {
            inputSurface.release()
        } catch (_: Throwable) {}
        synchronized(muxerLock) {
            if (stopMuxer && muxerStarted) {
                try {
                    muxer.stop()
                } catch (error: Throwable) {
                    recordFailure("MUXER_FAILED", error)
                }
            }
            try {
                muxer.release()
            } catch (_: Throwable) {}
        }
    }

    private fun classifyError(error: Throwable): String {
        val msg = error.message ?: error.toString()
        return if (msg.contains("ENOSPC", ignoreCase = true) || msg.contains("No space", ignoreCase = true)) {
            "STORAGE_FULL"
        } else {
            "ENCODER_FAILED_MID_STREAM"
        }
    }

    private fun recordFailure(kind: String, error: Throwable) {
        runtimeFailure.compareAndSet(null, "$kind:${error.message ?: error}")
    }

    private fun statsJson(): String = synchronized(muxerLock) {
        val rawPtsArray = JSONArray()
        for (pts in videoRawPtsUs) rawPtsArray.put(pts)
        JSONObject()
            .put("encoded_video_frames", encodedVideoFrames)
            .put("encoded_video_bytes", encodedVideoBytes)
            .put("video_key_frames", videoKeyFrames)
            .put("video_first_pts_us", videoFirstPtsUs ?: JSONObject.NULL)
            .put("video_last_pts_us", videoLastPtsUs ?: JSONObject.NULL)
            .put("video_raw_pts_us", rawPtsArray)
            .put("encoded_audio_frames", encodedAudioFrames)
            .put("encoded_audio_bytes", encodedAudioBytes)
            .put("audio_first_pts_us", audioFirstPtsUs ?: JSONObject.NULL)
            .put("audio_last_pts_us", audioLastPtsUs ?: JSONObject.NULL)
            .put("audio_timestamps_available", audioTimestampsAvailable)
            .put("audio_timestamps_unavailable", audioTimestampsUnavailable)
            .put("origin_boottime_ns", originBoottimeUs?.let { it * 1_000L } ?: JSONObject.NULL)
            .put("reached_eos", reachedVideoEos)
            .put("file_size_bytes", if (outputFile.exists()) outputFile.length() else 0L)
            .toString()
    }

    private companion object {
        private const val DEQUEUE_TIMEOUT_US = 10_000L
    }
}
