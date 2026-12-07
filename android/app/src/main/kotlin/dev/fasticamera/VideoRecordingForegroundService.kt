package dev.fasticamera

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.util.Log

/**
 * ForegroundService на время активной видеозаписи и финализации контейнера (VD19, решение A2).
 *
 * Защищает процесс от заморозки OxygenOS (`isFrozen`) при сворачивании, погасшем экране или
 * входящем звонке до тех пор, пока `MediaMuxer.stop()` и публикация `MediaStore` не завершены.
 * На Android 14+ (API 34+) флаг `FOREGROUND_SERVICE_TYPE_MICROPHONE` включается строго при
 * наличии разрешения `RECORD_AUDIO` и только если запись идёт со звуком.
 */
class VideoRecordingForegroundService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            Log.w(LOG_TAG, "VideoRecordingForegroundService: нет разрешения CAMERA — остановка")
            stopSelf()
            return START_NOT_STICKY
        }

        val includeMic = intent?.getBooleanExtra(EXTRA_INCLUDE_MICROPHONE, false) == true &&
            checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED

        ensureChannel()
        val notification = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Fasticamera")
            .setContentText("Recording video")
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setOngoing(true)
            .build()

        val fgsType = if (includeMic) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        } else {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        }

        try {
            startForeground(NOTIFICATION_ID, notification, fgsType)
        } catch (error: Throwable) {
            Log.e(LOG_TAG, "startForeground failed", error)
            stopSelf()
        }
        return START_NOT_STICKY
    }

    private fun ensureChannel() {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Video Recording",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                setShowBadge(false)
                setSound(null, null)
            }
            nm.createNotificationChannel(channel)
        }
    }

    companion object {
        private const val LOG_TAG = "Fasticamera"
        private const val CHANNEL_ID = "fasticamera_video_recording"
        private const val NOTIFICATION_ID = 4201
        private const val ACTION_START = "dev.fasticamera.action.START_VIDEO_FGS"
        private const val ACTION_STOP = "dev.fasticamera.action.STOP_VIDEO_FGS"
        private const val EXTRA_INCLUDE_MICROPHONE = "include_microphone"

        fun start(context: Context, includeMicrophone: Boolean) {
            val intent = Intent(context, VideoRecordingForegroundService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_INCLUDE_MICROPHONE, includeMicrophone)
            }
            context.startForegroundService(intent)
        }

        fun stop(context: Context) {
            val intent = Intent(context, VideoRecordingForegroundService::class.java).apply {
                action = ACTION_STOP
            }
            context.stopService(intent)
        }
    }
}
