package dev.fasticamera.probe.scenario

import dev.fasticamera.probe.audio.AudioCapabilitiesProbe
import dev.fasticamera.probe.audio.AvClapExperiment

/**
 * Эксперимент 4 (VD11, VD12, VD13):
 * - `mode=caps`: список микрофонов/устройств, `AudioRecord` и `AAudio` (`UNPROCESSED`/`CAMCORDER`, 16/24-bit/float);
 * - `mode=a2dp_music`: неглушение музыки в наушниках при захвате звука;
 * - `mode=av_clap`: синхронная съёмка видео+звука (`backend=camcorder|audiorecord_unprocessed|aaudio_unprocessed`) для замера сдвига хлопками.
 */
class AudioProbeScenario : ProbeScenario {

    override fun run(context: ScenarioContext) {
        val args = context.args
        when (val mode = args.string("mode") ?: "caps") {
            "caps" -> context.log.result("audio_caps", AudioCapabilitiesProbe.collectCaps(context.appContext))
            "a2dp_music" -> context.log.result(
                "audio_a2dp",
                AudioCapabilitiesProbe.probeA2dpMusicCoexistence(context.appContext, args.int("window_ms", DEFAULT_A2DP_WINDOW_MS)),
            )
            "av_clap" -> {
                val backend = args.string("backend") ?: "aaudio_unprocessed"
                val seconds = args.int("seconds", DEFAULT_CLAP_SECONDS)
                val channels = args.int("channels", 1)
                val report = AvClapExperiment(
                    context.appContext,
                    context.newSessionRunner(),
                    context.cameraHandler,
                    context.runId,
                ).run(backend, seconds, channels)
                context.log.result("audio_av_clap", report)
            }
            else -> throw IllegalArgumentException("неизвестный mode '$mode' (caps|a2dp_music|av_clap)")
        }
    }

    private companion object {
        const val DEFAULT_A2DP_WINDOW_MS = 2_500
        const val DEFAULT_CLAP_SECONDS = 8
    }
}
