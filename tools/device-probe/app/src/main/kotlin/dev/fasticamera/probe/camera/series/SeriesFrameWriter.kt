package dev.fasticamera.probe.camera.series

import android.media.Image
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.zip.CRC32C

/** Кадр в очереди записи: картинка камеры + момент постановки в очередь (для времени ожидания). */
class QueuedFrame(val image: Image, val enqueuedAtNs: Long)

/**
 * Поток записи серии: берёт кадры из очереди, читает байты буфера камеры и отдаёт их приёмнику [FrameSink],
 * затем закрывает картинку (буфер уходит камере).
 *
 * Владеет файлом серии и всеми замерами времени. Кадры, которые не влезли в очередь, сюда не попадают —
 * их считает [SeriesWriteRig] (это «пропуск по переполнению», как будет у рекордера).
 */
class SeriesFrameWriter(
    private val queue: ArrayBlockingQueue<QueuedFrame>,
    private val sink: FrameSink,
    private val checksum: Boolean,
    private val outputFile: File?,
) {
    private val stopRequested = AtomicBoolean(false)
    private val thread = Thread(::runLoop, "probe-series-writer")

    private val writeNs = ArrayList<Long>()
    private val copyNs = ArrayList<Long>()
    private val checksumNs = ArrayList<Long>()
    private val holdNs = ArrayList<Long>()
    private val queueWaitNs = ArrayList<Long>()
    private val writtenTimestamps = ArrayList<Long>()
    private var bytesHandled = 0L
    private var frameBytes: Int? = null
    private var rowStrideBytes: Int? = null
    private var failure: String? = null
    private var syncNs: Long? = null

    /** Для приёмника COPY: своя память под один кадр, выделяется при первом кадре по его размеру. */
    private var copyTarget: ByteBuffer? = null
    private var channel: FileChannel? = null

    fun start() {
        if (sink == FrameSink.FILE) {
            val file = checkNotNull(outputFile) { "приёмнику file нужен файл" }
            file.parentFile?.mkdirs()
            channel = FileOutputStream(file).channel
        }
        thread.start()
    }

    /** Останавливает поток после того, как очередь опустеет; возвращает, успел ли он завершиться. */
    fun stopAndJoin(timeoutMs: Long): Boolean {
        stopRequested.set(true)
        thread.join(timeoutMs)
        val finished = !thread.isAlive
        channel?.let { fileChannel ->
            // fsync в конце: честная цена «данные на флеше», а не только в страничном кэше.
            val started = System.nanoTime()
            fileChannel.force(false)
            syncNs = System.nanoTime() - started
            fileChannel.close()
        }
        return finished
    }

    private fun runLoop() {
        try {
            while (true) {
                val frame = queue.poll(POLL_TIMEOUT_MS, TimeUnit.MILLISECONDS)
                if (frame == null) {
                    if (stopRequested.get()) return
                    continue
                }
                handle(frame)
            }
        } catch (error: Exception) {
            // Ошибка записи — исход замера, а не тихий выход: попадает в отчёт.
            failure = "${error.javaClass.name}: ${error.message}"
            generateSequence { queue.poll() }.forEach { it.image.close() }
        }
    }

    private fun handle(frame: QueuedFrame) {
        val dequeuedAt = System.nanoTime()
        queueWaitNs += dequeuedAt - frame.enqueuedAtNs
        val image = frame.image
        try {
            val plane = image.planes.single()
            val bytes = plane.buffer
            frameBytes = bytes.remaining()
            rowStrideBytes = plane.rowStride
            if (checksum) checksumNs += timed { CRC32C().update(bytes.duplicate()) }
            when (sink) {
                FrameSink.NONE -> Unit
                FrameSink.COPY -> copyNs += timed { copyIntoOwnMemory(bytes.duplicate()) }
                FrameSink.FILE -> writeNs += timed { writeFully(bytes.duplicate()) }
            }
            bytesHandled += bytes.remaining()
            writtenTimestamps += image.timestamp
        } finally {
            image.close()
            holdNs += System.nanoTime() - frame.enqueuedAtNs
        }
    }

    private fun copyIntoOwnMemory(source: ByteBuffer) {
        val target = copyTarget?.takeIf { it.capacity() >= source.remaining() }
            ?: ByteBuffer.allocateDirect(source.remaining()).also { copyTarget = it }
        target.clear()
        target.put(source)
    }

    private fun writeFully(source: ByteBuffer) {
        val fileChannel = checkNotNull(channel)
        while (source.hasRemaining()) {
            fileChannel.write(source)
        }
    }

    private inline fun timed(block: () -> Unit): Long {
        val started = System.nanoTime()
        block()
        return System.nanoTime() - started
    }

    /** Метки сенсора кадров, дошедших до приёмника, в порядке обработки. */
    fun handledTimestamps(): List<Long> = writtenTimestamps.toList()

    fun toJson(): JSONObject = JSONObject()
        .put("frames_handled", writtenTimestamps.size)
        .put("bytes_handled", bytesHandled)
        .put("frame_bytes", frameBytes ?: JSONObject.NULL)
        .put("row_stride_bytes", rowStrideBytes ?: JSONObject.NULL)
        .put("write", DurationSummary.of(writeNs)?.toJson() ?: JSONObject.NULL)
        .put("copy", DurationSummary.of(copyNs)?.toJson() ?: JSONObject.NULL)
        .put("checksum_crc32c", DurationSummary.of(checksumNs)?.toJson() ?: JSONObject.NULL)
        .put("hold_from_enqueue", DurationSummary.of(holdNs)?.toJson() ?: JSONObject.NULL)
        .put("queue_wait", DurationSummary.of(queueWaitNs)?.toJson() ?: JSONObject.NULL)
        .put("fsync_ms", syncNs?.let { it / NANOS_PER_MILLI } ?: JSONObject.NULL)
        .put("failure", failure ?: JSONObject.NULL)

    private companion object {
        const val POLL_TIMEOUT_MS = 50L
        const val NANOS_PER_MILLI = 1_000_000.0
    }
}
