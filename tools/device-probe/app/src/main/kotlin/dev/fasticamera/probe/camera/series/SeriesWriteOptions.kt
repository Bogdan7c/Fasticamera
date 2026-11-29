package dev.fasticamera.probe.camera.series

import android.hardware.HardwareBuffer
import dev.fasticamera.probe.camera.shading.ShadingMode
import dev.fasticamera.probe.scenario.ScenarioArgs

/**
 * Куда уходят байты кадра в замере записи серии.
 *
 * Три приёмника разделяют цену: [NONE] — сколько стоит голый поток камеры, [COPY] — только чтение буфера
 * камеры процессором (memcpy в свою память), [FILE] — чтение плюс запись во флеш.
 */
enum class FrameSink(val wireName: String) {
    NONE("none"),
    COPY("copy"),
    FILE("file"),
    ;

    companion object {
        fun fromWire(raw: String): FrameSink = entries.firstOrNull { it.wireName == raw }
            ?: throw IllegalArgumentException("неизвестный sink '$raw' (допустимы ${entries.joinToString("|") { it.wireName }})")
    }
}

/**
 * Флаги буфера камеры для процессора. Продукт берёт кадр в GPU (`GPU_SAMPLED_IMAGE`); рекордеру нужно ещё
 * и чтение процессором. Gralloc выбирает раскладку памяти (кэшируемая или нет) по этим флагам, поэтому
 * мерить надо именно с ними, а не с умолчанием Java `ImageReader` (`CPU_READ_OFTEN` без GPU).
 */
enum class CpuReadUsage(val wireName: String, val usage: Long) {
    RARELY("rarely", HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE or HardwareBuffer.USAGE_CPU_READ_RARELY),
    OFTEN("often", HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE or HardwareBuffer.USAGE_CPU_READ_OFTEN),
    ;

    companion object {
        fun fromWire(raw: String): CpuReadUsage = entries.firstOrNull { it.wireName == raw }
            ?: throw IllegalArgumentException("неизвестный usage '$raw' (допустимы ${entries.joinToString("|") { it.wireName }})")
    }
}

/** Запрашивать ли сдвиг линзы оптической стабилизации в результате кадра. */
enum class OisRequest(val wireName: String) {
    /** Только если камера объявила режим ON в `STATISTICS_INFO_AVAILABLE_OIS_DATA_MODES`. */
    AUTO("auto"),

    /** Запросить, даже если не объявлен: проверка «объявление врёт» (как не раз на этом телефоне). */
    FORCE("force"),
    OFF("off"),
    ;

    companion object {
        fun fromWire(raw: String): OisRequest = entries.firstOrNull { it.wireName == raw }
            ?: throw IllegalArgumentException("неизвестный ois '$raw' (допустимы ${entries.joinToString("|") { it.wireName }})")
    }
}

/** Параметры замера `series_write`; умолчания — серия на основной 4:3@60 с записью в файл. */
data class SeriesWriteOptions(
    val mode: ShadingMode,
    val sink: FrameSink,
    val usage: CpuReadUsage,
    val ois: OisRequest,
    /** Длина замера после прогрева. */
    val recordMs: Long,
    /** Прогрев: AE сходится, кадры сразу возвращаются камере (первые ~1,5 с потока почти чёрные). */
    val warmupMs: Long,
    /** Глубина очереди между колбэком камеры и потоком записи (как будущая очередь рекордера). */
    val queueDepth: Int,
    /** Оставить файл на телефоне (проверка `adb pull` / `adb shell rm`); по умолчанию удаляется. */
    val keepFile: Boolean,
    /** Считать CRC32C каждого кадра (цена контрольной суммы рядом с записью). */
    val checksum: Boolean,
) {
    /** Буферов в ImageReader: очередь + кадр в руках потока записи + кадр в колбэке. */
    val maxImages: Int get() = queueDepth + IN_FLIGHT_OUTSIDE_QUEUE

    companion object {
        private const val IN_FLIGHT_OUTSIDE_QUEUE = 2
        private const val DEFAULT_RECORD_MS = 10_000L
        private const val DEFAULT_WARMUP_MS = 2_000L
        private const val DEFAULT_QUEUE_DEPTH = 4

        fun fromArgs(args: ScenarioArgs): SeriesWriteOptions {
            val queueDepth = args.int("queue", DEFAULT_QUEUE_DEPTH)
            require(queueDepth >= 1) { "queue должен быть ≥ 1, получено $queueDepth" }
            val recordMs = args.long("record_ms", DEFAULT_RECORD_MS)
            require(recordMs > 0) { "record_ms должен быть > 0, получено $recordMs" }
            return SeriesWriteOptions(
                mode = ShadingMode.fromWire(args.string("mode") ?: ShadingMode.MAIN_4_3.wireName),
                sink = FrameSink.fromWire(args.string("sink") ?: FrameSink.FILE.wireName),
                usage = CpuReadUsage.fromWire(args.string("usage") ?: CpuReadUsage.RARELY.wireName),
                ois = OisRequest.fromWire(args.string("ois") ?: OisRequest.AUTO.wireName),
                recordMs = recordMs,
                warmupMs = args.long("warmup_ms", DEFAULT_WARMUP_MS),
                queueDepth = queueDepth,
                keepFile = args.string("keep") == "1",
                checksum = args.string("checksum") != "0",
            )
        }
    }
}
