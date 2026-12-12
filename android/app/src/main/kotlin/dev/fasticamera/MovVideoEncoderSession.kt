package dev.fasticamera

import android.content.ContentValues
import android.content.Context
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.Process
import android.provider.MediaStore
import android.util.Log
import android.view.Surface
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * Сжатый видеопакет от `MediaCodec`, забираемый муксером Rust `QuickTimeMovMuxer`.
 */
class MovVideoPacket(
    private val configFlag: Boolean,
    private val keyframeFlag: Boolean,
    private val eosFlag: Boolean,
    private val ptsUsValue: Long,
    private val payloadBytes: ByteArray,
) {
    fun isConfigPacket(): Boolean = configFlag
    fun isKeyframePacket(): Boolean = keyframeFlag
    fun isEosPacket(): Boolean = eosFlag
    fun ptsUs(): Long = ptsUsValue
    fun payloadBytes(): ByteArray = payloadBytes
}

/**
 * Сжатый аудиопакет (`csd-0` или AAC-LC Access Unit) от `MediaCodec`, забираемый муксером Rust.
 */
class MovAudioPacket(
    private val configFlag: Boolean,
    private val eosFlag: Boolean,
    private val ptsUsValue: Long,
    private val sampleCountValue: Int,
    private val payloadBytes: ByteArray,
) {
    fun isConfigPacket(): Boolean = configFlag
    fun isEosPacket(): Boolean = eosFlag
    fun ptsUs(): Long = ptsUsValue
    fun sampleCount(): Int = sampleCountValue
    fun payloadBytes(): ByteArray = payloadBytes
}

/**
 * Видеокодер (+ опционально AAC-LC кодер для Rust `.mp4`) и прямая запись в `MediaStore`/файл/`SAF`.
 *
 * Экспортирует отсоединённый файловый дескриптор в Rust `QuickTimeMovMuxer`, который сам
 * пишет LPCM или AAC-LC и атомы QuickTime/ISOBMFF, а затем финализирует черновик.
 */
class MovVideoEncoderSession private constructor(
    private val context: Context,
    private val safStorage: SafStorageBridge,
    private val targetMode: Int,
    private val pendingUri: Uri?,
    /** MIME строки MediaStore, заданный типом контейнера (Rust): им перекрывается тип, выставленный сканером. */
    private val mediaStoreMimeType: String?,
    private val safDocUri: Uri?,
    private val outputFile: File?,
    private val videoCodec: MediaCodec,
    private val inputSurface: Surface,
    private val audioCodec: MediaCodec?,
    private val audioSampleRate: Int,
    private val audioChannels: Int,
    initialFd: Int,
    /**
     * Замер слива для журнала «чёрный ящик» (запись `encoder_output`); `null` — уровень журнала ниже «пакеты и времена»,
     * тогда слив не делает ни лишних чтений часов, ни нативных вызовов.
     */
    private val drainTelemetry: VideoDrainTelemetry? = null,
) {
    private val stopRequested = AtomicBoolean(false)
    private val aborted = AtomicBoolean(false)
    private val audioEosSignaled = AtomicBoolean(false)
    private val audioInputLock = Object()
    private var detachedFd: Int = initialFd
    private val runtimeFailure = AtomicReference<String?>(null)
    private val packetQueue = LinkedBlockingQueue<MovVideoPacket>(512)
    private val packetDepth = QueueDepthProbe { packetQueue.size }
    private val audioPacketQueue = LinkedBlockingQueue<MovAudioPacket>(512)
    private val drainThread = Thread(::runDrain, "fasticamera-mov-vdrain").apply { start() }
    private val audioDrainThread = if (audioCodec != null) {
        Thread(::runAudioDrain, "fasticamera-mov-adrain").apply { start() }
    } else null

    fun inputSurface(): Surface = inputSurface

    fun takeOutputFd(): Int {
        val fd = detachedFd
        detachedFd = -1
        return fd
    }

    fun pollFailure(): String? = runtimeFailure.get()

    fun pollPacket(timeoutMs: Long): MovVideoPacket? =
        if (timeoutMs <= 0L) packetQueue.poll() else packetQueue.poll(timeoutMs, TimeUnit.MILLISECONDS)

    fun pollAudioPacket(timeoutMs: Long): MovAudioPacket? {
        if (audioCodec == null) return MovAudioPacket(false, true, 0L, 0, ByteArray(0))
        return if (timeoutMs <= 0L) audioPacketQueue.poll() else audioPacketQueue.poll(timeoutMs, TimeUnit.MILLISECONDS)
    }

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
                    val stepPtsUs = ptsUs + ((offset.toLong() / (2 * audioChannels.coerceAtLeast(1))) * 1_000_000L / audioSampleRate.coerceAtLeast(1))
                    codec.queueInputBuffer(inIdx, 0, step, stepPtsUs, 0)
                    offset += step
                }
            }
            true
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure("ENCODER_FAILED_MID_STREAM", error)
            false
        }
    }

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

    fun signalEndOfInputStream() {
        stopRequested.set(true)
        if (audioCodec != null) {
            signalAudioEos()
        }
        try {
            videoCodec.signalEndOfInputStream()
        } catch (error: Throwable) {
            recordFailure("ENCODER_FAILED_MID_STREAM", error)
        }
    }

    fun finishDraft(finalSizeBytes: Long): String? {
        stopRequested.set(true)
        if (audioCodec != null) {
            signalAudioEos()
        }
        try {
            drainThread.join(3_000L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        try {
            audioDrainThread?.join(3_000L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        releaseCodec()
        logJournalFailures()

        val failure = runtimeFailure.get()
        if (failure != null) {
            cleanupDraft()
            throw IllegalStateException(failure)
        }
        if (targetMode == SafStorageBridge.TARGET_MODE_SAF_TREE) {
            val sUri = safDocUri ?: return null
            if (finalSizeBytes <= 0L) {
                cleanupDraft()
                return null
            }
            return sUri.toString()
        }
        val uri = pendingUri ?: return null
        if (finalSizeBytes <= 0L) {
            cleanupDraft()
            return null
        }
        VideoMediaStoreMime.publishWithContainerMime(context.contentResolver, uri, mediaStoreMimeType)
        return uri.toString()
    }

    fun abort() {
        aborted.set(true)
        stopRequested.set(true)
        drainThread.interrupt()
        audioDrainThread?.interrupt()
        try {
            drainThread.join(500L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        try {
            audioDrainThread?.join(500L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        releaseCodec()
        if (detachedFd >= 0) {
            try {
                ParcelFileDescriptor.adoptFd(detachedFd).close()
            } catch (_: Throwable) {}
            detachedFd = -1
        }
        cleanupDraft()
    }

    /** Сбои отдачи в журнал не прерывают запись, но не глотаются молча: одна строка в логе. */
    private fun logJournalFailures() {
        val failures = drainTelemetry?.journalDeliveryFailureCount() ?: 0L
        if (failures > 0L) Log.w(LOG_TAG, "журнал выдачи пакетов: не отдано записей из-за ошибок приёмника: $failures")
    }

    private fun runDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_VIDEO)
        val info = MediaCodec.BufferInfo()
        var emittedFormatCsd = false
        val telemetry = drainTelemetry
        telemetry?.drainStarted()
        try {
            while (!aborted.get()) {
                val idx = videoCodec.dequeueOutputBuffer(info, 10_000L)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    val fmt = videoCodec.outputFormat
                    val csd0 = readCsdBuffer(fmt.getByteBuffer("csd-0"))
                    val csd1 = readCsdBuffer(fmt.getByteBuffer("csd-1"))
                    val combined = csd0 + csd1
                    if (combined.isNotEmpty()) {
                        emittedFormatCsd = true
                        packetQueue.put(MovVideoPacket(true, false, false, 0L, combined))
                    }
                    continue
                }
                if (idx < 0) {
                    if (stopRequested.get() && aborted.get()) break
                    continue
                }
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                // Мерится только настоящий видеопакет (как у системного MP4): конфигурация и конец потока — нет.
                telemetry?.dequeued(isSample = !isConfig && info.size > 0, presentationTimeUs = info.presentationTimeUs)
                if (info.size > 0) {
                    val buf = videoCodec.getOutputBuffer(idx)
                    if (buf != null) {
                        buf.position(info.offset)
                        buf.limit(info.offset + info.size)
                        val copy = ByteArray(info.size)
                        buf.get(copy)
                        if (isConfig) {
                            if (!emittedFormatCsd) {
                                packetQueue.put(MovVideoPacket(true, false, false, 0L, copy))
                            }
                        } else {
                            val isKey = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
                            val waitedNs = packetQueue.putAndMeasureWaitNs(
                                MovVideoPacket(false, isKey, false, info.presentationTimeUs, copy),
                                SystemPacketClocks,
                            )
                            // Глубина — сразу после постановки; пишет поток Rust, он мог уже забрать пакет.
                            telemetry?.handoffCompleted(waitedNs, packetDepth)
                        }
                    }
                }
                telemetry?.releaseStarting()
                videoCodec.releaseOutputBuffer(idx, false)
                telemetry?.released()
                if (isEos) {
                    packetQueue.put(MovVideoPacket(false, false, true, 0L, ByteArray(0)))
                    break
                }
            }
        } catch (_: InterruptedException) {
            // Нормальный выход при abort().
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure("ENCODER_FAILED_MID_STREAM", error)
        }
    }

    private fun runAudioDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val codec = audioCodec ?: return
        val info = MediaCodec.BufferInfo()
        var emittedConfig = false
        try {
            while (!aborted.get()) {
                val idx = codec.dequeueOutputBuffer(info, 10_000L)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    val fmt = codec.outputFormat
                    val csd0 = readCsdBuffer(fmt.getByteBuffer("csd-0"))
                    if (csd0.isNotEmpty() && !emittedConfig) {
                        emittedConfig = true
                        audioPacketQueue.put(MovAudioPacket(true, false, 0L, 0, csd0))
                    }
                    continue
                }
                if (idx < 0) {
                    if (stopRequested.get() && aborted.get()) break
                    continue
                }
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                if (info.size > 0) {
                    val buf = codec.getOutputBuffer(idx)
                    if (buf != null) {
                        buf.position(info.offset)
                        buf.limit(info.offset + info.size)
                        val copy = ByteArray(info.size)
                        buf.get(copy)
                        if (isConfig) {
                            if (!emittedConfig) {
                                emittedConfig = true
                                audioPacketQueue.put(MovAudioPacket(true, false, 0L, 0, copy))
                            }
                        } else {
                            audioPacketQueue.put(
                                MovAudioPacket(false, false, info.presentationTimeUs, AAC_FRAME_SAMPLES, copy),
                            )
                        }
                    }
                }
                codec.releaseOutputBuffer(idx, false)
                if (isEos) {
                    audioPacketQueue.put(MovAudioPacket(false, true, 0L, 0, ByteArray(0)))
                    break
                }
            }
        } catch (_: InterruptedException) {
            // Нормальный выход при abort().
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure("ENCODER_FAILED_MID_STREAM", error)
        }
    }

    private fun readCsdBuffer(buf: ByteBuffer?): ByteArray {
        if (buf == null) return ByteArray(0)
        val dup = buf.duplicate()
        val bytes = ByteArray(dup.remaining())
        dup.get(bytes)
        return bytes
    }

    private fun releaseCodec() {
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
    }

    private fun cleanupDraft() {
        val uri = pendingUri
        if (uri != null) {
            try {
                context.contentResolver.delete(uri, null, null)
            } catch (_: Throwable) {}
        }
        safStorage.deleteSafDocumentQuietly(safDocUri)
        outputFile?.delete()
    }

    private fun recordFailure(kind: String, error: Throwable) {
        runtimeFailure.compareAndSet(null, "$kind:${error.message ?: error}")
    }

    companion object {
        private const val LOG_TAG = "FastiMovDrain"
        private const val MIN_FREE_SPACE_BYTES = 1_073_741_824L
        private const val AAC_FRAME_SAMPLES = 1024

        fun open(
            context: Context,
            safStorage: SafStorageBridge,
            targetMode: Int,
            displayName: String,
            relativePath: String,
            filePath: String,
            safTreeUri: String,
            safMimeType: String,
            safRemovableUsb: Boolean,
            width: Int,
            height: Int,
            fps: Int,
            bitrateBps: Int,
            iFrameIntervalS: Int,
            codecName: String,
            useHevc: Boolean,
            colorModeCode: Int,
            hdrPeakNits: Int,
            enableAacAudio: Boolean,
            audioSampleRate: Int,
            audioChannels: Int,
            audioBitrateBps: Int,
            drainTelemetry: VideoDrainTelemetry?,
            maxBFrames: Int,
            operatingRateFps: Int,
        ): MovVideoEncoderSession {
            val resolveLocal: (String) -> File = { rawPath ->
                val raw = File(rawPath)
                if (raw.isAbsolute) raw else File(context.getExternalFilesDir(null) ?: context.filesDir, rawPath)
            }
            val outFileResolved = if (targetMode == SafStorageBridge.TARGET_MODE_FILE_PATH) resolveLocal(filePath) else null
            val available = safStorage.querySpaceForTarget(
                targetMode,
                filePath,
                safTreeUri,
                safRemovableUsb,
                resolveLocal,
            )
            if (available < MIN_FREE_SPACE_BYTES) {
                throw VideoMediaCodecBridge.StorageFullException(
                    "мало свободного места: ${available / (1024 * 1024)} МиБ"
                )
            }

            var vCodec: MediaCodec? = null
            var aCodec: MediaCodec? = null
            var surface: Surface? = null
            var pendingUri: Uri? = null
            var mediaStoreMimeType: String? = null
            var safDocUri: Uri? = null
            var outFile: File? = null
            var pfd: ParcelFileDescriptor? = null

            try {
                val codec = MediaCodec.createByCodecName(codecName)
                vCodec = codec
                val mime = if (useHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
                val vFormat = MediaFormat.createVideoFormat(mime, width, height).apply {
                    setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                    setInteger(MediaFormat.KEY_BIT_RATE, bitrateBps)
                    setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                    // Рабочая частота — отдельное число от частоты файла: запас задаёт запуск (по умолчанию равна `fps`).
                    setInteger(MediaFormat.KEY_OPERATING_RATE, operatingRateFps)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameIntervalS)
                    VideoHdrMetadata.applyVideoColorFormat(this, useHevc, colorModeCode, hdrPeakNits)
                    // Путь `.mov` уже развязан очередью и потоком Rust: из переключателей замера ему нужны только B-кадры.
                    EncoderExperiment(maxBFrames = maxBFrames).applyTo(this)
                }
                codec.configure(vFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                val inSurface = codec.createInputSurface()
                surface = inSurface
                codec.start()

                if (enableAacAudio) {
                    val ac = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
                    aCodec = ac
                    val aFormat = MediaFormat.createAudioFormat(
                        MediaFormat.MIMETYPE_AUDIO_AAC,
                        audioSampleRate,
                        audioChannels,
                    ).apply {
                        setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
                        setInteger(MediaFormat.KEY_BIT_RATE, audioBitrateBps)
                        setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 65_536)
                    }
                    ac.configure(aFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    ac.start()
                }

                val openedPfd = when (targetMode) {
                    SafStorageBridge.TARGET_MODE_MEDIA_STORE -> {
                        // MIME приходит из Rust (тип контейнера); расширение — лишь запасной вариант для старых вызовов.
                        val containerMime = when {
                            safMimeType.isNotBlank() -> safMimeType
                            displayName.endsWith(".mp4", ignoreCase = true) -> "video/mp4"
                            else -> "video/quicktime"
                        }
                        mediaStoreMimeType = containerMime
                        val values = ContentValues().apply {
                            put(MediaStore.Video.Media.DISPLAY_NAME, displayName)
                            put(MediaStore.Video.Media.MIME_TYPE, containerMime)
                            put(MediaStore.Video.Media.RELATIVE_PATH, relativePath)
                            put(MediaStore.Video.Media.DATE_TAKEN, System.currentTimeMillis())
                            put(MediaStore.Video.Media.IS_PENDING, 1)
                        }
                        val collection = MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
                        val inserted = context.contentResolver.insert(collection, values)
                            ?: throw IllegalStateException("MediaStore.insert вернул null для $displayName")
                        pendingUri = inserted
                        context.contentResolver.openFileDescriptor(inserted, "rw")
                            ?: throw IllegalStateException("openFileDescriptor(rw) вернул null для $inserted")
                    }
                    SafStorageBridge.TARGET_MODE_SAF_TREE -> {
                        val opened = safStorage.openSafDocumentForWrite(
                            safTreeUri,
                            displayName,
                            safMimeType.ifBlank { "video/quicktime" },
                            safRemovableUsb,
                        )
                        safDocUri = opened.docUri
                        opened.pfd
                    }
                    else -> {
                        val target = outFileResolved ?: throw IllegalStateException("пустой путь файла")
                        target.parentFile?.mkdirs()
                        outFile = target
                        ParcelFileDescriptor.open(
                            target,
                            ParcelFileDescriptor.MODE_CREATE or
                                ParcelFileDescriptor.MODE_READ_WRITE or
                                ParcelFileDescriptor.MODE_TRUNCATE,
                        )
                    }
                }
                pfd = openedPfd
                val rawFd = openedPfd.detachFd()
                pfd = null

                return MovVideoEncoderSession(
                    context = context,
                    safStorage = safStorage,
                    targetMode = targetMode,
                    pendingUri = pendingUri,
                    mediaStoreMimeType = mediaStoreMimeType,
                    safDocUri = safDocUri,
                    outputFile = outFile,
                    videoCodec = codec,
                    inputSurface = inSurface,
                    audioCodec = aCodec,
                    audioSampleRate = audioSampleRate,
                    audioChannels = audioChannels,
                    initialFd = rawFd,
                    drainTelemetry = drainTelemetry,
                )
            } catch (error: Throwable) {
                try { pfd?.close() } catch (_: Throwable) {}
                try { aCodec?.stop() } catch (_: Throwable) {}
                try { aCodec?.release() } catch (_: Throwable) {}
                try { vCodec?.stop() } catch (_: Throwable) {}
                try { vCodec?.release() } catch (_: Throwable) {}
                try { surface?.release() } catch (_: Throwable) {}
                if (pendingUri != null) {
                    try { context.contentResolver.delete(pendingUri, null, null) } catch (_: Throwable) {}
                }
                safStorage.deleteSafDocumentQuietly(safDocUri)
                outFile?.delete()
                throw error
            }
        }
    }
}
