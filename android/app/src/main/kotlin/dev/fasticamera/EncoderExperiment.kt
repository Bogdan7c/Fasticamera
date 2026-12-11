package dev.fasticamera

import android.media.MediaFormat

/**
 * Как записывать сжатые видеопакеты в `MediaMuxer` (параметр запуска `--encoder-muxer-write`).
 *
 * Код на швах JNI — число; значения повторяют `EncoderMuxerWrite::wire_code` в `android-shell`
 * (`encoder_experiment.rs`), порядок и числа менять только вместе с Rust.
 */
enum class MuxerWriteMode(val wireCode: Int, val label: String) {
    /** Поток слива кодера сам пишет в муксер до возврата буфера кодеру (поведение приложения всегда). */
    INLINE(0, "inline"),

    /** Поток слива копирует пакет в очередь и сразу возвращает буфер; пишет отдельный поток. */
    DECOUPLED(1, "decoupled"),
    ;

    companion object {
        /** Режим по коду со шва JNI; неизвестный код — громкая ошибка, а не молчаливая подмена. */
        fun fromWireCode(code: Int): MuxerWriteMode =
            entries.firstOrNull { it.wireCode == code }
                ?: throw IllegalArgumentException("неизвестный код режима записи в муксер: $code")
    }
}

/**
 * Переключатели кодера для замеров на телефоне (`--encoder-max-b-frames`, `--encoder-muxer-write`). Значения по
 * умолчанию повторяют поведение приложения без параметров: B-кадры не заказываются, запись в муксер на потоке слива.
 *
 * @property maxBFrames `KEY_MAX_B_FRAMES` или [MAX_B_FRAMES_NOT_SET] (ключ в формат не кладётся — решает драйвер).
 */
class EncoderExperiment(
    val maxBFrames: Int = MAX_B_FRAMES_NOT_SET,
    val muxerWriteMode: MuxerWriteMode = MuxerWriteMode.INLINE,
) {
    /** Кладёт в формат кодера ключи, которые заказал запуск; ничего не заказано — формат не меняется. */
    fun applyTo(format: MediaFormat) {
        if (maxBFrames != MAX_B_FRAMES_NOT_SET) {
            format.setInteger(MediaFormat.KEY_MAX_B_FRAMES, maxBFrames)
        }
    }

    companion object {
        /**
         * «Не задавать»: значение со шва JNI, которым Rust говорит «ключ не класть». Повторяет
         * `EncoderMaxBFrames::NOT_SET_WIRE_VALUE` в `encoder_experiment.rs`.
         */
        const val MAX_B_FRAMES_NOT_SET = -1

        /** Собирает переключатели из чисел со шва JNI. */
        fun fromWire(maxBFrames: Int, muxerWriteCode: Int): EncoderExperiment =
            EncoderExperiment(maxBFrames, MuxerWriteMode.fromWireCode(muxerWriteCode))
    }
}
