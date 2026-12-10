package dev.fasticamera

import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicReference

/**
 * Фаза одного выбора папки в системном пикере. Единственный источник правды о том, «жив ли» запрос и кто имеет
 * право закрыть его и сообщить итог в Rust.
 *
 * Допустимые переходы (все — атомарный `compareAndSet`, см. [SafPickSession]):
 * ```
 * WAITING_FOR_PICKER ──onPause──▶ WAITING_FOR_PICKER_ACTIVITY_LEFT
 *        │                                   │
 *        └────── ответ пикера (OK) ──────────┴──▶ PROBING ──проба готова──▶ COMMITTED ──▶ CLOSED
 *        │                                              │
 *        └── отмена / таймаут / уход Activity ──────────┴──── отказ / таймаут пробы ───▶ CLOSED
 * ```
 * [CLOSED] — конечная фаза: итог в Rust уже отдан (или отдавать его больше никто не вправе).
 */
internal enum class SafPickPhase {
    /** Пикер открыт, Activity ещё на экране (запрос запущен, но система не успела её приостановить). */
    WAITING_FOR_PICKER,

    /**
     * Пикер открыт, и Activity уже ушла на паузу (`onPause`): это нормальное состояние «пикер на экране».
     * Если Activity вернулась (`onResume`), а ответа так и нет, — ответ не придёт никогда: Android всегда доставляет
     * `onActivityResult` ДО `onResume` (документация `Activity`: результат приходит перед возобновлением).
     */
    WAITING_FOR_PICKER_ACTIVITY_LEFT,

    /** Пикер вернул каталог, на рабочем потоке идёт проверка (запросы к провайдеру документов, `StatFs`). */
    PROBING,

    /**
     * Проверка пройдена и этот запрос ЕДИНСТВЕННО вправе брать постоянное право на каталог. С этой фазы таймер уже
     * не может «отбросить» запрос: право берётся (или не берётся) под защитой этой фазы.
     */
    COMMITTED,

    /** Итог отдан в Rust (или запрос брошен); любые поздние события этого запроса игнорируются. */
    CLOSED,
}

/**
 * Один открытый выбор папки: номер запроса из Rust, условие приёма и фаза [SafPickPhase]. Чистая логика без
 * Android-классов: все решения «кто закрывает запрос» сводятся к `compareAndSet`, выигрывает ровно один.
 *
 * Инвариант «ровно один итог»: [SafStorageBridge] сообщает итог в Rust только тому, чей переход в [SafPickPhase.CLOSED]
 * удался; проигравший (поздняя проба, сработавший вхолостую таймер) ничего не шлёт.
 *
 * Таймеры ([pickerTimeout], [probeTimeout]) хранятся здесь же, чтобы их можно было снять при закрытии запроса;
 * ставит и снимает их владелец (`SafStorageBridge`) через `Handler` главного потока.
 */
internal class SafPickSession(
    /** Номер запроса из Rust (`nativeSafDirectoryPicked` отвечает именно им). */
    val requestId: Long,
    /** Цель «USB OTG»: несъёмный том отклоняется ещё до взятия постоянного права. */
    val expectRemovableUsb: Boolean,
) {
    private val phaseRef = AtomicReference(SafPickPhase.WAITING_FOR_PICKER)

    /** Таймер «пикер висит слишком долго» (страховка); `null`, если не поставлен. */
    @Volatile
    var pickerTimeout: Runnable? = null

    /** Таймер «проверка папки зависла»; `null`, если не поставлен. */
    @Volatile
    var probeTimeout: Runnable? = null

    /** Текущая фаза (для логов и тестов; решения принимаются только через методы-переходы). */
    fun phase(): SafPickPhase = phaseRef.get()

    /** Activity ушла на паузу: пикер на экране. Меняет только «ожидание без ухода»; в остальных фазах — no-op. */
    fun markActivityLeft() {
        phaseRef.compareAndSet(SafPickPhase.WAITING_FOR_PICKER, SafPickPhase.WAITING_FOR_PICKER_ACTIVITY_LEFT)
    }

    /** Пикер вернул каталог → начинается проверка. `false`, если запрос уже закрыт или проверка уже идёт. */
    fun beginProbing(): Boolean =
        phaseRef.compareAndSet(SafPickPhase.WAITING_FOR_PICKER, SafPickPhase.PROBING) ||
            phaseRef.compareAndSet(SafPickPhase.WAITING_FOR_PICKER_ACTIVITY_LEFT, SafPickPhase.PROBING)

    /**
     * Проверка прошла: запрос становится «принятым» и только теперь можно брать постоянное право. `false` — запрос
     * уже закрыт таймером (поздняя проба): право брать НЕЛЬЗЯ.
     */
    fun commit(): Boolean = phaseRef.compareAndSet(SafPickPhase.PROBING, SafPickPhase.COMMITTED)

    /** Закрывает запрос из любой незакрытой фазы. `true` — закрыл именно этот вызов (он и сообщает итог). */
    fun close(): Boolean {
        while (true) {
            val current = phaseRef.get()
            if (current == SafPickPhase.CLOSED) return false
            if (phaseRef.compareAndSet(current, SafPickPhase.CLOSED)) return true
        }
    }

    /** Брошенный пикер (страховочный таймер): закрывает только если ответа так и не было. */
    fun abandonIfWaiting(): Boolean =
        phaseRef.compareAndSet(SafPickPhase.WAITING_FOR_PICKER, SafPickPhase.CLOSED) ||
            phaseRef.compareAndSet(SafPickPhase.WAITING_FOR_PICKER_ACTIVITY_LEFT, SafPickPhase.CLOSED)

    /** Activity вернулась на экран, а ответ пикера так и не пришёл: закрывает только такой запрос. */
    fun abandonIfActivityLeft(): Boolean =
        phaseRef.compareAndSet(SafPickPhase.WAITING_FOR_PICKER_ACTIVITY_LEFT, SafPickPhase.CLOSED)

    /** Таймаут пробы: закрывает только запрос, который ещё проверяется (принятый — [SafPickPhase.COMMITTED] — не трогает). */
    fun abandonIfProbing(): Boolean = phaseRef.compareAndSet(SafPickPhase.PROBING, SafPickPhase.CLOSED)
}

/**
 * Единственный рабочий поток SAF: проверки выбранных каталогов и отпускание прав идут по очереди, поэтому
 * отпускание никогда не пересекается с взятием права. Главный поток не ждёт провайдер документов.
 *
 * Проблема одного потока: зависший провайдер документов блокирует очередь навсегда. Лекарство —
 * [replaceAfterHang]: зависший поток бросается (его прерывают, но дожидаться нельзя), а работа продолжается на
 * свежем потоке. Задачи, которые зависший поток так и не начал (например, отпускание права), переносятся на новый
 * поток, а не пропадают.
 */
internal class SafWorker {
    private val lock = Any()
    /** Номер поколения потока (только для имени в логах; растёт при каждой замене). */
    private var generation = 0

    private var executor: ExecutorService = newExecutor()

    /** Кладёт [task] в очередь рабочего потока. Исключение отказа очереди пробрасывается вызывающему. */
    @Throws(RejectedExecutionException::class)
    fun execute(task: Runnable) {
        synchronized(lock) { executor.execute(task) }
    }

    /**
     * Бросает зависший поток и заводит новый. Возвращает число задач, перенесённых на новый поток
     * (не начатые зависшим потоком).
     */
    fun replaceAfterHang(): Int = synchronized(lock) {
        // shutdownNow прерывает зависший поток и отдаёт очередь не начатых задач.
        val notStarted = executor.shutdownNow()
        generation += 1
        executor = newExecutor()
        for (task in notStarted) {
            executor.execute(task)
        }
        notStarted.size
    }

    private fun newExecutor(): ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "fasticamera-saf-probe-$generation").apply { isDaemon = true }
    }
}
