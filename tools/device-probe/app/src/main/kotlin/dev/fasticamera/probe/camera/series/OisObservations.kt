package dev.fasticamera.probe.camera.series

import org.json.JSONArray
import org.json.JSONObject

/**
 * Что камера сообщила о сдвиге линзы оптической стабилизации (OIS) за замер.
 *
 * Отдельно считаются: эхо режима OIS линзы, эхо режима выдачи данных OIS и сами отсчёты
 * (метка времени в шкале `SENSOR_TIMESTAMP` + сдвиг X/Y в пикселях активной области до коррекции).
 * Из этого сессия 04 узнаёт, можно ли видеть движение линзы, или совмещение — только по картинке.
 *
 * Потокобезопасность: пишет только колбэк результатов камеры, читает сценарий после остановки потока;
 * методы синхронизированы, чтобы чтение после остановки видело все записи.
 */
class OisObservations {
    private val lensModeEchoes = HashMap<String, Int>()
    private val dataModeEchoes = HashMap<String, Int>()
    private var resultsSeen = 0
    private var resultsWithSamples = 0
    private val samplesPerFrame = ArrayList<Int>()
    private var minShiftX = Float.POSITIVE_INFINITY
    private var maxShiftX = Float.NEGATIVE_INFINITY
    private var minShiftY = Float.POSITIVE_INFINITY
    private var maxShiftY = Float.NEGATIVE_INFINITY

    /** Смещение отсчётов относительно начала экспозиции кадра (нс): первые и последние, для понимания окна. */
    private val sampleOffsetsFromFrameNs = ArrayList<Long>()
    private var example: JSONObject? = null

    @Synchronized
    fun record(frameTimestampNs: Long, lensMode: Int?, dataMode: Int?, samples: List<OisPoint>) {
        resultsSeen += 1
        lensModeEchoes.merge(lensMode?.toString() ?: "null", 1, Int::plus)
        dataModeEchoes.merge(dataMode?.toString() ?: "null", 1, Int::plus)
        if (samples.isEmpty()) return
        resultsWithSamples += 1
        samplesPerFrame += samples.size
        samples.forEach { point ->
            minShiftX = minOf(minShiftX, point.xShift)
            maxShiftX = maxOf(maxShiftX, point.xShift)
            minShiftY = minOf(minShiftY, point.yShift)
            maxShiftY = maxOf(maxShiftY, point.yShift)
        }
        sampleOffsetsFromFrameNs += samples.first().timestampNs - frameTimestampNs
        sampleOffsetsFromFrameNs += samples.last().timestampNs - frameTimestampNs
        if (example == null) {
            example = JSONObject()
                .put("frame_timestamp_ns", frameTimestampNs)
                .put("samples", JSONArray(samples.map { JSONArray(listOf(it.timestampNs, it.xShift.toDouble(), it.yShift.toDouble())) }))
        }
    }

    @Synchronized
    fun toJson(): JSONObject {
        val report = JSONObject()
            .put("results_seen", resultsSeen)
            .put("results_with_samples", resultsWithSamples)
            .put("lens_mode_echo", JSONObject(lensModeEchoes as Map<*, *>))
            .put("data_mode_echo", JSONObject(dataModeEchoes as Map<*, *>))
        if (samplesPerFrame.isNotEmpty()) {
            report.put("samples_per_frame_min", samplesPerFrame.min())
                .put("samples_per_frame_max", samplesPerFrame.max())
                .put("samples_per_frame_mean", samplesPerFrame.average())
                .put("shift_x_range_px", JSONArray(listOf(minShiftX.toDouble(), maxShiftX.toDouble())))
                .put("shift_y_range_px", JSONArray(listOf(minShiftY.toDouble(), maxShiftY.toDouble())))
                .put("sample_offset_from_frame_ns_range", JSONArray(listOf(sampleOffsetsFromFrameNs.min(), sampleOffsetsFromFrameNs.max())))
                .put("example", example)
        }
        return report
    }
}

/** Один отсчёт OIS: метка в шкале сенсора и сдвиг оптического центра в пикселях. */
data class OisPoint(val timestampNs: Long, val xShift: Float, val yShift: Float)
