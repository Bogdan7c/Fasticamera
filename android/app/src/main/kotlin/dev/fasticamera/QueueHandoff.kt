package dev.fasticamera

import java.util.concurrent.BlockingQueue

/**
 * Ставит [item] в очередь записи и возвращает, сколько НАНОСЕКУНД поток ждал свободное место (`0` — очередь не была
 * полна). Поведение то же, что у `put`: полная очередь держит поток, пакет не теряется; прерывание потока бросает
 * [InterruptedException]. Часы читаются только когда место пришлось ждать.
 *
 * Для слива `.mov`/`.mp4` нашим муксером (`MovVideoEncoderSession`): время ожидания идёт в журнал `encoder_output`.
 */
fun <T : Any> BlockingQueue<T>.putAndMeasureWaitNs(item: T, clocks: PacketClocks): Long {
    if (offer(item)) return 0L
    val waitStartNs = clocks.monotonicNs()
    put(item)
    return clocks.monotonicNs() - waitStartNs
}
