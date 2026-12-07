package dev.fasticamera.probe.camera.ois

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureFailure
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.Image
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.util.Range
import android.view.Surface
import dev.fasticamera.probe.NativeBridge
import dev.fasticamera.probe.NativeJson
import dev.fasticamera.probe.camera.CameraSessionRunner
import dev.fasticamera.probe.camera.FrameTimingStats
import dev.fasticamera.probe.camera.Raw10Pixels
import dev.fasticamera.probe.camera.RawPassport
import dev.fasticamera.probe.camera.dual.BayerChannel
import dev.fasticamera.probe.camera.dual.CurrentSampler
import dev.fasticamera.probe.camera.dual.GreenLayout
import dev.fasticamera.probe.camera.dual.GreenPlane
import dev.fasticamera.probe.camera.dual.LegRecorder
import dev.fasticamera.probe.camera.dual.PixelRegion
import dev.fasticamera.probe.camera.dual.SampleSummary
import dev.fasticamera.probe.camera.dual.SensorOptics
import dev.fasticamera.probe.camera.shading.ShadingMode
import dev.fasticamera.probe.platform.ThermalSnapshot
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedOutputStream
import java.io.BufferedWriter
import java.io.File
import java.io.FileOutputStream
import java.io.FileWriter
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

enum class OisRequestMode(val wireName: String, val androidMode: Int?) {
    UNSET("unset", null),
    OFF("off", CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_OFF),
    ON("on", CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON),
    ;

    companion object {
        fun fromWire(raw: String): OisRequestMode = entries.firstOrNull { it.wireName == raw.lowercase() }
            ?: throw IllegalArgumentException("неизвестный ois '$raw' (off|on|unset)")
    }
}

data class OisMotionConfig(
    val mode: ShadingMode,
    val ois: OisRequestMode,
    val seconds: Int,
    val warmupMs: Long,
    val exposureNs: Long,
    val iso: Int,
    val frameDurationNs: Long,
    val cropSize: Int,
    val downsample: Int,
)

/**
 * Эксперимент 1: одновременная запись зелёных патчей камеры (продуктовая конфигурация с заданным
 * `LENS_OPTICAL_STABILIZATION_MODE`) и 400 Гц гироскопа в одной шкале `CLOCK_BOOTTIME`.
 * Сохраняет в `files/ois/<runId>/` файлы `meta.json`, `gyro.jsonl`, `frames.jsonl`, `patches.f32`.
 */
class OisMotionExperiment(
    private val appContext: Context,
    private val runner: CameraSessionRunner,
    private val cameraHandler: Handler,
    private val imageHandler: Handler,
    private val runId: String,
) {
    fun runMotionCapture(config: OisMotionConfig): JSONObject {
        val outDir = File(File(appContext.filesDir, "ois"), runId).apply { mkdirs() }
        val cameraManager = checkNotNull(appContext.getSystemService(CameraManager::class.java)) { "нет CameraManager" }
        val characteristics = cameraManager.getCameraCharacteristics(config.mode.cameraId)
        val optics = SensorOptics.fromCharacteristics(config.mode.cameraId, characteristics)
        val greens = GreenLayout(
            optics.readoutIndexOf(BayerChannel.GR),
            optics.readoutIndexOf(BayerChannel.GB),
        )
        val activeHeight = if (config.mode == ShadingMode.MAIN_16_9) 2304 else config.mode.bufferHeight
        val region = centeredCrop(config.mode.bufferWidth, activeHeight, config.cropSize)
        val outWidth = region.width / config.downsample
        val outHeight = region.height / config.downsample

        val gyroThread = HandlerThread("probe-ois-gyro").apply { start() }
        val gyroHandler = Handler(gyroThread.looper)
        val sensorManager = checkNotNull(appContext.getSystemService(SensorManager::class.java)) { "нет SensorManager" }
        val gyroSensor = checkNotNull(sensorManager.getDefaultSensor(Sensor.TYPE_GYROSCOPE)) { "нет гироскопа" }

        val rawReader = ImageReader.newInstance(
            config.mode.bufferWidth,
            config.mode.bufferHeight,
            config.mode.rawLeg().format.imageFormat,
            READER_MAX_IMAGES,
        )
        val companion = LegRecorder(config.mode.companionLeg(), imageHandler, discardFrames = true)

        val recording = AtomicBoolean(false)
        val imageQueue = ArrayBlockingQueue<Image>(IMAGE_QUEUE_CAPACITY)
        val droppedBusy = AtomicInteger(0)
        val acquireErrors = AtomicInteger(0)
        val captureFailures = AtomicInteger(0)
        val buffersLost = AtomicInteger(0)

        val resultMap = ConcurrentHashMap<Long, OisResultMeta>()
        val resultTimestamps = ArrayList<Long>()
        val oisEchoCounts = ConcurrentHashMap<String, AtomicInteger>()

        val gyroTimestamps = ArrayList<Long>(config.seconds * 450)
        val gyroWriter = BufferedWriter(FileWriter(File(outDir, "gyro.jsonl")))
        val framesWriter = BufferedWriter(FileWriter(File(outDir, "frames.jsonl")))
        val patchesStream = BufferedOutputStream(FileOutputStream(File(outDir, "patches.f32")))

        val gyroListener = object : SensorEventListener {
            override fun onSensorChanged(event: SensorEvent) {
                if (!recording.get()) return
                synchronized(gyroTimestamps) {
                    gyroTimestamps += event.timestamp
                    gyroWriter.write(
                        "{\"t\":${event.timestamp},\"wx\":${event.values[0]},\"wy\":${event.values[1]},\"wz\":${event.values[2]}}\n",
                    )
                }
            }

            override fun onAccuracyChanged(sensor: Sensor, accuracy: Int) = Unit
        }

        val capturedFrames = ArrayList<Long>()
        val workerExecutor = Executors.newSingleThreadExecutor()
        val workerStop = AtomicBoolean(false)
        val workerFuture = workerExecutor.submit {
            val defaultBlack = optics.blackLevelByReadoutIndex.map { it.toDouble() }.toDoubleArray()
            while (!workerStop.get() || imageQueue.isNotEmpty()) {
                val image = imageQueue.poll(50, TimeUnit.MILLISECONDS) ?: continue
                try {
                    val ts = image.timestamp
                    val plane = image.planes[0]
                    val green = GreenPlane.extract(
                        plane.buffer,
                        plane.rowStride,
                        region,
                        greens,
                        defaultBlack,
                        optics.whiteLevel,
                        config.downsample,
                    )
                    patchesStream.write(green.toLittleEndianBytes())
                    val meta = resultMap.remove(ts)
                    val idx = capturedFrames.size
                    capturedFrames += ts
                    val line = JSONObject()
                        .put("idx", idx)
                        .put("t", ts)
                        .put("ois_echo", meta?.oisMode ?: JSONObject.NULL)
                        .put("exp_ns", meta?.exposureNs ?: JSONObject.NULL)
                        .put("iso", meta?.iso ?: JSONObject.NULL)
                        .put("focus_diopt", meta?.focusDiopters ?: JSONObject.NULL)
                        .put("clipped", green.clippedFraction)
                        .put("mean", green.meanLevel)
                    framesWriter.write(line.toString())
                    framesWriter.newLine()
                } finally {
                    image.close()
                }
            }
        }

        rawReader.setOnImageAvailableListener({ reader ->
            val image = try {
                reader.acquireNextImage()
            } catch (_: IllegalStateException) {
                acquireErrors.incrementAndGet()
                null
            } ?: return@setOnImageAvailableListener
            if (!recording.get()) {
                image.close()
                return@setOnImageAvailableListener
            }
            if (!imageQueue.offer(image)) {
                image.close()
                droppedBusy.incrementAndGet()
            }
        }, imageHandler)

        val captureCallback = object : CameraCaptureSession.CaptureCallback() {
            override fun onCaptureCompleted(session: CameraCaptureSession, request: CaptureRequest, result: TotalCaptureResult) {
                val ts = result.get(CaptureResult.SENSOR_TIMESTAMP) ?: return
                val oisEcho = result.get(CaptureResult.LENS_OPTICAL_STABILIZATION_MODE)
                oisEchoCounts.getOrPut(oisEcho?.toString() ?: "null") { AtomicInteger(0) }.incrementAndGet()
                if (recording.get()) {
                    synchronized(resultTimestamps) { resultTimestamps += ts }
                    resultMap[ts] = OisResultMeta(
                        oisMode = oisEcho,
                        exposureNs = result.get(CaptureResult.SENSOR_EXPOSURE_TIME),
                        iso = result.get(CaptureResult.SENSOR_SENSITIVITY),
                        focusDiopters = result.get(CaptureResult.LENS_FOCUS_DISTANCE),
                    )
                }
            }

            override fun onCaptureFailed(session: CameraCaptureSession, request: CaptureRequest, failure: CaptureFailure) {
                captureFailures.incrementAndGet()
            }

            override fun onCaptureBufferLost(session: CameraCaptureSession, request: CaptureRequest, target: Surface, frameNumber: Long) {
                buffersLost.incrementAndGet()
            }
        }

        var device: CameraDevice? = null
        var session: CameraCaptureSession? = null
        val thermalBefore = ThermalSnapshot.capture(appContext)
        try {
            val opened = runner.open(config.mode.cameraId, OPEN_TIMEOUT_MS)
            check(opened is CameraSessionRunner.OpenOutcome.Opened) { "камера не открылась: ${opened.toJson()}" }
            device = opened.device
            val outputs = listOf(OutputConfiguration(rawReader.surface), OutputConfiguration(companion.surface))
            val sessionParams = buildRequest(opened.device, emptyList(), config, characteristics)
            val configured = runner.createSession(opened.device, outputs, SessionConfiguration.SESSION_REGULAR, sessionParams, OPEN_TIMEOUT_MS)
            check(configured is CameraSessionRunner.SessionOutcome.Configured) { "сессия не создана: ${configured.toJson()}" }
            session = configured.session
            val req = buildRequest(opened.device, listOf(rawReader.surface), config, characteristics)
            configured.session.setRepeatingRequest(req, captureCallback, cameraHandler)

            Thread.sleep(config.warmupMs)
            sensorManager.registerListener(gyroListener, gyroSensor, GYRO_PERIOD_US, gyroHandler)
            recording.set(true)
            Thread.sleep(config.seconds * 1_000L)
            recording.set(false)
            sensorManager.unregisterListener(gyroListener)
        } finally {
            recording.set(false)
            runCatching { session?.stopRepeating() }
            runCatching { session?.close() }
            runCatching { device?.close() }
            workerStop.set(true)
            workerFuture.get(10, TimeUnit.SECONDS)
            workerExecutor.shutdownNow()
            runCatching { rawReader.close() }
            runCatching { companion.close() }
            runCatching { gyroWriter.close() }
            runCatching { framesWriter.close() }
            runCatching { patchesStream.close() }
            gyroThread.quitSafely()
        }

        val thermalAfter = ThermalSnapshot.capture(appContext)
        val availOis = characteristics.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)?.toList() ?: emptyList()
        val metaJson = JSONObject()
            .put("run_id", runId)
            .put("mode", config.mode.wireName)
            .put("camera_id", config.mode.cameraId)
            .put("ois_requested", config.ois.wireName)
            .put("available_ois_modes", JSONArray(availOis))
            .put("ois_echo_counts", JSONObject(oisEchoCounts.mapValues { it.value.get() } as Map<*, *>))
            .put("exposure_ns", config.exposureNs)
            .put("iso", config.iso)
            .put("frame_duration_ns", config.frameDurationNs)
            .put("optics", optics.toJson(config.mode.bufferWidth))
            .put("crop_region", JSONArray(listOf(region.left, region.top, region.width, region.height)))
            .put("downsample", config.downsample)
            .put("patch_width", outWidth)
            .put("patch_height", outHeight)
            .put("frames_written", capturedFrames.size)
            .put("image_timing", FrameTimingStats.compute(capturedFrames).toJson())
            .put("result_timing", FrameTimingStats.compute(resultTimestamps).toJson())
            .put("gyro_timing", FrameTimingStats.compute(gyroTimestamps).toJson())
            .put("gyro_samples", gyroTimestamps.size)
            .put("dropped_busy", droppedBusy.get())
            .put("acquire_errors", acquireErrors.get())
            .put("capture_failures", captureFailures.get())
            .put("buffers_lost", buffersLost.get())
            .put("thermal_before", thermalBefore)
            .put("thermal_after", thermalAfter)
            .put("ois_dir", "ois/$runId")
        File(outDir, "meta.json").writeText(metaJson.toString(2))
        return metaJson
    }

    /**
     * Сравнивает активные строки RAW10 `4:3@60` (`main43`) vs `16:9@60` (`main169`),
     * а при работе от батареи делает короткий ABBA-замер тока (в т.ч. с параллельным 4K60 HEVC кодером).
     */
    fun runAspectCompare(abbaSeconds: Int, withEncoder: Boolean): JSONObject {
        val activeRows = JSONObject()
            .put("main43", probeActiveRows(ShadingMode.MAIN_4_3))
            .put("main169", probeActiveRows(ShadingMode.MAIN_16_9))

        val samplerCheck = CurrentSampler(appContext)
        val abba = if (!samplerCheck.isOnBattery) {
            JSONObject().put("skipped", "телефон на зарядке")
        } else {
            runAspectAbba(abbaSeconds, withEncoder)
        }
        return JSONObject()
            .put("active_rows", activeRows)
            .put("abba_power_43_vs_169", abba)
    }

    private fun probeActiveRows(mode: ShadingMode): JSONObject {
        val cameraManager = checkNotNull(appContext.getSystemService(CameraManager::class.java))
        val characteristics = cameraManager.getCameraCharacteristics(mode.cameraId)
        val reader = ImageReader.newInstance(mode.bufferWidth, mode.bufferHeight, mode.rawLeg().format.imageFormat, 4)
        val companion = LegRecorder(mode.companionLeg(), imageHandler, discardFrames = true)
        val queue = ArrayBlockingQueue<Image>(1)
        reader.setOnImageAvailableListener({ r ->
            val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
            if (!queue.offer(img)) img.close()
        }, imageHandler)

        var device: CameraDevice? = null
        var session: CameraCaptureSession? = null
        var firstNonZeroRow: Int? = null
        var lastNonZeroRow: Int? = null
        var sampledCount = 0
        try {
            val opened = runner.open(mode.cameraId, OPEN_TIMEOUT_MS)
            check(opened is CameraSessionRunner.OpenOutcome.Opened) { "open failed: ${opened.toJson()}" }
            device = opened.device
            val cfg = OisMotionConfig(mode, OisRequestMode.ON, 1, 500, 8_000_000L, 400, 16_666_667L, 1024, 4)
            val sessionParams = buildRequest(opened.device, emptyList(), cfg, characteristics)
            val configured = runner.createSession(
                opened.device,
                listOf(OutputConfiguration(reader.surface), OutputConfiguration(companion.surface)),
                SessionConfiguration.SESSION_REGULAR,
                sessionParams,
                OPEN_TIMEOUT_MS,
            )
            check(configured is CameraSessionRunner.SessionOutcome.Configured) { "session failed: ${configured.toJson()}" }
            session = configured.session
            val req = buildRequest(opened.device, listOf(reader.surface), cfg, characteristics)
            configured.session.setRepeatingRequest(req, object : CameraCaptureSession.CaptureCallback() {}, cameraHandler)

            repeat(12) {
                val img = queue.poll(1500, TimeUnit.MILLISECONDS) ?: return@repeat
                try {
                    sampledCount += 1
                    if (sampledCount == 10) {
                        val plane = img.planes[0]
                        val buf = plane.buffer
                        val stride = plane.rowStride
                        for (y in 0 until mode.bufferHeight step 16) {
                            var maxPx = 0
                            for (x in 0 until mode.bufferWidth step 128) {
                                val v = Raw10Pixels.read(buf, stride, x, y)
                                if (v > maxPx) maxPx = v
                            }
                            if (maxPx > 0) {
                                if (firstNonZeroRow == null) firstNonZeroRow = y
                                lastNonZeroRow = y
                            }
                        }
                    }
                } finally {
                    img.close()
                }
            }
        } finally {
            runCatching { session?.stopRepeating() }
            runCatching { session?.close() }
            runCatching { device?.close() }
            generateSequence { queue.poll() }.forEach(Image::close)
            runCatching { reader.close() }
            runCatching { companion.close() }
        }
        return JSONObject()
            .put("buffer_width", mode.bufferWidth)
            .put("buffer_height", mode.bufferHeight)
            .put("first_non_zero_row_step16", firstNonZeroRow ?: JSONObject.NULL)
            .put("last_non_zero_row_step16", lastNonZeroRow ?: JSONObject.NULL)
    }

    private fun runAspectAbba(windowSeconds: Int, withEncoder: Boolean): JSONObject {
        val order = "ABBA"
        val windows = JSONArray()
        val medians = mapOf('A' to ArrayList<Double>(), 'B' to ArrayList<Double>())
        for ((idx, kind) in order.withIndex()) {
            val mode = if (kind == 'A') ShadingMode.MAIN_4_3 else ShadingMode.MAIN_16_9
            val sampler = CurrentSampler(appContext, CurrentSampler.Source.NOW)
            val cameraManager = checkNotNull(appContext.getSystemService(CameraManager::class.java))
            val characteristics = cameraManager.getCameraCharacteristics(mode.cameraId)
            val reader = ImageReader.newInstance(mode.bufferWidth, mode.bufferHeight, mode.rawLeg().format.imageFormat, 6)
            val companion = LegRecorder(mode.companionLeg(), imageHandler, discardFrames = true)
            val frames = AtomicInteger(0)
            reader.setOnImageAvailableListener({ r ->
                r.acquireNextImage()?.use { frames.incrementAndGet() }
            }, imageHandler)

            var encoder: MediaCodec? = null
            var encoderSurface: Surface? = null
            var encoderFuture: java.util.concurrent.Future<String>? = null
            val encoderExec = if (withEncoder) Executors.newFixedThreadPool(2) else null

            var device: CameraDevice? = null
            var session: CameraCaptureSession? = null
            try {
                if (withEncoder && encoderExec != null) {
                    val codec = MediaCodec.createByCodecName("c2.qti.hevc.encoder")
                    encoder = codec
                    val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_HEVC, 3840, 2160).apply {
                        setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                        setInteger(MediaFormat.KEY_BIT_RATE, 40_000_000)
                        setInteger(MediaFormat.KEY_FRAME_RATE, 60)
                        setInteger(MediaFormat.KEY_OPERATING_RATE, 60)
                        setInteger(MediaFormat.KEY_PRIORITY, 0)
                        setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
                    }
                    codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    val surf = codec.createInputSurface()
                    encoderSurface = surf
                    codec.start()
                    encoderExec.submit {
                        val info = MediaCodec.BufferInfo()
                        while (!Thread.currentThread().isInterrupted) {
                            val outIdx = runCatching { codec.dequeueOutputBuffer(info, 10_000) }.getOrElse { break }
                            if (outIdx >= 0) {
                                codec.releaseOutputBuffer(outIdx, false)
                                if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
                            }
                        }
                    }
                    encoderFuture = encoderExec.submit<String> {
                        NativeJson.call {
                            NativeBridge.codecSurfaceRenderTestEx(surf, 3840, 2160, (windowSeconds + 3) * 60, 16_666_667L, false, 0, 1)
                        }.toString()
                    }
                }
                val opened = runner.open(mode.cameraId, OPEN_TIMEOUT_MS)
                check(opened is CameraSessionRunner.OpenOutcome.Opened)
                device = opened.device
                val cfg = OisMotionConfig(mode, OisRequestMode.ON, windowSeconds, 500, 8_000_000L, 400, 16_666_667L, 1024, 4)
                val sessionParams = buildRequest(opened.device, emptyList(), cfg, characteristics)
                val configured = runner.createSession(
                    opened.device,
                    listOf(OutputConfiguration(reader.surface), OutputConfiguration(companion.surface)),
                    SessionConfiguration.SESSION_REGULAR,
                    sessionParams,
                    OPEN_TIMEOUT_MS,
                )
                check(configured is CameraSessionRunner.SessionOutcome.Configured)
                session = configured.session
                val req = buildRequest(opened.device, listOf(reader.surface), cfg, characteristics)
                configured.session.setRepeatingRequest(req, object : CameraCaptureSession.CaptureCallback() {}, cameraHandler)
                Thread.sleep(2_000L)
                repeat(windowSeconds) {
                    sampler.sample()
                    Thread.sleep(1_000L)
                }
            } finally {
                runCatching { session?.stopRepeating() }
                runCatching { session?.close() }
                runCatching { device?.close() }
                runCatching { reader.close() }
                runCatching { companion.close() }
                runCatching { encoder?.signalEndOfInputStream() }
                runCatching { encoderFuture?.get(5, TimeUnit.SECONDS) }
                encoderExec?.shutdownNow()
                runCatching { encoder?.stop() }
                runCatching { encoder?.release() }
                runCatching { encoderSurface?.release() }
            }
            val med = sampler.medianOrNull()
            if (med != null) medians.getValue(kind) += med
            windows.put(
                JSONObject()
                    .put("index", idx)
                    .put("kind", kind.toString())
                    .put("mode", mode.wireName)
                    .put("frames", frames.get())
                    .put("current", sampler.toJson()),
            )
            Thread.sleep(2_000L)
        }
        val aMean = medians.getValue('A').takeIf { it.isNotEmpty() }?.average()
        val bMean = medians.getValue('B').takeIf { it.isNotEmpty() }?.average()
        return JSONObject()
            .put("order", order)
            .put("with_encoder", withEncoder)
            .put("windows", windows)
            .put("main43_summary", SampleSummary.toJsonOrNull(medians.getValue('A')))
            .put("main169_summary", SampleSummary.toJsonOrNull(medians.getValue('B')))
            .put("main43_minus_main169_ma", if (aMean != null && bMean != null) aMean - bMean else JSONObject.NULL)
    }

    private fun buildRequest(
        device: CameraDevice,
        targets: List<Surface>,
        config: OisMotionConfig,
        characteristics: CameraCharacteristics,
    ): CaptureRequest {
        val builder = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
        targets.forEach(builder::addTarget)
        config.mode.aeTargetFps?.let { fps ->
            builder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, Range(fps, fps))
        }
        builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
        builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, config.exposureNs)
        builder.set(CaptureRequest.SENSOR_SENSITIVITY, config.iso)
        builder.set(CaptureRequest.SENSOR_FRAME_DURATION, config.frameDurationNs)
        RawPassport.applyCleanRawControls(builder)
        val afModes = characteristics.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES)
        if (afModes?.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO) == true) {
            builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
        }
        config.ois.androidMode?.let { oisMode ->
            builder.set(CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE, oisMode)
        }
        config.mode.vendorKeys().forEach { key -> key.applyTo(builder) }
        return builder.build()
    }

    private data class OisResultMeta(
        val oisMode: Int?,
        val exposureNs: Long?,
        val iso: Int?,
        val focusDiopters: Float?,
    )

    companion object {
        private const val OPEN_TIMEOUT_MS = 5_000L
        private const val READER_MAX_IMAGES = 10
        private const val IMAGE_QUEUE_CAPACITY = 8
        private const val GYRO_PERIOD_US = 2_500

        /** Вырезает чётный квадрат [cropSize]×[cropSize] вокруг центра активной области. */
        fun centeredCrop(width: Int, height: Int, cropSize: Int): PixelRegion {
            val side = cropSize.coerceAtMost(minOf(width, height)) and 1.inv()
            val left = ((width - side) / 2) and 1.inv()
            val top = ((height - side) / 2) and 1.inv()
            return PixelRegion(left, top, side, side)
        }
    }
}
