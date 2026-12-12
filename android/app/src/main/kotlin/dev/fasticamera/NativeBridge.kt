package dev.fasticamera

/**
 * JNI-шов к Rust-библиотеке `libfasticamera.so` (crates/fasticamera-app, модуль jni_exports).
 * Методы регистрирует `JNI_OnLoad` через `RegisterNatives` (вместе с методами [ShellBridge]).
 *
 * Контракт: функции `initialize` и `runScenario` принимают и возвращают JSON-строки и не бросают исключений на
 * ожидаемых отказах — отказ описан в самом JSON (`status: failed`). Исключение
 * (`RuntimeException`) возможно только при сбое самого JNI.
 */
object NativeBridge {
    init {
        System.loadLibrary("fasticamera")
    }

    /**
     * Передать конфиг, имя пакета и папку приложения нативной части (один раз на процесс). Имя пакета нужно Rust для
     * датчиков с первого кадра (решение 106), поэтому приходит здесь, а не при подключении Activity. Папка приложения
     * (`filesDir.absolutePath`) нужна хранилищу пресетов вида (решение 99): начальный вид действует с первого кадра,
     * поэтому файл открывается ДО старта рендера. Rust проверяет, что путь абсолютный и каталог существует;
     * иначе `status: failed` с причиной.
     * Ответ: `{"status": "initialized" | "already_initialized" | "failed", ...}`.
     */
    @JvmStatic external fun initialize(configJson: String, packageName: String, appDirectory: String): String

    /**
     * Выполнить smoke-сценарий по имени. Ответ: `{"scenario": ..., "status": "passed" | "failed" | "panicked", ...}`
     * для мгновенного сценария или `"status": "started"` для наблюдающего (итог — позже в logcat).
     */
    @JvmStatic external fun runScenario(name: String): String

    /**
     * Одна запись журнала «чёрный ящик» о пакете файла системного MP4 (`muxer_packet`, `backend = system_mp4`).
     * Зовётся ТОЛЬКО вне замка записи, на потоке, записавшего пакет ([MuxerPacketJournal.deliverNoted]). Только
     * примитивы; без возврата и без исключений: журнал только наблюдает, сбой на этой границе запись файла не
     * прерывает. Таблица кодов [trackCode] и [outcomeCode] — [MuxerPacketWire] (и её зеркало в Rust).
     * [filePtsUs] и [forcedStepUs] читаются только при исходе «записан»; [forcedStepUs] = 0 — метка не сдвигалась.
     * Времена записи в файл ([lockWaitNs], [writeStartNs], [writeNs], [bufferedBeforeStart]) нужны слою
     * «Speed & Encoder»; не мерялись — [MuxerPacketWire.ABSENT_NS]; Rust тогда отдаёт только основу.
     */
    @JvmStatic external fun journalMuxerPacket(
        trackCode: Int,
        rawPtsUs: Long,
        filePtsUs: Long,
        sizeBytes: Int,
        keyFrame: Boolean,
        outcomeCode: Int,
        forcedStepUs: Long,
        lockWaitNs: Long,
        writeStartNs: Long,
        writeNs: Long,
        bufferedBeforeStart: Boolean,
    )

    /**
     * Запись `encoder_output` слоя «Speed & Encoder»: пакет выдан кодером. Зовётся ТОЛЬКО с потока слива, после
     * `releaseOutputBuffer`, вне замков, и только на уровне журнала `PACKETS_AND_TIMING` ([EncoderOutputJournal]).
     * Только примитивы; без возврата и без исключений: журнал только наблюдает. Коды — [EncoderOutputWire];
     * «нет значения» — [MuxerPacketWire.ABSENT_NS]/[MuxerPacketWire.ABSENT_COUNT]. [dequeuedNs] — BOOTTIME.
     * [handoffWaitNs] и [queueDepth] есть только при записи через очередь (decoupled), иначе «нет».
     */
    @JvmStatic external fun journalEncoderOutput(
        backendCode: Int,
        writeModeCode: Int,
        rawPtsUs: Long,
        dequeuedNs: Long,
        dequeueWaitNs: Long,
        busyNs: Long,
        releaseNs: Long,
        handoffWaitNs: Long,
        queueDepth: Int,
    )
}
