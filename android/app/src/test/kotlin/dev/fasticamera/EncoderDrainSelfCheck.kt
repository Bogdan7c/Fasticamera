package dev.fasticamera

/*
 * Самопроверка чистой логики замера слива кодера и развязанной записи пакетов (без Android и без JUnit).
 *
 * Зачем так: в проекте нет тестовой библиотеки для Kotlin, а новая зависимость — решение владельца. Логика
 * (`EncoderDrainTiming`, `DurationHistogram`, `DecoupledPacketWriter`, `EncoderExperiment`) намеренно не знает про
 * Android, поэтому её можно скомпилировать и запустить обычной JVM: `scripts/kotlin-self-check.sh`.
 * Каждая проверка сверяет результат (число, порядок, флаги, отказ), а не факт вызова: сломанная логика роняет её.
 * Gradle сборку приложения этот файл не затрагивает (каталог `src/test` в `assemble*` не собирается).
 */

import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

private var failures = 0
private var checks = 0

private fun check(condition: Boolean, message: String) {
    checks += 1
    if (!condition) {
        failures += 1
        println("FAIL: $message")
    }
}

private fun <T> checkEq(expected: T, actual: T, message: String) = check(expected == actual, "$message: ожидалось $expected, получено $actual")

private fun bufferOf(vararg values: Int): ByteBuffer = ByteBuffer.wrap(ByteArray(values.size) { values[it].toByte() })

private class Written(val ptsUs: Long, val flags: Int, val bytes: List<Byte>)

fun main() {
    histogram()
    timing()
    muxerAccess()
    writerOrderFlagsAndFlush()
    writerGrowsSlotsAndNeverLosesPackets()
    writerWaitsWhenFull()
    writerFailureReachesTheFailurePathAndStopsSubmit()
    writerAbortReleasesAWaitingProducer()
    experiment()
    println("checks=$checks failures=$failures")
    if (failures > 0) System.exit(1)
}

private fun histogram() {
    val empty = DurationHistogram()
    checkEq(0L, empty.percentileUs(0.5), "пустая гистограмма: p50")
    checkEq(0L, empty.maxUs, "пустая гистограмма: max")

    val h = DurationHistogram()
    repeat(10) { h.record(100) }
    h.record(20_000)
    checkEq(11L, h.count, "count")
    checkEq(10 * 100L + 20_000L, h.sumUs, "sum")
    checkEq(20_000L, h.maxUs, "max")
    checkEq(100L, h.percentileUs(0.50), "p50 в корзине ≤100")
    checkEq(20_000L, h.percentileUs(0.95), "p95 попадает на выброс и не выше max")
    checkEq(20_000L, h.percentileUs(1.0), "p100 = max")

    // Переполнение корзин: значение выше последней границы — точный максимум, а не граница.
    val over = DurationHistogram()
    over.record(5_000_000)
    checkEq(5_000_000L, over.percentileUs(0.5), "переполнение: перцентиль = max")
    checkEq(5_000_000L, over.maxUs, "переполнение: max")

    // Отрицательное измерение — ноль, сумма не портится.
    val negative = DurationHistogram()
    negative.record(-5)
    negative.record(40)
    checkEq(40L, negative.sumUs, "отрицательное не портит сумму")
    checkEq(2L, negative.count, "отрицательное считается измерением")

    // Перцентиль не бывает выше границы своей корзины, даже если max выше (корзина ≤1000 при max 900 -> 900).
    val tail = DurationHistogram()
    repeat(99) { tail.record(40) }
    tail.record(900)
    checkEq(50L, tail.percentileUs(0.5), "p50 99 малых")
    checkEq(50L, tail.percentileUs(0.99), "p99: 99-й элемент ещё малый")
    checkEq(900L, tail.percentileUs(1.0), "p100 точный max")
}

private fun timing() {
    val t = EncoderDrainTiming()
    val ms = 1_000_000L
    // Пакет 1: ожидание и интервал не пишутся (ждал старта съёмки).
    t.recordPacketDequeued(waitStartNs = 0, dequeuedAtNs = 500 * ms, presentationTimeUs = 1_000_000, nowBoottimeUs = 1_030_000)
    checkEq(1L, t.packets, "пакеты после первого")
    checkEq(0L, t.dequeueWaitUs.count, "первый пакет: ожидание не пишется")
    checkEq(0L, t.packetIntervalUs.count, "первый пакет: интервал не пишется")
    checkEq(1L, t.captureLatencyUs.count, "задержка метки записана")
    checkEq(30_000L, t.captureLatencyUs.maxUs, "задержка метки = now - pts")
    // Пакет 2: через 17 мс, ждал 4 мс.
    t.recordPacketDequeued(waitStartNs = 513 * ms, dequeuedAtNs = 517 * ms, presentationTimeUs = 1_016_667, nowBoottimeUs = 1_040_000)
    checkEq(4_000L, t.dequeueWaitUs.maxUs, "ожидание второго = 4 мс")
    checkEq(17_000L, t.packetIntervalUs.maxUs, "интервал = 17 мс")
    // Пакет 3: простой 120 мс — самый долгий, номер 3.
    t.recordPacketDequeued(waitStartNs = 520 * ms, dequeuedAtNs = 637 * ms, presentationTimeUs = 1_033_333, nowBoottimeUs = 1_100_000)
    checkEq(120_000L, t.longestGapUs, "самый долгий простой")
    checkEq(3L, t.longestGapPacketNumber, "номер пакета после простоя")
    // Пакет 4: метка из другого часового мира — неправдоподобно, считается отдельно и в гистограмму не идёт.
    t.recordPacketDequeued(waitStartNs = 640 * ms, dequeuedAtNs = 650 * ms, presentationTimeUs = 5_000_000_000, nowBoottimeUs = 1_100_000)
    checkEq(1L, t.captureLatencyImplausible, "будущая метка неправдоподобна")
    // Пакет 5: задержка больше предела.
    t.recordPacketDequeued(waitStartNs = 651 * ms, dequeuedAtNs = 655 * ms, presentationTimeUs = 0, nowBoottimeUs = 3_000_000)
    checkEq(2L, t.captureLatencyImplausible, "слишком старая метка неправдоподобна")
    checkEq(3L, t.captureLatencyUs.count, "в гистограмме только правдоподобные")

    t.recordPacketReleased(releaseNs = 200_000, busyNs = 3 * ms)
    checkEq(200L, t.releaseUs.maxUs, "release мкс")
    checkEq(3_000L, t.busyUs.maxUs, "busy мкс")
    t.recordHandoffWait(5 * ms)
    checkEq(1L, t.handoffWaitUs.count, "ожидание очереди учтено")
    t.recordBufferedBeforeMuxerStart()
    t.recordBufferedBeforeMuxerStart()
    t.recordMuxerStartFlush(packets = 7, durationNs = 9 * ms)
    t.video.recordLockWait(300)
    t.video.recordWrite(9_000)
    t.audio.recordLockWait(4_000)

    val line = t.toLogLine("decoupled")
    check(!line.contains('\n'), "строка одна")
    for (key in listOf(
        "mode=decoupled", "packets=5", "longest_gap_us=120000", "longest_gap_packet=3", "dequeue_wait_max_us=117000",
        "interval_max_us=120000", "busy_max_us=3000", "release_max_us=200", "capture_latency_implausible=2",
        "video_lock_wait_max_us=300", "video_write_max_us=9000", "video_write_over_8ms=1", "video_write_over_16ms=0",
        "audio_lock_wait_n=1", "audio_lock_wait_max_us=4000", "audio_write_n=0", "handoff_wait_n=1", "handoff_wait_max_us=5000",
        "buffered_before_start=2", "start_flush_packets=7", "start_flush_max_us=9000",
    )) {
        check(line.contains(" $key"), "в строке есть $key: $line")
    }
}

private fun muxerAccess() {
    val m = MuxerAccessTiming()
    m.recordWrite(8_000)
    checkEq(0L, m.writesOver8Ms, "ровно 8 мс — не дольше")
    m.recordWrite(8_001)
    checkEq(1L, m.writesOver8Ms, "8,001 мс дольше 8")
    checkEq(0L, m.writesOver16Ms, "8,001 не дольше 16")
    m.recordWrite(16_001)
    checkEq(2L, m.writesOver8Ms, "16,001 дольше 8")
    checkEq(1L, m.writesOver16Ms, "16,001 дольше 16")
    checkEq(3L, m.writeUs.count, "три записи")
}

private fun writerOrderFlagsAndFlush() {
    val written = java.util.Collections.synchronizedList(ArrayList<Written>())
    val writer = DecoupledPacketWriter(
        sink = { pts, flags, bytes, size -> written.add(Written(pts, flags, bytes.copyOf(size).toList())) },
        onFailure = { error -> check(false, "неожиданная ошибка записи: $error") },
        slotCount = 4,
        initialSlotBytes = 8,
    )
    writer.submit(bufferOf(1, 2, 3), 3, 100, 1)
    writer.submit(bufferOf(4), 1, 200, 0)
    writer.submit(bufferOf(5, 6), 2, 300, 2)
    // Нулевой пакет с флагом конца потока тоже доходит.
    writer.submit(bufferOf(), 0, 400, 4)
    writer.finishAndAwait()
    checkEq(4, written.size, "после finishAndAwait записано всё")
    checkEq(listOf(100L, 200L, 300L, 400L), written.map { it.ptsUs }, "порядок меток")
    checkEq(listOf(1, 0, 2, 4), written.map { it.flags }, "флаги дошли")
    checkEq(listOf<Byte>(1, 2, 3), written[0].bytes, "байты первого")
    checkEq(listOf<Byte>(5, 6), written[2].bytes, "байты третьего")
    checkEq(emptyList<Byte>(), written[3].bytes, "пустой пакет")
    check(writer.failureOrNull() == null, "ошибки нет")
}

private fun writerGrowsSlotsAndNeverLosesPackets() {
    val written = java.util.Collections.synchronizedList(ArrayList<Written>())
    val writer = DecoupledPacketWriter(
        sink = { pts, flags, bytes, size -> written.add(Written(pts, flags, bytes.copyOf(size).toList())) },
        onFailure = { error -> check(false, "неожиданная ошибка записи: $error") },
        slotCount = 3,
        initialSlotBytes = 4,
    )
    val total = 2_000
    for (index in 0 until total) {
        // Размер растёт и падает: буфер обязан расти вверх и не отдавать чужих байтов прошлого пакета.
        val size = 1 + (index * 37) % 300
        val payload = ByteArray(size) { ((index + it) % 251).toByte() }
        writer.submit(ByteBuffer.wrap(payload), size, index.toLong(), index % 7)
    }
    writer.finishAndAwait()
    checkEq(total, written.size, "ни один пакет не потерян при малой очереди")
    var ordered = true
    var intact = true
    for (index in 0 until total) {
        val packet = written[index]
        if (packet.ptsUs != index.toLong() || packet.flags != index % 7) ordered = false
        val size = 1 + (index * 37) % 300
        if (packet.bytes != List(size) { ((index + it) % 251).toByte() }) intact = false
    }
    check(ordered, "порядок и флаги 2000 пакетов")
    check(intact, "байты 2000 пакетов целы")
}

private fun writerWaitsWhenFull() {
    val gate = CountDownLatch(1)
    val written = AtomicInteger(0)
    val writer = DecoupledPacketWriter(
        sink = { _, _, _, _ ->
            gate.await(5, TimeUnit.SECONDS)
            written.incrementAndGet()
        },
        onFailure = { error -> check(false, "неожиданная ошибка записи: $error") },
        slotCount = 2,
        initialSlotBytes = 8,
    )
    // Первый пакет забирает писатель (и стоит на воротах), второй лежит в очереди — оба буфера заняты.
    val firstWait = writer.submit(bufferOf(1), 1, 1, 0)
    val secondWait = writer.submit(bufferOf(2), 1, 2, 0)
    checkEq(0L, firstWait, "первое место свободно")
    checkEq(0L, secondWait, "второе место свободно")
    val thirdWait = AtomicReference<Long>()
    val producer = Thread { thirdWait.set(writer.submit(bufferOf(3), 1, 3, 0)) }
    producer.start()
    Thread.sleep(100)
    check(producer.isAlive, "третий submit ждёт место, пакет не выброшен и не вернулся сразу")
    gate.countDown()
    producer.join(5_000)
    check(!producer.isAlive, "после освобождения третий submit завершился")
    check((thirdWait.get() ?: 0L) >= 50_000_000L, "время ожидания возвращено вызывающему (>=50 мс), получено ${thirdWait.get()}")
    writer.finishAndAwait()
    checkEq(3, written.get(), "все три пакета записаны, потерь нет")
}

private fun writerFailureReachesTheFailurePathAndStopsSubmit() {
    val failures = java.util.Collections.synchronizedList(ArrayList<Throwable>())
    val sinkCalls = AtomicInteger(0)
    val writer = DecoupledPacketWriter(
        sink = { _, _, _, _ ->
            if (sinkCalls.incrementAndGet() == 2) throw java.io.IOException("ENOSPC: нет места")
        },
        onFailure = { error -> failures.add(error) },
        slotCount = 4,
        initialSlotBytes = 8,
    )
    writer.submit(bufferOf(1), 1, 1, 0)
    writer.submit(bufferOf(2), 1, 2, 0)
    // Ждём, пока писатель упадёт на втором пакете.
    val deadline = System.nanoTime() + 5_000_000_000L
    while (writer.failureOrNull() == null && System.nanoTime() < deadline) Thread.sleep(5)
    check(writer.failureOrNull() is java.io.IOException, "ошибка записи запомнена")
    checkEq(1, failures.size, "onFailure вызван ровно один раз")
    check(failures.firstOrNull()?.message?.contains("ENOSPC") == true, "onFailure получил исходную ошибку")
    var refused: Throwable? = null
    try {
        writer.submit(bufferOf(3), 1, 3, 0)
    } catch (error: IllegalStateException) {
        refused = error
    }
    check(refused != null, "submit после ошибки отказывает")
    check(refused?.cause is java.io.IOException, "причина отказа — исходная ошибка записи")
    writer.finishAndAwait()
    checkEq(2, sinkCalls.get(), "после ошибки пакеты в приёмник не идут")
}

private fun writerAbortReleasesAWaitingProducer() {
    val gate = CountDownLatch(1)
    val writer = DecoupledPacketWriter(
        sink = { _, _, _, _ -> gate.await(5, TimeUnit.SECONDS) },
        onFailure = { },
        slotCount = 1,
        initialSlotBytes = 8,
    )
    writer.submit(bufferOf(1), 1, 1, 0)
    val result = AtomicReference<Throwable?>()
    val producer = Thread {
        try {
            writer.submit(bufferOf(2), 1, 2, 0)
        } catch (error: Throwable) {
            result.set(error)
        }
    }
    producer.start()
    Thread.sleep(100)
    check(producer.isAlive, "производитель ждёт место")
    writer.abort()
    producer.join(5_000)
    check(!producer.isAlive, "abort освободил ожидающего")
    check(result.get() is IllegalStateException, "ожидающий получил отказ, а не повис: ${result.get()}")
    gate.countDown()
}

private fun experiment() {
    checkEq(MuxerWriteMode.INLINE, MuxerWriteMode.fromWireCode(0), "код 0 — inline")
    checkEq(MuxerWriteMode.DECOUPLED, MuxerWriteMode.fromWireCode(1), "код 1 — decoupled")
    var refused = false
    try {
        MuxerWriteMode.fromWireCode(7)
    } catch (_: IllegalArgumentException) {
        refused = true
    }
    check(refused, "неизвестный код режима — отказ")
    val defaults = EncoderExperiment()
    checkEq(EncoderExperiment.MAX_B_FRAMES_NOT_SET, defaults.maxBFrames, "умолчание: B-кадры не заданы")
    checkEq(MuxerWriteMode.INLINE, defaults.muxerWriteMode, "умолчание: inline")
    val zero = EncoderExperiment.fromWire(0, 1)
    checkEq(0, zero.maxBFrames, "ноль остаётся нулём, а не «не задано»")
    checkEq(MuxerWriteMode.DECOUPLED, zero.muxerWriteMode, "режим из кода")
}
