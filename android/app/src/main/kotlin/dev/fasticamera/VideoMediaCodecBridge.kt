package dev.fasticamera

import android.annotation.SuppressLint
import android.content.ContentValues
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
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.StatFs
import android.os.SystemClock
import android.provider.MediaStore
import android.view.Surface
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/**
 * Продуктовый мост видеозаписи `MediaCodec` + `MediaMuxer` (`android-shell::android::video_recorder`).
 *
 * Поддерживает `HEVC` (`c2.qti.hevc.encoder` SDR8 / `c2.qti.hevc.encoder.hdr` HLG10, PQ10, ACEScct10) и `H.264`
 * (`c2.qti.avc.encoder` SDR8) для `720p/1080p/4K × 24/30/50/60`, `Pause / Resume` с единым
 * сдвигом `CLOCK_BOOTTIME` и запись в черновик `MediaStore.Video.Media` (`IS_PENDING = 1`)
 * или по прямому пути файла.
 */
class VideoMediaCodecBridge(private val context: Context) {

    fun hasAudioPermission(): Boolean =
        context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    private fun resolveOutputFile(filePath: String): File {
        val raw = File(filePath)
        if (raw.isAbsolute) return raw
        val base = context.getExternalFilesDir(null) ?: context.filesDir
        return File(base, filePath)
    }

    fun availableSpaceBytes(useMediaStore: Boolean, filePath: String): Long {
        val dir = if (useMediaStore) {
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DCIM)
        } else {
            val f = resolveOutputFile(filePath)
            f.parentFile ?: Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DCIM)
        }
        if (!dir.exists()) {
            dir.mkdirs()
        }
        return StatFs(dir.absolutePath).availableBytes
    }

    fun openMov(
        useMediaStore: Boolean,
        displayName: String,
        relativePath: String,
        filePath: String,
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        codecName: String,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
    ): MovVideoEncoderSession = MovVideoEncoderSession.open(
        context = context,
        useMediaStore = useMediaStore,
        displayName = displayName,
        relativePath = relativePath,
        filePath = filePath,
        width = width,
        height = height,
        fps = fps,
        bitrateBps = bitrateBps,
        iFrameIntervalS = iFrameIntervalS,
        codecName = codecName,
        useHevc = useHevc,
        colorModeCode = colorModeCode,
        hdrPeakNits = hdrPeakNits,
    )

    fun open(
        useMediaStore: Boolean,
        displayName: String,
        relativePath: String,
        filePath: String,
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        orientationHintDegrees: Int,
        codecName: String,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
        audioMode: Int,
        audioSampleRate: Int,
        audioChannels: Int,
        audioBitrateBps: Int,
        initialMuteMs: Int,
    ): ProductVideoSession {
        val availableBytes = availableSpaceBytes(useMediaStore, filePath)
        if (availableBytes < MIN_FREE_SPACE_BYTES) {
            throw StorageFullException("мало свободного места: ${availableBytes / (1024 * 1024)} МиБ")
        }
        val audioEnabled = audioMode != AUDIO_MODE_DISABLED
        val useInternalAudioRecord = audioMode == AUDIO_MODE_INTERNAL_RECORD
        if (useInternalAudioRecord && !hasAudioPermission()) {
            throw AudioPermissionMissingException("нет разрешения RECORD_AUDIO")
        }

        var videoCodec: MediaCodec? = null
        var audioCodec: MediaCodec? = null
        var audioRecord: AudioRecord? = null
        var muxer: MediaMuxer? = null
        var surface: Surface? = null
        var pendingUri: Uri? = null
        var pfd: ParcelFileDescriptor? = null
        var outFile: File? = null

        try {
            val vCodec = MediaCodec.createByCodecName(codecName)
            videoCodec = vCodec
            val vFormat = buildVideoFormat(
                width,
                height,
                fps,
                bitrateBps,
                iFrameIntervalS,
                useHevc,
                colorModeCode,
                hdrPeakNits,
            )
            vCodec.configure(vFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val inputSurface = vCodec.createInputSurface()
            surface = inputSurface
            vCodec.start()

            if (audioEnabled) {
                val recordBufSize = maxOf(
                    AudioRecord.getMinBufferSize(
                        audioSampleRate,
                        if (audioChannels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO,
                        AudioFormat.ENCODING_PCM_16BIT,
                    ).coerceAtLeast(1) * 4,
                    MIN_AUDIO_BUFFER_BYTES,
                )
                if (useInternalAudioRecord) {
                    val channelMask = if (audioChannels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
                    val minBuf = AudioRecord.getMinBufferSize(audioSampleRate, channelMask, AudioFormat.ENCODING_PCM_16BIT)
                    if (minBuf <= 0) {
                        throw AudioInitException("AudioRecord.getMinBufferSize вернул $minBuf")
                    }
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
                }

                val aCodec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
                audioCodec = aCodec
                val aFormat = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, audioSampleRate, audioChannels).apply {
                    setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
                    setInteger(MediaFormat.KEY_BIT_RATE, audioBitrateBps)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, recordBufSize)
                }
                aCodec.configure(aFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                aCodec.start()
                audioRecord?.startRecording()
            }

            val m = if (useMediaStore) {
                val values = ContentValues().apply {
                    put(MediaStore.Video.Media.DISPLAY_NAME, displayName)
                    put(MediaStore.Video.Media.MIME_TYPE, "video/mp4")
                    put(MediaStore.Video.Media.RELATIVE_PATH, relativePath)
                    put(MediaStore.Video.Media.DATE_TAKEN, System.currentTimeMillis())
                    put(MediaStore.Video.Media.IS_PENDING, 1)
                }
                val collection = MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
                val inserted = context.contentResolver.insert(collection, values)
                    ?: throw IllegalStateException("MediaStore.insert(video) вернул null для $displayName")
                pendingUri = inserted
                val openedPfd = context.contentResolver.openFileDescriptor(inserted, "rw")
                    ?: throw IllegalStateException("openFileDescriptor(rw) вернул null для $inserted")
                pfd = openedPfd
                MediaMuxer(openedPfd.fileDescriptor, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
            } else {
                val targetFile = resolveOutputFile(filePath)
                targetFile.parentFile?.mkdirs()
                outFile = targetFile
                MediaMuxer(targetFile.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
            }
            m.setOrientationHint(orientationHintDegrees)
            muxer = m

            return ProductVideoSession(
                context = context,
                pendingUri = pendingUri,
                pfd = pfd,
                outputFile = outFile,
                videoCodec = vCodec,
                inputSurface = inputSurface,
                audioRecord = audioRecord,
                audioCodec = audioCodec,
                audioSampleRate = audioSampleRate,
                audioChannels = audioChannels,
                initialMuteMs = initialMuteMs,
                muxer = m,
            )
        } catch (error: Throwable) {
            closeSuppressingInto(error) { audioRecord?.stop(); audioRecord?.release() }
            closeSuppressingInto(error) { audioCodec?.stop(); audioCodec?.release() }
            closeSuppressingInto(error) { videoCodec?.stop(); videoCodec?.release() }
            closeSuppressingInto(error) { surface?.release() }
            closeSuppressingInto(error) { muxer?.release() }
            closeSuppressingInto(error) { pfd?.close() }
            if (pendingUri != null) {
                closeSuppressingInto(error) { context.contentResolver.delete(pendingUri, null, null) }
            }
            outFile?.delete()
            throw error
        }
    }

    private fun buildVideoFormat(
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
    ): MediaFormat {
        val mime = if (useHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        return MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, bitrateBps)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_OPERATING_RATE, fps)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameIntervalS)
            VideoHdrMetadata.applyVideoColorFormat(this, useHevc, colorModeCode, hdrPeakNits)
        }
    }

    class StorageFullException(message: String) : RuntimeException(message)
    class AudioInitException(message: String) : RuntimeException(message)
    class AudioPermissionMissingException(message: String) : RuntimeException(message)

    companion object {
        // 1 ГиБ — жёсткий порог автостопа (решение A4), плюс проверка на входе.
        private const val MIN_FREE_SPACE_BYTES = 1_073_741_824L
        private const val MIN_AUDIO_BUFFER_BYTES = 32_768
        const val AUDIO_MODE_DISABLED = 0
        const val AUDIO_MODE_INTERNAL_RECORD = 1
        const val AUDIO_MODE_EXTERNAL_PCM = 2
    }
}

private data class ProductBufferedSample(
    val isVideo: Boolean,
    val rawPtsUs: Long,
    val flags: Int,
    val bytes: ByteArray,
)

/**
 * Активная продуктовая сессия видеозаписи (поддержка Pause/Resume, MediaStore publish/discard и заглушения стартового бипа).
 */
class ProductVideoSession internal constructor(
    private val context: Context,
    private val pendingUri: Uri?,
    private val pfd: ParcelFileDescriptor?,
    private val outputFile: File?,
    private val videoCodec: MediaCodec,
    private val inputSurface: Surface,
    private val audioRecord: AudioRecord?,
    private val audioCodec: MediaCodec?,
    private val audioSampleRate: Int,
    private val audioChannels: Int,
    private val initialMuteMs: Int,
    private val muxer: MediaMuxer,
) {
    private val audioEnabled = audioCodec != null
    private val stopRequested = AtomicBoolean(false)
    private val aborted = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val audioEosSignaled = AtomicBoolean(false)
    private val audioInputLock = Object()
    private val totalPausedOffsetUs = AtomicLong(0L)
    private val runtimeFailure = AtomicReference<String?>(null)

    private val muxerLock = Object()
    private var videoTrackIndex = -1
    private var audioTrackIndex = -1
    private var muxerStarted = false
    private var originBoottimeUs: Long? = null
    private val pendingSamples = ArrayList<ProductBufferedSample>()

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

    private val videoThread = Thread(::runVideoDrain, "fasticamera-video-drain").apply { start() }
    private val audioInThread = if (audioRecord != null && audioCodec != null) {
        Thread(::runAudioCapture, "fasticamera-video-audio-in").apply { start() }
    } else null
    private val audioOutThread = if (audioEnabled) {
        Thread(::runAudioDrain, "fasticamera-video-audio-out").apply { start() }
    } else null

    fun inputSurface(): Surface = inputSurface

    /** Подаёт обработанный Rust `audio-engine` чанк PCM16 LE в кодер AAC-LC (`.mp4`). */
    fun queueAudioPcm(pcmBytes: ByteArray, length: Int, ptsUs: Long): Boolean {
        val codec = audioCodec ?: return false
        if (aborted.get() || stopRequested.get() || audioEosSignaled.get()) return false
        if (length <= 0 || length > pcmBytes.size) return true
        return try {
            synchronized(audioInputLock) {
                var offset = 0
                while (offset < length && !aborted.get() && !stopRequested.get()) {
                    val inIdx = codec.dequeueInputBuffer(50_000L)
                    if (inIdx < 0) continue
                    val inBuf = codec.getInputBuffer(inIdx) ?: break
                    inBuf.clear()
                    val step = minOf(inBuf.remaining(), length - offset)
                    inBuf.put(pcmBytes, offset, step)
                    val stepPtsUs = ptsUs + ((offset.toLong() / (2 * audioChannels)) * 1_000_000L / audioSampleRate)
                    codec.queueInputBuffer(inIdx, 0, step, stepPtsUs, 0)
                    offset += step
                }
            }
            true
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure(classifyError(error), error)
            false
        }
    }

    /** Закрывает вход AAC-кодера (для внешнего аудиопотока из Rust). */
    fun signalAudioEos() {
        val codec = audioCodec ?: return
        if (!audioEosSignaled.compareAndSet(false, true)) return
        try {
            synchronized(audioInputLock) {
                val eosIdx = codec.dequeueInputBuffer(50_000L)
                if (eosIdx >= 0) {
                    codec.queueInputBuffer(eosIdx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                }
            }
        } catch (_: Throwable) {}
    }

    fun setPaused(isPaused: Boolean, pausedOffsetUs: Long) {
        totalPausedOffsetUs.set(pausedOffsetUs)
        paused.set(isPaused)
    }

    fun pollFailure(): String? = runtimeFailure.get()

    fun finish(timeoutMillis: Long): String {
        stopRequested.set(true)
        if (audioEnabled && audioInThread == null) {
            signalAudioEos()
        }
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
            cleanupFailedDraft()
            throw IllegalStateException(failure)
        }
        val finalSize = publishDraftAndMeasureSize()
        return statsJson(finalSize)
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
        cleanupFailedDraft()
    }

    private fun publishDraftAndMeasureSize(): Long {
        val uri = pendingUri
        if (uri != null) {
            val values = ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }
            context.contentResolver.update(uri, values, null, null)
            return try {
                context.contentResolver.openFileDescriptor(uri, "r")?.use { it.statSize.coerceAtLeast(0L) } ?: 0L
            } catch (_: Throwable) {
                0L
            }
        }
        val file = outputFile
        return if (file != null && file.exists()) file.length() else 0L
    }

    private fun cleanupFailedDraft() {
        val uri = pendingUri
        if (uri != null) {
            try {
                context.contentResolver.delete(uri, null, null)
            } catch (_: Throwable) {}
        }
        outputFile?.delete()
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
        val muteUntilFrames = (audioSampleRate.toLong() * initialMuteMs.toLong()) / 1000L
        try {
            while (!stopRequested.get() && !aborted.get()) {
                val read = rec.read(pcm, 0, pcm.size)
                if (read <= 0) continue
                val chunkStartFrame = totalFramesRead
                totalFramesRead += read / bytesPerFrame

                // На паузе продолжаем вычитывать AudioRecord, чтобы не копился переполненный буфер HAL,
                // но не отдаём PCM кодеру.
                if (paused.get()) {
                    continue
                }

                // Глушим стартовое окно нулями, чтобы звук старта MediaActionSound не попал в файл.
                if (chunkStartFrame < muteUntilFrames) {
                    pcm.fill(0, 0, read)
                }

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
                val adjustedPtsUs = (chunkBoottimeNs / 1_000L) - totalPausedOffsetUs.get()
                val inIdx = codec.dequeueInputBuffer(DEQUEUE_TIMEOUT_US)
                if (inIdx >= 0) {
                    val inBuf = codec.getInputBuffer(inIdx)
                    if (inBuf != null) {
                        inBuf.clear()
                        inBuf.put(pcm, 0, read)
                        codec.queueInputBuffer(inIdx, 0, read, adjustedPtsUs, 0)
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
        val compensatedInfo = MediaCodec.BufferInfo()
        // FDK-AAC (`c2.android.aac.encoder`) добавляет ~1600 семплов (33.33 мс @ 48 кГц) стартового
        // заполнения в выходной поток без сдвига входных PTS: компенсируем его до муксинга.
        val aacPrimingUs = (AAC_ENCODER_PRIMING_SAMPLES * 1_000_000L) / audioSampleRate.coerceAtLeast(1)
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
                        compensatedInfo.set(info.offset, info.size, info.presentationTimeUs - aacPrimingUs, info.flags)
                        handleEncodedSample(isVideo = false, buf = buf, info = compensatedInfo)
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
                pendingSamples.add(ProductBufferedSample(isVideo, info.presentationTimeUs, info.flags, copy))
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
            return
        }
        if (isVideo) {
            val prevVideo = videoLastPtsUs
            if (prevVideo != null && relativePtsUs <= prevVideo) {
                relativePtsUs = prevVideo + 1L
            }
        } else {
            val prevAudio = audioLastPtsUs
            if (prevAudio != null && relativePtsUs <= prevAudio) {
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
        try {
            pfd?.close()
        } catch (_: Throwable) {}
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

    private fun statsJson(finalSize: Long): String = synchronized(muxerLock) {
        val rawPtsArray = JSONArray()
        for (pts in videoRawPtsUs) rawPtsArray.put(pts)
        JSONObject()
            .put("media_uri", pendingUri?.toString() ?: JSONObject.NULL)
            .put("file_path", outputFile?.absolutePath ?: JSONObject.NULL)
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
            .put("file_size_bytes", finalSize)
            .toString()
    }

    private companion object {
        private const val DEQUEUE_TIMEOUT_US = 10_000L
        private const val AAC_ENCODER_PRIMING_SAMPLES = 1600L
    }
}
