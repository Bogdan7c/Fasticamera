package dev.fasticamera.probe.scenario

import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraMetadata
import android.os.StatFs
import dev.fasticamera.probe.camera.FrameTimingStats
import dev.fasticamera.probe.camera.series.FrameSink
import dev.fasticamera.probe.camera.series.OisRequest
import dev.fasticamera.probe.camera.series.SeriesFrameWriter
import dev.fasticamera.probe.camera.series.SeriesWriteOptions
import dev.fasticamera.probe.camera.series.SeriesWriteRig
import dev.fasticamera.probe.camera.shading.ShadingSensorFacts
import dev.fasticamera.probe.platform.ThermalSnapshot
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Замер перед рекордером серий (план `denoise`, сессия 01): держит ли телефон запись RAW10 подряд
 * в продуктовой конфигурации камеры и отдаёт ли камера сдвиг линзы OIS.
 *
 * Один прогон = один режим камеры, один приёмник байт и одни флаги буфера. Сравнение приёмников
 * (none / copy / file) отделяет цену чтения буфера камеры процессором от цены записи во флеш.
 * Файл пишется во внешний каталог приложения (`Android/data/<пакет>/files`) — тот, который adb
 * забирает без `run-as`; с `keep=1` он остаётся на телефоне для проверки `adb pull` / `adb shell rm`.
 */
class SeriesWriteScenario : ProbeScenario {
    override fun run(context: ScenarioContext) {
        val options = SeriesWriteOptions.fromArgs(context.args)
        val characteristics = context.cameraManager.getCameraCharacteristics(options.mode.cameraId)
        val facts = ShadingSensorFacts.read(characteristics)
        val externalDir = checkNotNull(context.appContext.getExternalFilesDir(null)) { "внешний каталог приложения недоступен" }
        val outputFile = File(externalDir, "series-probe/${context.runId}.raw10")
        val oisDeclared = declaredOisDataModes(characteristics)
        val requestOis = when (options.ois) {
            OisRequest.AUTO -> CameraMetadata.STATISTICS_OIS_DATA_MODE_ON in oisDeclared
            OisRequest.FORCE -> true
            OisRequest.OFF -> false
        }
        val report = JSONObject()
            .put("mode", options.mode.wireName)
            .put("sink", options.sink.wireName)
            .put("usage", options.usage.wireName)
            .put("queue_depth", options.queueDepth)
            .put("record_ms", options.recordMs)
            .put("checksum", options.checksum)
            .put("output_file", if (options.sink == FrameSink.FILE) outputFile.absolutePath else JSONObject.NULL)
            .put("ois_declared_data_modes", JSONArray(oisDeclared.toList()))
            .put(
                "ois_declared_lens_modes",
                JSONArray(characteristics.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)?.toList().orEmpty()),
            )
            .put("ois_data_requested", requestOis)
            .put("free_bytes_before", freeBytes(externalDir))
            .put("thermal_before", ThermalSnapshot.capture(context.appContext))

        val rig = SeriesWriteRig(options, facts.focus, context.newSessionRunner(), context.cameraHandler, context.imageHandler, OPEN_TIMEOUT_MS, requestOis)
        val writer = SeriesFrameWriter(rig.queue, options.sink, options.checksum, outputFile.takeIf { options.sink == FrameSink.FILE })
        try {
            rig.start(characteristics)
            Thread.sleep(options.warmupMs)
            writer.start()
            rig.beginRecording()
            Thread.sleep(options.recordMs)
            rig.endRecording()
            report.put("writer_finished", writer.stopAndJoin(WRITER_DRAIN_TIMEOUT_MS))
        } finally {
            rig.close()
        }
        report.put("rig", rig.countersJson())
            .put("writer", writer.toJson())
            .put("timing_of_handled_frames", FrameTimingStats.compute(writer.handledTimestamps()).toJson())
            .put("ois", rig.ois.toJson())
            .put("file_bytes", if (outputFile.exists()) outputFile.length() else JSONObject.NULL)
            .put("free_bytes_after", freeBytes(externalDir))
            .put("thermal_after", ThermalSnapshot.capture(context.appContext))
        if (outputFile.exists() && !options.keepFile) {
            report.put("file_deleted", outputFile.delete())
        }
        context.log.result("series_write", report)
    }

    private fun declaredOisDataModes(characteristics: CameraCharacteristics): IntArray =
        characteristics.get(CameraCharacteristics.STATISTICS_INFO_AVAILABLE_OIS_DATA_MODES) ?: IntArray(0)

    /** Свободное место для приложения в том же разделе, куда пишется серия. */
    private fun freeBytes(directory: File): Long = StatFs(directory.absolutePath).availableBytes

    private companion object {
        const val OPEN_TIMEOUT_MS = 5_000L

        /** Сколько ждать, пока поток записи дочитает очередь после конца замера. */
        const val WRITER_DRAIN_TIMEOUT_MS = 10_000L
    }
}
