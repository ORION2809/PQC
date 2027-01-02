package io.github.orion2809.nacre

import android.Manifest
import android.app.AlarmManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log

/**
 * Keeps the app running while another one is in front, for two reasons.
 *
 * A call: without this Android takes the microphone away after a minute.
 *
 * Messages and calls that come in: other apps are woken by Google's push service, which then knows
 * when someone writes to whom. This app stays connected to its own server instead.
 *
 * The notice that Android asks for never says who is in a call or who writes.
 *
 * It only works while the app is open. When that ends without the person having it in mind, a quiet
 * notice says so: otherwise they would wait for calls that can't come.
 */
class CallService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null) {
            // Android ended the app, mostly because it needed the memory, and brought back only this.
            if (!MainActivity.opened) sayClosed(this)
            // Not if the page has asked for the service again meanwhile.
            stopSelf(startId)
            return START_NOT_STICKY
        }
        val call = intent.getBooleanExtra(CALL, false)
        offline = intent.getBooleanExtra(OFFLINE, false)
        val shown = show(call, kinds(call)) || show(call, waiting())
        starting = false
        if (!shown || !wanted) stopSelf()
        return START_STICKY
    }

    /** When the app is swiped away its page is gone, and with it the call and the connection. */
    override fun onTaskRemoved(rootIntent: Intent?) {
        stopSelf()
        sayClosed(this)
    }

    /** A phone that lies there sleeps between two signs of life. When it moves from one network to another it would go on
     *  sleeping with a connection that is gone, and a call that comes in just then wouldn't ring. */
    private val awhile by lazy { getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "nacre:network").apply { setReferenceCounted(false) } }
    private val networks = object : ConnectivityManager.NetworkCallback() {
        // Each time counts from anew, also a shorter one.
        override fun onAvailable(network: Network) = if (retries) retry() else stayAwake()
        override fun onLost(network: Network) = if (retries) retry() else stayAwake()
    }
    private var listens = false

    private fun stayAwake(time: Long = 20_000) = awhile.acquire(time)

    /** The connection broke, and the network is still there. The app tries again after up to half a minute, and the
     *  clock that it waits by stands still while the phone sleeps. Nothing would wake it: there's no connection left
     *  that something could come through. */
    private fun retry() {
        stayAwake(60_000)
        lookLater()
    }

    private val look by lazy { PendingIntent.getBroadcast(this, 0, Intent(this, LookAgain::class.java), PendingIntent.FLAG_IMMUTABLE) }
    private fun lookLater() {
        // Without any network there's nothing to try, and Android says when there's one.
        if (getSystemService(ConnectivityManager::class.java).activeNetwork == null) return
        getSystemService(AlarmManager::class.java).setAndAllowWhileIdle(AlarmManager.ELAPSED_REALTIME_WAKEUP, SystemClock.elapsedRealtime() + 10 * 60_000, look)
    }

    override fun onCreate() {
        super.onCreate()
        here = this
        if (retries) retry()
        try {
            getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(networks)
            listens = true
        } catch (error: RuntimeException) {
            Log.w("Nacre", "Android doesn't say when the network changes: ${error.javaClass.simpleName}")
        }
    }

    override fun onDestroy() {
        running = false
        here = null
        getSystemService(AlarmManager::class.java).cancel(look)
        if (listens) getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(networks)
        if (awhile.isHeld) awhile.release()
        super.onDestroy()
    }

    private fun show(call: Boolean, kinds: Int): Boolean = try {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) startForeground(ID, notice(call), kinds)
        else startForeground(ID, notice(call))
        running = true
        true
    } catch (error: Exception) {
        Log.w("Nacre", "Android refuses to keep the app in the background: ${error.javaClass.simpleName}")
        false
    }

    private fun allowed(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    private fun waiting() =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        else ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK

    private fun kinds(call: Boolean): Int {
        if (!call) return waiting()
        var kinds = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        if (allowed(Manifest.permission.RECORD_AUDIO)) kinds = kinds or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        if (allowed(Manifest.permission.CAMERA)) kinds = kinds or ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        return kinds
    }

    private fun notice(call: Boolean): Notification {
        val channel = if (call) "call" else "connected"
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            if (call) NotificationChannel(channel, "Calls under way", NotificationManager.IMPORTANCE_LOW)
            else NotificationChannel(channel, "Staying connected", NotificationManager.IMPORTANCE_MIN)
        )
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, channel)
            .setSmallIcon(R.drawable.ic_stat_nacre)
            .setContentTitle(if (call) "You’re in a call" else if (offline) "No connection" else "Nacre stays open")
            .setContentText(if (call) "Tap to go back to it." else if (offline) "Nacre tries again by itself." else "So messages and calls reach you, as long as there’s a connection.")
            .setContentIntent(open)
            .setCategory(if (call) Notification.CATEGORY_CALL else Notification.CATEGORY_SERVICE)
            .setOngoing(true)
            .setShowWhen(false)
            .build()
    }

    companion object {
        private const val ID = 1
        private const val CLOSED = 2
        private const val CALL = "call"
        private const val OFFLINE = "offline"
        /** For so long that the notice mustn’t promise anything. */
        private var offline = false
        private var running = false
        /** Android was asked for the service and it isn't up yet. */
        private var starting = false
        private var wanted = false
        /** There's no connection at the moment. */
        private var retries = false
        private var here: CallService? = null

        fun retries(on: Boolean) {
            val began = on && !retries
            retries = on
            val service = here ?: return
            if (began) service.retry()
            if (!on) service.getSystemService(AlarmManager::class.java).cancel(service.look)
        }

        fun lookAgain() {
            if (retries) here?.retry()
        }

        private fun remembered(context: Context) = context.getSharedPreferences("closed", Context.MODE_PRIVATE)

        /** Whether someone is signed in and wants to be reached while another app is open. */
        fun expects(context: Context, on: Boolean) = remembered(context).edit().putBoolean("expects", on).apply()

        fun isOpen(context: Context) = context.getSystemService(NotificationManager::class.java).cancel(CLOSED)

        /** One that rang stays there otherwise: the page that would take it back is gone, and nobody can wipe it away. */
        fun ringNoMore(context: Context) {
            val manager = context.getSystemService(NotificationManager::class.java)
            for (one in manager.activeNotifications) if (one.notification.channelId == "calls" && one.isOngoing) manager.cancel(one.tag, one.id)
        }

        fun sayClosed(context: Context) {
            ringNoMore(context)
            // An older version never wrote it down. Then whoever is signed in gets the notice, this once.
            val signedIn = java.io.File(context.applicationInfo.dataDir, "engine/session.sealed").exists()
            if (!remembered(context).getBoolean("expects", signedIn)) return
            val manager = context.getSystemService(NotificationManager::class.java)
            manager.createNotificationChannel(NotificationChannel("closed", "When the app is closed", NotificationManager.IMPORTANCE_LOW))
            val open = PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE)
            val notice = Notification.Builder(context, "closed")
                .setSmallIcon(R.drawable.ic_stat_nacre)
                .setContentTitle("Nacre is closed")
                .setContentText("Open it to get messages and calls.")
                .setContentIntent(open)
                .setAutoCancel(true)
                .setShowWhen(false)
                .build()
            manager.notify(CLOSED, notice)
        }

        fun set(context: Context, call: Boolean, stay: Boolean, offline: Boolean) {
            wanted = call || stay
            // Android closes the whole app when a service that it was asked for is stopped before it
            // showed its notice. This one stops itself as soon as it did.
            if (!wanted && starting) return
            val service = Intent(context, CallService::class.java).putExtra(CALL, call).putExtra(OFFLINE, offline)
            try {
                when {
                    !wanted -> context.stopService(service)
                    running -> context.startService(service)
                    else -> {
                        starting = true
                        context.startForegroundService(service)
                    }
                }
            } catch (error: Exception) {
                // Android refuses this when the app isn't in front.
                starting = false
                Log.w("Nacre", "Android refuses to keep the app in the background: ${error.javaClass.simpleName}")
            }
        }
    }
}

/** While there's no connection the phone wakes up now and then, and the app tries again. */
class LookAgain : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) = CallService.lookAgain()
}

/** The phone was started again, or the app was updated. Nothing may open it then but the person. */
class AfterStart : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        // Android says so minutes after the start, and the person may have opened the app by then.
        if (MainActivity.opened) return
        if (intent.action in listOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED)) CallService.sayClosed(context)
    }
}
