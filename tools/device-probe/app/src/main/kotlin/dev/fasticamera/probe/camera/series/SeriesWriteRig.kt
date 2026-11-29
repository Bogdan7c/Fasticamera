package dev.fasticamera.probe.camera.series

import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CaptureFailure
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.ImageReader
import android.os.Handler
import android.view.Surface
import dev.fasticamera.probe.camera.CameraSessionRunner
import dev.fasticamera.probe.camera.dual.LegRecorder
import dev.fasticamera.probe.camera.shading.FocusCapabilities
import dev.fasticamera.probe.camera.shading.ShadingRig
import dev.fasticamera.probe.camera.shading.ShadingRequestFactory
import org.json.JSONObject
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * Камера в продуктовой конфигурации режима (RAW10 + пустой YUV для 3A, ключи CamX — как в `shading`),
 * но с флагами буфера «GPU + чтение процессором», как будет у сборки-рекордера.
 *
 * Кадры до [beginRecording] сразу возвращаются камере (прогрев AE). После — ставятся в [queue];
 * не влез — картинка закрывается и считается пропуском по переполнению (с меткой первого пропуска).
 */
class SeriesWriteRig(
    private val options: SeriesWriteOptions,
    private val focus: FocusCapabilities,
    private val runner: CameraSessionRunner,
    private val cameraHandler: Handler,
    private val imageHandler: Handler,
    private val timeoutMs: Long,
    /** Запрашивать ли данные OIS — решает сценарий по характеристикам и [OisRequest]. */
    private val requestOisData: Boolean,
) {
    val queue = ArrayBlockingQueue<QueuedFrame>(options.queueDepth)
    val ois = OisObservations()

    private val rawReader: ImageReader = options.mode.rawLeg().let { leg ->
        ImageReader.newInstance(leg.width, leg.height, leg.format.imageFormat, options.maxImages, options.usage.usage)
    }
    private val companion = LegRecorder(options.mode.companionLeg(), imageHandler, discardFrames = true)

    private val recording = AtomicBoolean(false)
    private val recordingStartedAtNs = AtomicLong(0)
    private val framesOffered = AtomicInteger(0)
    private val droppedQueueFull = AtomicInteger(0)
    private val firstDropAfterStartNs = AtomicLong(NO_DROP)
    private val acquireErrors = AtomicInteger(0)
    private val captureFailures = AtomicInteger(0)
    private val buffersLost = AtomicInteger(0)

    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null

    fun start(characteristics: CameraCharacteristics) {
        rawReader.setOnImageAvailableListener({ reader -> offerImage(reader) }, imageHandler)
        val opened = runner.open(options.mode.cameraId, timeoutMs)
        check(opened is CameraSessionRunner.OpenOutcome.Opened) { "камера ${options.mode.cameraId} не открылась: ${opened.toJson()}" }
        device = opened.device
        val factory = ShadingRequestFactory(options.mode, focus, characteristics, ::applyOisDataMode)
        val outputs = listOf(OutputConfiguration(rawReader.surface), OutputConfiguration(companion.surface))
        val sessionParameters = factory.build(opened.device, emptyList(), ShadingRig.WARMUP_CONTROLS, GENERATION)
        val configured = runner.createSession(opened.device, outputs, SessionConfiguration.SESSION_REGULAR, sessionParameters, timeoutMs)
        check(configured is CameraSessionRunner.SessionOutcome.Configured) { "сессия не создана: ${configured.toJson()}" }
        session = configured.session
        val request = factory.build(opened.device, listOf(rawReader.surface), ShadingRig.WARMUP_CONTROLS, GENERATION)
        configured.session.setRepeatingRequest(request, resultCallback, cameraHandler)
    }

    private fun applyOisDataMode(builder: CaptureRequest.Builder) {
        if (requestOisData) {
            builder.set(CaptureRequest.STATISTICS_OIS_DATA_MODE, CaptureRequest.STATISTICS_OIS_DATA_MODE_ON)
        }
    }

    /** С этого момента кадры идут в очередь записи. */
    fun beginRecording() {
        recordingStartedAtNs.set(System.nanoTime())
        recording.set(true)
    }

    /** Кадры снова возвращаются камере сразу; уже стоящие в очереди дописывает поток записи. */
    fun endRecording() {
        recording.set(false)
    }

    private fun offerImage(reader: ImageReader) {
        val image = try {
            reader.acquireNextImage()
        } catch (_: IllegalStateException) {
            // maxImages исчерпан: поток записи держит все буферы — считаем, не глотаем.
            acquireErrors.incrementAndGet()
            null
        } ?: return
        if (!recording.get()) {
            image.close()
            return
        }
        framesOffered.incrementAndGet()
        if (!queue.offer(QueuedFrame(image, System.nanoTime()))) {
            image.close()
            droppedQueueFull.incrementAndGet()
            firstDropAfterStartNs.compareAndSet(NO_DROP, System.nanoTime() - recordingStartedAtNs.get())
        }
    }

    private val resultCallback = object : CameraCaptureSession.CaptureCallback() {
        override fun onCaptureCompleted(session: CameraCaptureSession, request: CaptureRequest, result: TotalCaptureResult) {
            val timestampNs = result.get(CaptureResult.SENSOR_TIMESTAMP) ?: return
            val samples = result.get(CaptureResult.STATISTICS_OIS_SAMPLES)
                ?.map { OisPoint(it.timestamp, it.xshift, it.yshift) }
                .orEmpty()
            ois.record(
                timestampNs,
                result.get(CaptureResult.LENS_OPTICAL_STABILIZATION_MODE),
                result.get(CaptureResult.STATISTICS_OIS_DATA_MODE),
                samples,
            )
        }

        override fun onCaptureFailed(session: CameraCaptureSession, request: CaptureRequest, failure: CaptureFailure) {
            captureFailures.incrementAndGet()
        }

        override fun onCaptureBufferLost(session: CameraCaptureSession, request: CaptureRequest, target: Surface, frameNumber: Long) {
            buffersLost.incrementAndGet()
        }
    }

    fun countersJson(): JSONObject = JSONObject()
        .put("max_images", options.maxImages)
        .put("frames_offered", framesOffered.get())
        .put("dropped_queue_full", droppedQueueFull.get())
        .put(
            "first_drop_after_start_ms",
            firstDropAfterStartNs.get().takeIf { it != NO_DROP }?.let { it / NANOS_PER_MILLI } ?: JSONObject.NULL,
        )
        .put("acquire_errors", acquireErrors.get())
        .put("capture_failures", captureFailures.get())
        .put("buffers_lost", buffersLost.get())

    /** Полная остановка; безопасно после частичного старта. Кадры в очереди закрывает поток записи. */
    fun close() {
        recording.set(false)
        session?.let { activeSession ->
            try {
                activeSession.stopRepeating()
            } catch (_: Exception) {
                // Сессия могла умереть вместе с устройством; закрыть её всё равно нужно.
            }
            activeSession.close()
        }
        session = null
        device?.close()
        device = null
        generateSequence { queue.poll() }.forEach { it.image.close() }
        rawReader.close()
        companion.close()
    }

    private companion object {
        const val NO_DROP = -1L
        const val GENERATION = 0
        const val NANOS_PER_MILLI = 1_000_000.0
    }
}
