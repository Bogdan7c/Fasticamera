package dev.fasticamera.probe

import dev.fasticamera.probe.camera.series.DurationSummary
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DurationSummaryTest {
    @Test
    fun emptyListHasNoSummary() {
        assertNull(DurationSummary.of(emptyList()))
    }

    @Test
    fun percentilesUseNearestRankAndMillis() {
        // 20 значений: 1..19 мс и одна остановка 100 мс — p95 = 19-е значение, max = остановка.
        val durations = (1L..19L).map { it * 1_000_000L } + 100_000_000L
        val summary = DurationSummary.of(durations)!!
        assertEquals(20, summary.count)
        assertEquals(10.0, summary.p50Ms, 1e-9)
        assertEquals(19.0, summary.p95Ms, 1e-9)
        assertEquals(100.0, summary.maxMs, 1e-9)
        assertEquals(290.0, summary.totalMs, 1e-9)
    }
}
