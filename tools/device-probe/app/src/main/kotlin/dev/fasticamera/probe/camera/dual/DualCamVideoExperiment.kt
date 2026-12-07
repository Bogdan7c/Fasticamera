package dev.fasticamera.probe.camera.dual

import android.content.Context
import android.os.Handler
import android.os.SystemClock
import dev.fasticamera.probe.camera.CameraSessionRunner
import dev.fasticamera.probe.camera.ManualExposure
import dev.fasticamera.probe.camera.VendorKeyValue
import dev.fasticamera.probe.platform.ThermalSnapshot
import org.json.JSONArray
import org.json.JSONObject

/**
 * Эксперимент 5 (VD3, VD17): одновременный Zero-Copy поток `задняя@60 + фронт@30` (Dual-Cam)
 * в продуктовой конфигурации и проверка переключения `2 ↔ 3` при живой открытой фронтальной камере `1`.
 */
class DualCamVideoExperiment(
    private val runner: CameraSessionRunner,
    private val imageHandler: Handler,
    private val appContext: Context,
    private val stepTimeoutMs: Long,
    private val progress: (stage: String, details: JSONObject) -> Unit,
) {
    private fun companion(id: String) = LegSpec.parse("$id:yuv:640x480")

    private fun rearProfile(rearCamera: String, mainMode: String): RigProfile {
        val manual60 = ManualExposure(REAR_EXPOSURE_NS, ISO, FRAME_DURATION_60_NS)
        return if (rearCamera == "2" && mainMode == "43") {
            RigProfile(
                aeTargetFps = null,
                manualExposure = manual60,
                afContinuous = true,
                vendorKeys = VendorKeyValue.parseList(
                    "org.quic.camera.manualExposure.disableFPSLimits:byte=1;" +
                        "org.quic.camera.manualExposure.overrideSensorFrameDuration:long=$FRAME_DURATION_60_NS",
                ),
                companionYuv = companion("2"),
                discardFrames = false,
            )
        } else {
            RigProfile(
                aeTargetFps = 60,
                manualExposure = manual60,
                afContinuous = true,
                vendorKeys = emptyList(),
                companionYuv = companion(rearCamera),
                discardFrames = false,
            )
        }
    }

    /** Фронтальная камера 1: строго без ae_fps (AE [60,60] валит HAL) и без afContinuous (фикс. фокус). */
    private fun frontProfile(): RigProfile = RigProfile(
        aeTargetFps = null,
        manualExposure = ManualExposure(FRONT_EXPOSURE_NS, ISO, FRAME_DURATION_30_NS),
        afContinuous = false,
        vendorKeys = emptyList(),
        companionYuv = companion("1"),
        discardFrames = false,
    )

    private fun rearLeg(rearCamera: String): LegSpec = when (rearCamera) {
        "2" -> LegSpec.parse("2:raw10:4096x3072")
        "3" -> LegSpec.parse("3:raw10:4000x3000")
        else -> throw IllegalArgumentException("rear должен быть 2 или 3, получено '$rearCamera'")
    }

    private fun frontLeg(frontSize: String): LegSpec = LegSpec.parse("1:raw10:$frontSize")

    private fun bringUp(rig: CameraRig): String? {
        if (rig.open() !is CameraSessionRunner.OpenOutcome.Opened) return "open cam${rig.cameraId}"
        if (rig.configureSession() !is CameraSessionRunner.SessionOutcome.Configured) return "session cam${rig.cameraId}"
        rig.startStreaming()
        return null
    }

    /** Одновременный стрим `задняя@60 + фронт@30` на [seconds] секунд с замером тока и тепла. */
    fun streamRearAndFront(rearCamera: String, mainMode: String, frontSize: String, seconds: Int): JSONObject {
        val report = JSONObject()
            .put("rear", rearCamera)
            .put("main_mode", mainMode)
            .put("front_size", frontSize)
            .put("seconds", seconds)
        val rear = CameraRig(rearCamera, listOf(rearLeg(rearCamera)), rearProfile(rearCamera, mainMode), runner, imageHandler, stepTimeoutMs)
        val front = CameraRig("1", listOf(frontLeg(frontSize)), frontProfile(), runner, imageHandler, stepTimeoutMs)
        val sampler = CurrentSampler(appContext).takeIf { it.isOnBattery }
        val thermalBefore = ThermalSnapshot.capture(appContext)
        try {
            val failed = bringUp(rear) ?: bringUp(front)
            report.put("failed_step", failed ?: JSONObject.NULL)
            if (failed == null) {
                val first = JSONObject()
                    .put(rearCamera, rear.awaitFirstFrame())
                    .put("1", front.awaitFirstFrame())
                report.put("first_frames", first)
                repeat(seconds) {
                    sampler?.sample()
                    Thread.sleep(1_000L)
                }
            }
            report.put("device_errors", JSONArray(runner.deviceErrors.toList()))
        } catch (error: Exception) {
            report.put("exception", "${error.javaClass.name}: ${error.message}")
        } finally {
            report.put("cameras", JSONArray(listOf(rear.toJson(), front.toJson())))
            report.put("current", sampler?.toJson() ?: JSONObject.NULL)
            report.put("thermal_before", thermalBefore)
            report.put("thermal_after", ThermalSnapshot.capture(appContext))
            front.close()
            rear.close()
        }
        return report
    }

    /**
     * Держит фронтальную камеру `1` открытой и стримящей на 30 к/с, а заднюю переключает
     * в цикле `2 -> 3 -> 2 ...` с удержанием [holdSeconds] с на каждой камере.
     */
    fun switchRearWhileFrontStreams(frontSize: String, repetitions: Int, holdSeconds: Int): JSONObject {
        val front = CameraRig("1", listOf(frontLeg(frontSize)), frontProfile(), runner, imageHandler, stepTimeoutMs)
        val steps = JSONArray()
        val switchTimes2To3 = ArrayList<Double>()
        val switchTimes3To2 = ArrayList<Double>()
        var activeRear: CameraRig? = null
        val thermalBefore = ThermalSnapshot.capture(appContext)
        var failedStep: String? = null
        var exceptionText: String? = null
        try {
            val frontFail = bringUp(front)
            if (frontFail != null || !front.awaitFirstFrame()) {
                failedStep = frontFail ?: "front_first_frame"
            } else {
                var currentId = "2"
                val firstRear = CameraRig("2", listOf(rearLeg("2")), rearProfile("2", "43"), runner, imageHandler, stepTimeoutMs)
                activeRear = firstRear
                val initFail = bringUp(firstRear)
                if (initFail != null || !firstRear.awaitFirstFrame()) {
                    failedStep = initFail ?: "init_rear_first_frame"
                } else {
                    Thread.sleep(holdSeconds * 1_000L)
                    repeat(repetitions * 2) { stepIndex ->
                        val nextId = if (currentId == "2") "3" else "2"
                        val frontBefore = front.framesReceived
                        val startedNs = SystemClock.elapsedRealtimeNanos()
                        activeRear?.close()
                        activeRear = null
                        val nextRear = CameraRig(nextId, listOf(rearLeg(nextId)), rearProfile(nextId, "43"), runner, imageHandler, stepTimeoutMs)
                        activeRear = nextRear
                        val fail = bringUp(nextRear)
                        val gotFirst = fail == null && nextRear.awaitFirstFrame()
                        val switchMs = (SystemClock.elapsedRealtimeNanos() - startedNs) / 1_000_000.0
                        if (fail == null && gotFirst) {
                            if (nextId == "3") switchTimes2To3 += switchMs else switchTimes3To2 += switchMs
                        }
                        Thread.sleep(holdSeconds * 1_000L)
                        val frontAfter = front.framesReceived
                        val stepJson = JSONObject()
                            .put("step", stepIndex)
                            .put("from", currentId)
                            .put("to", nextId)
                            .put("failed_step", fail ?: if (gotFirst) JSONObject.NULL else "first_frame_$nextId")
                            .put("switch_ms", switchMs)
                            .put("front_frames_delta", frontAfter - frontBefore)
                            .put("rear_snapshot", nextRear.toJson())
                        steps.put(stepJson)
                        progress("dual_switch_step", stepJson)
                        currentId = nextId
                    }
                }
            }
        } catch (error: Exception) {
            exceptionText = "${error.javaClass.name}: ${error.message}"
        } finally {
            activeRear?.close()
            front.close()
        }
        return JSONObject()
            .put("front_size", frontSize)
            .put("repetitions", repetitions)
            .put("hold_seconds", holdSeconds)
            .put("failed_step", failedStep ?: JSONObject.NULL)
            .put("exception", exceptionText ?: JSONObject.NULL)
            .put("switch_2_to_3_ms", SampleSummary.toJsonOrNull(switchTimes2To3))
            .put("switch_3_to_2_ms", SampleSummary.toJsonOrNull(switchTimes3To2))
            .put("front", front.toJson())
            .put("steps", steps)
            .put("device_errors", JSONArray(runner.deviceErrors.toList()))
            .put("thermal_before", thermalBefore)
            .put("thermal_after", ThermalSnapshot.capture(appContext))
    }

    private companion object {
        const val REAR_EXPOSURE_NS = 8_000_000L
        const val FRONT_EXPOSURE_NS = 16_000_000L
        const val ISO = 400
        const val FRAME_DURATION_60_NS = 16_666_667L
        const val FRAME_DURATION_30_NS = 33_333_333L
    }
}
