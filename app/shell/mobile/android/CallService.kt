package io.github.orion2809.nacre

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Keeps a call going while another app is in front. Without it Android takes the microphone away
 * after a minute. The notice doesn't say who is in the call.
 */
class CallService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) startForeground(ID, notice(), kinds())
            else startForeground(ID, notice())
        } catch (error: Exception) {
            // The call goes on, but only for as long as the app is in front.
            android.util.Log.w("Nacre", "The call can't stay in the background: ${error.javaClass.simpleName}")
            stopSelf()
        }
        return START_NOT_STICKY
    }

    /** When the app is swiped away its page is gone, and with it the call. */
    override fun onTaskRemoved(rootIntent: Intent?) = stopSelf()

    private fun allowed(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    private fun kinds(): Int {
        var kinds = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        if (allowed(Manifest.permission.RECORD_AUDIO)) kinds = kinds or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        if (allowed(Manifest.permission.CAMERA)) kinds = kinds or ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        return kinds
    }

    private fun notice(): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "Calls under way", NotificationManager.IMPORTANCE_LOW))
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_sys_phone_call)
            .setContentTitle("You’re in a call")
            .setContentText("Tap to go back to it.")
            .setContentIntent(open)
            .setCategory(Notification.CATEGORY_CALL)
            .setOngoing(true)
            .build()
    }

    companion object {
        private const val ID = 1
        private const val CHANNEL = "call"

        fun set(context: Context, on: Boolean) {
            val service = Intent(context, CallService::class.java)
            try {
                if (on) context.startForegroundService(service) else context.stopService(service)
            } catch (error: Exception) {
                // Android refuses this when the app isn't in front.
                android.util.Log.w("Nacre", "The call can't stay in the background: ${error.javaClass.simpleName}")
            }
        }
    }
}
