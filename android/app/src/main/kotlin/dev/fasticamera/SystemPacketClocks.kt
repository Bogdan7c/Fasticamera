package dev.fasticamera

import android.os.SystemClock

/** Продуктовые часы пути пакета (Android). Отдельный файл: [PacketClocks] и его потребители проверяются на обычной JVM. */
object SystemPacketClocks : PacketClocks {
    override fun monotonicNs(): Long = System.nanoTime()

    override fun boottimeNs(): Long = SystemClock.elapsedRealtimeNanos()
}
