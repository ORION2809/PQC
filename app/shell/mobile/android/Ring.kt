package io.github.orion2809.nacre

import android.app.NotificationManager
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.util.Log
import kotlin.math.PI
import kotlin.math.exp
import kotlin.math.min
import kotlin.math.sin

/**
 * A call rings as calls do on this phone: as loud as its ringtone, and not at all when it's silent. A page
 * can only play its ring as if it were music, which goes on in a silent phone and is off where music is.
 */
object Ring {
    private const val RATE = 22_050
    private val how = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE)
        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
        .build()
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT).setAudioAttributes(how).build()
    private var plays: AudioTrack? = null

    /** A ring is over after 45 seconds. A page that hangs, or that the phone has put to sleep, doesn't say so. */
    private const val LONGEST = 50_000L
    private val clock = Handler(Looper.getMainLooper())
    private var end: Runnable? = null

    /** The same three notes as in the page, and then a pause. */
    private val notes: ShortArray by lazy {
        ShortArray(RATE * 22 / 10) { at ->
            val sum = doubleArrayOf(659.3, 830.6, 987.8).withIndex().sumOf { (index, high) ->
                val time = at.toDouble() / RATE - index * 0.18
                if (time < 0 || time > 1) 0.0 else sin(2 * PI * high * time) * min(1.0, time / 0.03) * exp(-6 * time)
            }
            (sum * 0.45 * Short.MAX_VALUE).toInt().coerceIn(-32_767, 32_767).toShort()
        }
    }

    /** The next one can begin to ring just when this one is over. */
    private fun later(wait: Long, then: () -> Unit): Runnable = object : Runnable {
        override fun run() = synchronized(Ring) { if (end === this) then() }
    }.also { clock.postDelayed(it, wait) }

    /** From Android 14 on a notice can be wiped away, also one that stays. Whoever does that doesn't want to hear the call.
     *  A missed call stands among the calls too, but not as one that stays. */
    private fun watch(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        var shown = false
        val mine = end
        val look = object : Runnable {
            override fun run() = synchronized(Ring) {
                if (end !== mine || mine == null) return@synchronized
                val isThere = manager.activeNotifications.any { it.notification.channelId == "calls" && it.isOngoing }
                if (shown && !isThere && !MainActivity.inFront) return@synchronized set(context, false)
                shown = isThere
                clock.postDelayed(this, 700)
                Unit
            }
        }
        clock.postDelayed(look, 700)
    }

    /** Whatever goes wrong here, the call still shows, and the phone's own sound for it comes with the notice. */
    @Synchronized
    fun set(context: Context, on: Boolean): Unit = set(context, on, SystemClock.elapsedRealtime() + LONGEST)

    private fun set(context: Context, on: Boolean, until: Long) {
        val audio = context.getSystemService(AudioManager::class.java)
        val shaker = context.getSystemService(Vibrator::class.java)
        end?.let(clock::removeCallbacks)
        end = null
        try {
            plays?.run { stop(); release() }
            plays = null
            if (!on) {
                shaker.cancel()
                audio.abandonAudioFocusRequest(focus)
                return
            }
            // Somebody has the phone at their ear, in a call of the phone's own or of another app. The notice says who calls.
            // That call can end while this one still rings, and after one of the app's own the microphone closes a moment later.
            if (audio.mode == AudioManager.MODE_IN_CALL || audio.mode == AudioManager.MODE_IN_COMMUNICATION) {
                if (SystemClock.elapsedRealtime() < until) end = later(500) { set(context.applicationContext, true, until) }
                return
            }
            // Somebody has set the calls of this app to silent in Android's settings. The phone goes by that for the notice only.
            val manager = context.getSystemService(NotificationManager::class.java)
            val channel = manager.getNotificationChannel("calls")
            // Nor by “Do not disturb”, which hides the notice: nobody would see what rings.
            val isQuiet = manager.currentInterruptionFilter in listOf(NotificationManager.INTERRUPTION_FILTER_PRIORITY, NotificationManager.INTERRUPTION_FILTER_ALARMS, NotificationManager.INTERRUPTION_FILTER_NONE)
            val mayDisturb = !isQuiet || channel?.canBypassDnd() == true
            val isNoticed = mayDisturb && (channel == null || channel.importance >= NotificationManager.IMPORTANCE_DEFAULT)
            // They can also choose “None” as its sound, and it may still shake.
            val isLoud = isNoticed && (channel == null || channel.sound != null)

            if (isLoud) audio.requestAudioFocus(focus)
            end = later(maxOf(0, until - SystemClock.elapsedRealtime())) { set(context.applicationContext, false) }
            watch(context.applicationContext)
            // The phone itself leaves this out when it's set to silent, or never to shake for calls.
            if (isNoticed && (channel == null || channel.shouldVibrate())) shaker.vibrate(VibrationEffect.createWaveform(longArrayOf(0, 400, 250, 400, 1150), 0), how)
            if (isLoud) plays = AudioTrack.Builder()
                .setAudioAttributes(how)
                .setAudioFormat(AudioFormat.Builder().setSampleRate(RATE).setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
                .setTransferMode(AudioTrack.MODE_STATIC)
                .setBufferSizeInBytes(notes.size * 2)
                .build()
                .apply {
                    write(notes, 0, notes.size)
                    setLoopPoints(0, notes.size, -1)
                    play()
                }
        } catch (problem: RuntimeException) {
            Log.w("Nacre", "The phone doesn't ring", problem)
        }
    }
}
