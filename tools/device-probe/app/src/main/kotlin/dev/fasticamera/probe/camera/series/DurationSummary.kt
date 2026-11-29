package dev.fasticamera.probe.camera.series

import org.json.JSONObject

/**
 * Сводка длительностей одной операции над кадрами (запись, контрольная сумма, копия) в миллисекундах.
 *
 * Почему перцентили, а не среднее: запись во флеш идёт ровно, пока страничный кэш принимает данные,
 * и потом встаёт на десятки миллисекунд. Среднее эти остановки размазывает, а p95/max их видно.
 */
data class DurationSummary(
    val count: Int,
    val p50Ms: Double,
    val p95Ms: Double,
    val maxMs: Double,
    val totalMs: Double,
) {
    fun toJson(): JSONObject = JSONObject()
        .put("count", count)
        .put("p50_ms", p50Ms)
        .put("p95_ms", p95Ms)
        .put("max_ms", maxMs)
        .put("total_ms", totalMs)

    companion object {
        private const val NANOS_PER_MILLI = 1_000_000.0
        private const val P50 = 0.50
        private const val P95 = 0.95

        /** Пустой список — отдельный исход (null), а не нули, которые выглядели бы как «мгновенно». */
        fun of(durationsNs: List<Long>): DurationSummary? {
            if (durationsNs.isEmpty()) return null
            val sorted = durationsNs.sorted()
            return DurationSummary(
                count = sorted.size,
                p50Ms = percentile(sorted, P50) / NANOS_PER_MILLI,
                p95Ms = percentile(sorted, P95) / NANOS_PER_MILLI,
                maxMs = sorted.last() / NANOS_PER_MILLI,
                totalMs = sorted.sum() / NANOS_PER_MILLI,
            )
        }

        /** Перцентиль по ближайшему рангу: значение из выборки, без интерполяции. */
        private fun percentile(sorted: List<Long>, fraction: Double): Double {
            val rank = Math.ceil(fraction * sorted.size).toInt().coerceIn(1, sorted.size)
            return sorted[rank - 1].toDouble()
        }
    }
}
