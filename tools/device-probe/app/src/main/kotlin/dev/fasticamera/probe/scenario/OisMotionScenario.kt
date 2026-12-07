package dev.fasticamera.probe.scenario

import dev.fasticamera.probe.camera.ois.OisMotionConfig
import dev.fasticamera.probe.camera.ois.OisMotionExperiment
import dev.fasticamera.probe.camera.ois.OisRequestMode
import dev.fasticamera.probe.camera.shading.ShadingMode

/**
 * Эксперимент 1: проверка физической работы `LENS_OPTICAL_STABILIZATION_MODE = OFF` vs `ON`
 * против 400 Гц гироскопа, плюс сравнение `4:3@60` и `16:9@60` (строки и ток).
 */
class OisMotionScenario : ProbeScenario {

    override fun run(context: ScenarioContext) {
        val args = context.args
        val experiment = OisMotionExperiment(
            context.appContext,
            context.newSessionRunner(),
            context.cameraHandler,
            context.imageHandler,
            context.runId,
        )
        if (args.int("compare_aspect", 0) == 1) {
            val report = experiment.runAspectCompare(
                abbaSeconds = args.int("seconds", DEFAULT_ABBA_SECONDS),
                withEncoder = args.int("with_encoder", 1) == 1,
            )
            context.log.result("ois_aspect_compare", report)
            return
        }

        val mode = ShadingMode.fromWire(args.string("mode") ?: ShadingMode.MAIN_4_3.wireName)
        val ois = OisRequestMode.fromWire(args.string("ois") ?: OisRequestMode.OFF.wireName)
        val config = OisMotionConfig(
            mode = mode,
            ois = ois,
            seconds = args.int("seconds", DEFAULT_SECONDS),
            warmupMs = args.long("warmup_ms", DEFAULT_WARMUP_MS),
            exposureNs = args.long("exposure_ns", DEFAULT_EXPOSURE_NS),
            iso = args.int("iso", DEFAULT_ISO),
            frameDurationNs = args.long("frame_duration_ns", mode.frameDurationNs),
            cropSize = args.int("crop_size", DEFAULT_CROP_SIZE),
            downsample = args.int("downsample", DEFAULT_DOWNSAMPLE),
        )
        val report = experiment.runMotionCapture(config)
        context.log.result("ois_motion", report)
    }

    private companion object {
        const val DEFAULT_SECONDS = 4
        const val DEFAULT_ABBA_SECONDS = 8
        const val DEFAULT_WARMUP_MS = 1_000L
        const val DEFAULT_EXPOSURE_NS = 2_000_000L
        const val DEFAULT_ISO = 800
        const val DEFAULT_CROP_SIZE = 1024
        const val DEFAULT_DOWNSAMPLE = 4
    }
}
