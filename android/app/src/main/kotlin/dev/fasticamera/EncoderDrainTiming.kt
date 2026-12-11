package dev.fasticamera

/**
 * Гистограмма длительностей с фиксированными корзинами: копит число, сумму, максимум и перцентили БЕЗ выделения
 * памяти на каждое измерение (массив корзин создаётся один раз).
 *
 * Корзины идут по возрастанию верхних границ [UPPER_BOUNDS_US]; последняя («больше всех границ») ловит всё,
 * что выше. Перцентиль считается как верхняя граница корзины, в которой лежит нужный по счёту элемент, и никогда
 * не больше настоящего максимума: точность — до ширины корзины, но выброс виден точно (в [maxUs]).
 *
 * Не потокобезопасна: один писатель за раз (владелец объекта решает, кто пишет и как читает итог).
 */
class DurationHistogram {
    private val bucketCounts = LongArray(UPPER_BOUNDS_US.size + 1)

    /** Сколько измерений записано. */
    var count: Long = 0
        private set

    /** Сумма всех измерений, мкс. */
    var sumUs: Long = 0
        private set

    /** Наибольшее измерение, мкс (`0`, пока измерений нет). */
    var maxUs: Long = 0
        private set

    /** Записывает одно измерение; отрицательное (сбой часов) считается нулём, а не портит сумму. */
    fun record(durationUs: Long) {
        val clamped = if (durationUs < 0L) 0L else durationUs
        bucketCounts[bucketIndexOf(clamped)] += 1
        count += 1
        sumUs += clamped
        if (clamped > maxUs) maxUs = clamped
    }

    /**
     * Перцентиль `fraction` (`0.0..1.0`), мкс: верхняя граница корзины, в которую попал элемент с номером
     * `ceil(fraction × count)`, но не выше [maxUs]. Измерений нет — `0`.
     */
    fun percentileUs(fraction: Double): Long {
        if (count == 0L) return 0L
        val wantedRank = maxOf(1L, kotlin.math.ceil(fraction.coerceIn(0.0, 1.0) * count).toLong())
        var seen = 0L
        for (index in bucketCounts.indices) {
            seen += bucketCounts[index]
            if (seen >= wantedRank) {
                // Последняя корзина границы сверху не имеет: её перцентиль — настоящий максимум.
                return if (index < UPPER_BOUNDS_US.size) minOf(UPPER_BOUNDS_US[index], maxUs) else maxUs
            }
        }
        return maxUs
    }

    private fun bucketIndexOf(durationUs: Long): Int {
        for (index in UPPER_BOUNDS_US.indices) {
            if (durationUs <= UPPER_BOUNDS_US[index]) return index
        }
        return UPPER_BOUNDS_US.size
    }

    companion object {
        /**
         * Верхние границы корзин, мкс: частые у границы кадра 4K60 (16,7 мс) и 4K30 (33,3 мс), редкие выше. Хвост до
         * секунды покрывает залипания хранилища; всё, что дольше, — последняя корзина (максимум хранится точно).
         */
        val UPPER_BOUNDS_US: LongArray = longArrayOf(
            50, 100, 200, 300, 500, 750,
            1_000, 1_500, 2_000, 3_000, 4_000, 6_000, 8_000,
            12_000, 16_000, 24_000, 33_000, 50_000, 100_000, 250_000, 1_000_000,
        )
    }
}

/**
 * Замеры доступа к `MediaMuxer` одной стороны (видео или звук): сколько ждали общий замок `muxerLock` и сколько
 * длился сам `writeSampleData`. Все поля меняются ТОЛЬКО под `muxerLock` (запись и чтение итога) — гонки нет.
 */
class MuxerAccessTiming {
    /** Ожидание общего замка перед записью, мкс (видео ждёт звук и наоборот). */
    val lockWaitUs = DurationHistogram()

    /** Длительность самого `MediaMuxer.writeSampleData`, мкс. */
    val writeUs = DurationHistogram()

    /** Сколько записей `writeSampleData` длилось дольше 8 мс (половина периода 4K60 и больше). */
    var writesOver8Ms: Long = 0
        private set

    /** Сколько записей `writeSampleData` длилось дольше 16 мс (период 4K60 и больше). */
    var writesOver16Ms: Long = 0
        private set

    fun recordLockWait(durationUs: Long) = lockWaitUs.record(durationUs)

    fun recordWrite(durationUs: Long) {
        writeUs.record(durationUs)
        if (durationUs > WRITE_SLOW_US) writesOver8Ms += 1
        if (durationUs > WRITE_VERY_SLOW_US) writesOver16Ms += 1
    }

    private companion object {
        const val WRITE_SLOW_US = 8_000L
        const val WRITE_VERY_SLOW_US = 16_000L
    }
}

/**
 * Замер слива видеокодера: сколько времени уходит на каждом шаге между «кодер выдал пакет» и «кодер получил
 * буфер обратно». Узкое место записи 4K60 — как быстро кодер освобождает входную поверхность; эти числа показывают,
 * сколько задержки вносит НАША сторона слива (ожидание замка, запись в муксер, возврат буфера).
 *
 * Чем пользоваться: поток слива (`fasticamera-video-drain`) пишет поля «потока слива»; доступ к муксеру пишется под
 * `muxerLock` (где бы ни выполнялся: в режиме `inline` — потоком слива, в `decoupled` — потоком записи); итог
 * читается ПОСЛЕ `join` потоков слива (даёт видимость записанного).
 *
 * Поля значат одно и то же в обоих режимах записи в муксер, иначе сравнение A/B бесполезно:
 * * `busy` — сколько поток слива занят одним пакетом от выхода из кодера до возврата буфера (в `inline` включает
 *   ожидание замка и запись, в `decoupled` — копию в очередь и ожидание места в ней);
 * * `video.lockWait` / `video.write` — то же, что в `inline`, но измеряется там, где реально идёт запись.
 *
 * Метка кадра (`presentationTimeUs`) — время сенсора камеры (`CLOCK_BOOTTIME`, решение V2): сравнивается с
 * `SystemClock.elapsedRealtimeNanos()`. Разница включает съёмку, обработку на GPU и кодирование, а не один кодер;
 * значение вне `0..`[MAX_PLAUSIBLE_CAPTURE_LATENCY_US] (часы несопоставимы, пауза сдвинула метки) в гистограмму не
 * идёт, а считается в [captureLatencyImplausible].
 */
class EncoderDrainTiming {
    // ---- Пишет только поток слива видео. ----

    /** Сколько поток ждал следующий пакет у `dequeueOutputBuffer` (с учётом пустых таймаутов), мкс. */
    val dequeueWaitUs = DurationHistogram()

    /** Интервал между выходами соседних пакетов из кодера, мкс. */
    val packetIntervalUs = DurationHistogram()

    /** Сколько поток слива занят одним пакетом: от выхода из кодера до возврата буфера, мкс. */
    val busyUs = DurationHistogram()

    /** Длительность `releaseOutputBuffer`, мкс. */
    val releaseUs = DurationHistogram()

    /** Задержка «метка кадра → выход пакета из кодера», мкс (только правдоподобные значения). */
    val captureLatencyUs = DurationHistogram()

    /** Сколько раз метка и часы оказались несопоставимы (см. описание класса). */
    var captureLatencyImplausible: Long = 0
        private set

    /** Сколько ожиданий места в очереди развязанной записи (`decoupled`): очередь была полна. */
    val handoffWaitUs = DurationHistogram()

    /** Сколько видеопакетов выдал кодер (без конфигурации и конца потока). */
    var packets: Long = 0
        private set

    /** Самый долгий простой между соседними пакетами, мкс. */
    var longestGapUs: Long = 0
        private set

    /** Номер пакета (с 1), после которого кончился самый долгий простой; `0` — простоев ещё нет. */
    var longestGapPacketNumber: Long = 0
        private set

    private var previousDequeuedAtNs: Long = NO_TIME

    // ---- Пишется под muxerLock. ----

    /** Доступ видео к муксеру. */
    val video = MuxerAccessTiming()

    /** Доступ звука к муксеру (звук делит замок с видео: тут видно, мешает ли он видео). */
    val audio = MuxerAccessTiming()

    /** Сколько видеопакетов копились в памяти, пока муксер не запущен (ждал дорожку звука или первый кадр). */
    var bufferedBeforeMuxerStart: Long = 0
        private set

    /** Сколько накопленных пакетов сбросил в муксер запуск (может выполнять и поток звука!). */
    var muxerStartFlushPackets: Long = 0
        private set

    /** Сколько длился самый долгий такой сброс вместе с `muxer.start()`, мкс. */
    var muxerStartFlushMaxUs: Long = 0
        private set

    /**
     * Пакет вышел из кодера. [waitStartNs] — когда поток слива начал ждать (после возврата предыдущего буфера),
     * [dequeuedAtNs] — когда пакет получен (оба — `System.nanoTime()`); [presentationTimeUs] — метка кадра,
     * [nowBoottimeUs] — `elapsedRealtime` в мкс в момент получения.
     *
     * Первый пакет ожидание и интервал не пишет: он ждал старта съёмки, а не работу кодера.
     */
    fun recordPacketDequeued(waitStartNs: Long, dequeuedAtNs: Long, presentationTimeUs: Long, nowBoottimeUs: Long) {
        packets += 1
        if (previousDequeuedAtNs != NO_TIME) {
            dequeueWaitUs.record((dequeuedAtNs - waitStartNs) / NANOS_PER_MICRO)
            val gapUs = (dequeuedAtNs - previousDequeuedAtNs) / NANOS_PER_MICRO
            packetIntervalUs.record(gapUs)
            if (gapUs > longestGapUs) {
                longestGapUs = gapUs
                longestGapPacketNumber = packets
            }
        }
        previousDequeuedAtNs = dequeuedAtNs
        val latencyUs = nowBoottimeUs - presentationTimeUs
        if (latencyUs in 0..MAX_PLAUSIBLE_CAPTURE_LATENCY_US) {
            captureLatencyUs.record(latencyUs)
        } else {
            captureLatencyImplausible += 1
        }
    }

    /** Буфер возвращён кодеру: [releaseNs] — длительность `releaseOutputBuffer`, [busyNs] — занятость потока пакетом. */
    fun recordPacketReleased(releaseNs: Long, busyNs: Long) {
        releaseUs.record(releaseNs / NANOS_PER_MICRO)
        busyUs.record(busyNs / NANOS_PER_MICRO)
    }

    /** Поток слива ждал место в очереди развязанной записи (очередь была полна), нс. */
    fun recordHandoffWait(waitNs: Long) = handoffWaitUs.record(waitNs / NANOS_PER_MICRO)

    /** Под `muxerLock`: пакет отложен в память, потому что муксер ещё не запущен. */
    fun recordBufferedBeforeMuxerStart() {
        bufferedBeforeMuxerStart += 1
    }

    /** Под `muxerLock`: запуск муксера сбросил [packets] накопленных пакетов за [durationNs]. */
    fun recordMuxerStartFlush(packets: Int, durationNs: Long) {
        muxerStartFlushPackets += packets
        val durationUs = durationNs / NANOS_PER_MICRO
        if (durationUs > muxerStartFlushMaxUs) muxerStartFlushMaxUs = durationUs
    }

    /**
     * Одна строка для журнала: `ключ=значение` через пробел, чтобы вытаскивать `grep`-ом
     * (`adb logcat -d -s FastiEncoderDrain`). Вызывать под `muxerLock` и после `join` потоков слива.
     */
    fun toLogLine(mode: String): String = buildString {
        append("encoder_drain mode=").append(mode)
        append(" packets=").append(packets)
        append(" longest_gap_us=").append(longestGapUs)
        append(" longest_gap_packet=").append(longestGapPacketNumber)
        appendHistogram("dequeue_wait", dequeueWaitUs)
        appendHistogram("interval", packetIntervalUs)
        appendHistogram("busy", busyUs)
        appendHistogram("release", releaseUs)
        appendHistogram("capture_latency", captureLatencyUs)
        append(" capture_latency_implausible=").append(captureLatencyImplausible)
        appendHistogram("video_lock_wait", video.lockWaitUs)
        appendHistogram("video_write", video.writeUs)
        append(" video_write_over_8ms=").append(video.writesOver8Ms)
        append(" video_write_over_16ms=").append(video.writesOver16Ms)
        append(" audio_lock_wait_n=").append(audio.lockWaitUs.count)
        append(" audio_lock_wait_sum_us=").append(audio.lockWaitUs.sumUs)
        append(" audio_lock_wait_max_us=").append(audio.lockWaitUs.maxUs)
        append(" audio_write_n=").append(audio.writeUs.count)
        append(" audio_write_sum_us=").append(audio.writeUs.sumUs)
        append(" audio_write_max_us=").append(audio.writeUs.maxUs)
        append(" handoff_wait_n=").append(handoffWaitUs.count)
        append(" handoff_wait_sum_us=").append(handoffWaitUs.sumUs)
        append(" handoff_wait_max_us=").append(handoffWaitUs.maxUs)
        append(" buffered_before_start=").append(bufferedBeforeMuxerStart)
        append(" start_flush_packets=").append(muxerStartFlushPackets)
        append(" start_flush_max_us=").append(muxerStartFlushMaxUs)
    }

    private fun StringBuilder.appendHistogram(name: String, histogram: DurationHistogram) {
        append(' ').append(name).append("_p50_us=").append(histogram.percentileUs(0.50))
        append(' ').append(name).append("_p95_us=").append(histogram.percentileUs(0.95))
        append(' ').append(name).append("_p99_us=").append(histogram.percentileUs(0.99))
        append(' ').append(name).append("_max_us=").append(histogram.maxUs)
        append(' ').append(name).append("_sum_us=").append(histogram.sumUs)
    }

    companion object {
        /** Выше этого значения разница «часы − метка кадра» не считается задержкой кодека (часы несопоставимы). */
        const val MAX_PLAUSIBLE_CAPTURE_LATENCY_US = 2_000_000L

        private const val NANOS_PER_MICRO = 1_000L
        private const val NO_TIME = Long.MIN_VALUE
    }
}
