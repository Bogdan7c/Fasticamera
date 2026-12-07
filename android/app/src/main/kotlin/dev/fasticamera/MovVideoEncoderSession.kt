package dev.fasticamera

import android.content.ContentValues
import android.content.Context
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.StatFs
import android.provider.MediaStore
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
 * Видео-only кодер `MediaCodec` + черновик `.mov` в `MediaStore`/файле.
 *
 * Экспортирует отсоединённый файловый дескриптор в Rust `QuickTimeMovMuxer`, который сам
 * пишет поток LPCM 16/24-bit и атомы QuickTime, а затем снимает `IS_PENDING = 0`.
 */
class MovVideoEncoderSession private constructor(
    private val context: Context,
    private val pendingUri: Uri?,
    private val outputFile: File?,
    private val videoCodec: MediaCodec,
    private val inputSurface: Surface,
    initialFd: Int,
) {
    private val stopRequested = AtomicBoolean(false)
    private val aborted = AtomicBoolean(false)
    private var detachedFd: Int = initialFd
    private val runtimeFailure = AtomicReference<String?>(null)
    private val packetQueue = LinkedBlockingQueue<MovVideoPacket>(512)
    private val drainThread = Thread(::runDrain, "fasticamera-mov-vdrain").apply { start() }

    fun inputSurface(): Surface = inputSurface

    fun takeOutputFd(): Int {
        val fd = detachedFd
        detachedFd = -1
        return fd
    }

    fun pollFailure(): String? = runtimeFailure.get()

    fun pollPacket(timeoutMs: Long): MovVideoPacket? =
        if (timeoutMs <= 0L) packetQueue.poll() else packetQueue.poll(timeoutMs, TimeUnit.MILLISECONDS)

    fun signalEndOfInputStream() {
        stopRequested.set(true)
        try {
            videoCodec.signalEndOfInputStream()
        } catch (error: Throwable) {
            recordFailure("ENCODER_FAILED_MID_STREAM", error)
        }
    }

    fun finishDraft(finalSizeBytes: Long): String? {
        stopRequested.set(true)
        try {
            drainThread.join(3_000L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        releaseCodec()

        val failure = runtimeFailure.get()
        if (failure != null) {
            cleanupDraft()
            throw IllegalStateException(failure)
        }
        val uri = pendingUri ?: return null
        if (finalSizeBytes <= 0L) {
            cleanupDraft()
            return null
        }
        val values = ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }
        context.contentResolver.update(uri, values, null, null)
        return uri.toString()
    }

    fun abort() {
        aborted.set(true)
        stopRequested.set(true)
        drainThread.interrupt()
        try {
            drainThread.join(500L)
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

    private fun runDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_VIDEO)
        val info = MediaCodec.BufferInfo()
        var emittedFormatCsd = false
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
                            packetQueue.put(MovVideoPacket(false, isKey, false, info.presentationTimeUs, copy))
                        }
                    }
                }
                videoCodec.releaseOutputBuffer(idx, false)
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

    private fun readCsdBuffer(buf: ByteBuffer?): ByteArray {
        if (buf == null) return ByteArray(0)
        val dup = buf.duplicate()
        val bytes = ByteArray(dup.remaining())
        dup.get(bytes)
        return bytes
    }

    private fun releaseCodec() {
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
        outputFile?.delete()
    }

    private fun recordFailure(kind: String, error: Throwable) {
        runtimeFailure.compareAndSet(null, "$kind:${error.message ?: error}")
    }

    companion object {
        private const val MIN_FREE_SPACE_BYTES = 1_073_741_824L

        fun open(
            context: Context,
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
        ): MovVideoEncoderSession {
            val outFileResolved = if (useMediaStore) null else {
                val raw = File(filePath)
                if (raw.isAbsolute) raw else File(context.getExternalFilesDir(null) ?: context.filesDir, filePath)
            }
            val spaceDir = if (useMediaStore) {
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DCIM)
            } else {
                outFileResolved?.parentFile ?: Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DCIM)
            }
            if (!spaceDir.exists()) spaceDir.mkdirs()
            val available = StatFs(spaceDir.absolutePath).availableBytes
            if (available < MIN_FREE_SPACE_BYTES) {
                throw VideoMediaCodecBridge.StorageFullException(
                    "мало свободного места: ${available / (1024 * 1024)} МиБ"
                )
            }

            var vCodec: MediaCodec? = null
            var surface: Surface? = null
            var pendingUri: Uri? = null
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
                    setInteger(MediaFormat.KEY_OPERATING_RATE, fps)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameIntervalS)
                    VideoHdrMetadata.applyVideoColorFormat(this, useHevc, colorModeCode, hdrPeakNits)
                }
                codec.configure(vFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                val inSurface = codec.createInputSurface()
                surface = inSurface
                codec.start()

                val openedPfd = if (useMediaStore) {
                    val values = ContentValues().apply {
                        put(MediaStore.Video.Media.DISPLAY_NAME, displayName)
                        put(MediaStore.Video.Media.MIME_TYPE, "video/quicktime")
                        put(MediaStore.Video.Media.RELATIVE_PATH, relativePath)
                        put(MediaStore.Video.Media.DATE_TAKEN, System.currentTimeMillis())
                        put(MediaStore.Video.Media.IS_PENDING, 1)
                    }
                    val collection = MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
                    val inserted = context.contentResolver.insert(collection, values)
                        ?: throw IllegalStateException("MediaStore.insert(.mov) вернул null для $displayName")
                    pendingUri = inserted
                    context.contentResolver.openFileDescriptor(inserted, "rw")
                        ?: throw IllegalStateException("openFileDescriptor(rw) вернул null для $inserted")
                } else {
                    val target = outFileResolved ?: throw IllegalStateException("пустой путь .mov")
                    target.parentFile?.mkdirs()
                    outFile = target
                    ParcelFileDescriptor.open(
                        target,
                        ParcelFileDescriptor.MODE_CREATE or
                            ParcelFileDescriptor.MODE_READ_WRITE or
                            ParcelFileDescriptor.MODE_TRUNCATE,
                    )
                }
                pfd = openedPfd
                val rawFd = openedPfd.detachFd()
                pfd = null

                return MovVideoEncoderSession(
                    context = context,
                    pendingUri = pendingUri,
                    outputFile = outFile,
                    videoCodec = codec,
                    inputSurface = inSurface,
                    initialFd = rawFd,
                )
            } catch (error: Throwable) {
                try {
                    pfd?.close()
                } catch (_: Throwable) {}
                try {
                    vCodec?.stop()
                } catch (_: Throwable) {}
                try {
                    vCodec?.release()
                } catch (_: Throwable) {}
                try {
                    surface?.release()
                } catch (_: Throwable) {}
                if (pendingUri != null) {
                    try {
                        context.contentResolver.delete(pendingUri, null, null)
                    } catch (_: Throwable) {}
                }
                outFile?.delete()
                throw error
            }
        }
    }
}
