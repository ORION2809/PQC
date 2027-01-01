package io.github.orion2809.nacre

import android.Manifest
import android.annotation.SuppressLint
import android.app.NotificationManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.AudioRecordingConfiguration
import android.media.MediaRecorder
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.util.Log
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.view.contentcapture.ContentCaptureManager
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.Lifecycle
import org.json.JSONObject

class MainActivity : TauriActivity() {
    private var web: WebView? = null
    private var shielded = false
    private var guarded = false
    private var top = 0f
    private var bottom = 0f

    /** Asks the page first: it knows what lies on top. The app stays open in the background. */
    private val back = object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
            val page = web ?: return leave()
            page.evaluateJavascript("window.nacreBack ? window.nacreBack() : false") { if (it != "true") leave() }
        }
    }

    private fun leave() {
        moveTaskToBack(true)
    }

    /** The chat of the notification that started the app. The page asks for it once it's there: nobody
     *  listens yet when the plugin tells of it. */
    private var pressed = ""

    private fun chatOf(intent: Intent?): String {
        intent?.getStringExtra(PRESSED)?.let { return it }
        // The plugin's own way to write it.
        val notification = intent?.getStringExtra("LocalNotficationObject") ?: return ""
        return runCatching { JSONObject(notification).getJSONObject("extra").getString("room") }.getOrDefault("")
    }

    /** From then on the page hears of a press from the plugin. */
    private var pageAsked = false

    /** Android ended the app in the background, and a notification brings its old screen back: the press comes after it. */
    @Suppress("PARAMETER_NAME_CHANGED_ON_OVERRIDE")
    override fun onNewIntent(given: Intent) {
        val intent = readable(given)
        super.onNewIntent(intent)
        if (!pageAsked) chatOf(intent).let { if (it.isNotEmpty()) pressed = it }
    }

    /** Any app can start this one. Until Android 12, something in there that nobody here knows would end the app, and a call with it. */
    private fun readable(given: Intent?): Intent {
        val isReadable = runCatching { given?.extras?.size() }.isSuccess
        return given.takeIf { isReadable } ?: Intent(Intent.ACTION_MAIN).setClass(this, MainActivity::class.java)
    }

    /** Words around a button can come from another app, which leaves only the button itself open. From Android 12 on
     *  none can lie over this one, and before Android 10 nobody says so. */
    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        val isHalfCovered = Build.VERSION.SDK_INT in Build.VERSION_CODES.Q..Build.VERSION_CODES.R &&
            event.flags and MotionEvent.FLAG_WINDOW_IS_PARTIALLY_OBSCURED != 0
        if (!isHalfCovered || !guarded) return super.dispatchTouchEvent(event)
        if (event.actionMasked == MotionEvent.ACTION_DOWN) web?.evaluateJavascript("window.nacreCovered?.()", null)
        return true
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        intent = readable(intent)
        // Not once more when Android brings an old screen back, or starts the app from the list of recent ones.
        val recent = (intent?.flags ?: 0) and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (savedInstanceState == null && !recent) pressed = chatOf(intent)
        // Android took the screen away while the app went on in the background, and now wants a new
        // one. The page and its engine can't move into it, so the whole app starts again.
        if (opened) startAgain()
        opened = true
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        CallService.isOpen(this)
        // From before, when Android ended the app while it rang. The page announces what still rings.
        CallService.ringNoMore(this)
        // Some phones read along what apps show, to suggest things later. Not here.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            getSystemService(ContentCaptureManager::class.java)?.isContentCaptureEnabled = false
        }
        // The list of open apps would keep a picture of the chat, also of what is deleted or disappears meanwhile.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) setRecentsScreenshotEnabled(false)
        // What another app lays over this one could show other words around a button than are there.
        // Before Android 12 nothing keeps it away, and only presses through it are refused.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) window.setHideOverlayWindows(true)
        // The page draws behind the bars and keeps its content clear of them. The keyboard makes it smaller.
        val content = findViewById<View>(android.R.id.content)
        ViewCompat.setOnApplyWindowInsetsListener(content) { view, all ->
            val bars = all.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            val keyboard = all.getInsets(WindowInsetsCompat.Type.ime()).bottom
            view.setPadding(bars.left, 0, bars.right, keyboard)
            val density = resources.displayMetrics.density
            top = bars.top / density
            bottom = if (keyboard > 0) 0f else bars.bottom / density
            tell()
            WindowInsetsCompat.CONSUMED
        }
    }

    private var looked = false

    /** The page takes a copied recovery key back when the person returns. If Android ended the app meanwhile, that page is gone. */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || looked) return
        looked = true
        val clipboard = getSystemService(ClipboardManager::class.java)
        if (clipboard.primaryClipDescription?.extras?.getBoolean(COPIED_HERE) == true) clipboard.clearPrimaryClip()
    }

    private fun startAgain() {
        startActivity(Intent.makeRestartActivityTask(componentName).putExtra(PRESSED, pressed))
        Runtime.getRuntime().exit(0)
    }

    /**
     * Android ended the process that draws the page, mostly because the phone ran out of memory. In front
     * of the person's eyes the app starts again. Behind another app it may not, so it does when it's opened.
     * One that goes right after the start would do so for ever, and Android closes the app then.
     */
    fun pageGone(): Boolean {
        Log.w("Nacre", "The page is gone")
        if (SystemClock.elapsedRealtime() - Process.getStartElapsedRealtime() < 15_000) return false
        web = null
        Ring.set(this, false)
        if (lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) startAgain()
        else {
            CallService.sayClosed(this)
            finish()
        }
        return true
    }

    override fun onDestroy() {
        Ring.set(this, false)
        atEar(false)
        listen(false)
        CallService.set(this, call = false, stay = false, offline = false)
        // Not when the phone is turned, or the app is made anew for another reason.
        if (!isChangingConfigurations) CallService.sayClosed(this)
        super.onDestroy()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        sizeText(newConfig)
    }

    /** As large as the person has set it for the whole phone. */
    private fun sizeText(now: Configuration) {
        web?.settings?.textZoom = (now.fontScale * 100).toInt()
    }

    companion object {
        private const val PRESSED = "nacre.pressed"
        /** On what this app has copied. */
        private const val COPIED_HERE = "nacre.copied"
        /** Whether this process has had a screen before. */
        var opened = false
            private set
        /** Whether the person sees the app. */
        @Volatile var inFront = false
            private set
    }

    private fun tell() {
        web?.evaluateJavascript("window.nacreBars && window.nacreBars($top, $bottom)", null)
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        web = webView
        sizeText(resources.configuration)
        webView.addJavascriptInterface(Screen(), "NacreScreen")
        // Until the page says that it's one to be filled.
        webView.importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        // Any app can talk somebody into the right to read the screen. From here on only real reading aids see what's written.
        if (Build.VERSION.SDK_INT >= 34) webView.setAccessibilityDataSensitive(View.ACCESSIBILITY_DATA_SENSITIVE_YES)
    }

    /** Whoever speaks a voice message doesn't want the music of another app in it. */
    private val speaks = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE)
        .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build())
        // A call on the phone takes it, and the microphone with it. The app goes on with silence, and nobody tells it.
        .setOnAudioFocusChangeListener({ now ->
            if (now == AudioManager.AUDIOFOCUS_LOSS || now == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) web?.evaluateJavascript("window.nacreSilenced && window.nacreSilenced()", null)
        }, Handler(Looper.getMainLooper()))
        .build()

    /** The same for a call. Whoever takes it away is mostly another call. */
    private val talks by lazy {
        AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build())
            .setOnAudioFocusChangeListener({ }, Handler(Looper.getMainLooper()))
            .build()
    }

    private val near by lazy {
        val power = getSystemService(PowerManager::class.java)
        val level = PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK
        if (power.isWakeLockLevelSupported(level)) power.newWakeLock(level, "nacre:ear").apply { setReferenceCounted(false) } else null
    }

    /** The page wants it dark at the ear. In front of another app, a hand over the phone would darken that one. */
    @Volatile private var wantsDark = false

    override fun onStart() {
        super.onStart()
        inFront = true
        atEar(wantsDark)
    }

    override fun onStop() {
        inFront = false
        // With the screen off it's the ear itself that did this.
        val isOn = getSystemService(android.hardware.display.DisplayManager::class.java)
            .getDisplay(android.view.Display.DEFAULT_DISPLAY)?.state == android.view.Display.STATE_ON
        if (isOn) atEar(false)
        super.onStop()
    }

    /** What the page can't see by itself during a call. */
    private var stopListening: (() -> Unit)? = null

    private fun listen(call: Boolean) {
        if (call == (stopListening != null)) return
        stopListening?.invoke()
        stopListening = null
        if (!call) return
        val audio = getSystemService(AudioManager::class.java)
        val devices = object : AudioDeviceCallback() {
            // Android also tells of those that are there already.
            override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) {
                web?.evaluateJavascript("window.nacreDevices && window.nacreDevices()", null)
            }
            // The sound would go on from the loud speaker, and the button says that it's at the ear.
            override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) {
                web?.evaluateJavascript("window.nacreDevices && window.nacreDevices()", null)
            }
        }
        audio.registerAudioDeviceCallback(devices, Handler(Looper.getMainLooper()))
        var silence = {}
        // Otherwise the music that stopped for the ring goes on into the call.
        audio.requestAudioFocus(talks)
        var onPhone = false
        // A call in another app gets the microphone, and this one only silence without a word. Each app's recording is
        // in the list, but not whose it is. One that was there before this call is somebody else's.
        val began = SystemClock.elapsedRealtime()
        var silent = false
        var before = false
        val look = { mode: Int ->
            if (onPhone != (mode == AudioManager.MODE_IN_CALL || silent)) {
                onPhone = !onPhone
                web?.evaluateJavascript("window.nacrePhoneCall && window.nacrePhoneCall($onPhone)", null)
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val listener = AudioManager.OnModeChangedListener { mode -> look(mode) }
            audio.addOnModeChangedListener(mainExecutor, listener)
            silence = { audio.removeOnModeChangedListener(listener) }
        } else {
            // Before Android 12 nobody tells.
            val clock = Handler(Looper.getMainLooper())
            val again = object : Runnable {
                override fun run() {
                    look(audio.mode)
                    clock.postDelayed(this, 1000)
                }
            }
            clock.postDelayed(again, 1000)
            silence = { clock.removeCallbacks(again) }
        }
        val records = if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) null else object : AudioManager.AudioRecordingCallback() {
            override fun onRecordingConfigChanged(all: MutableList<AudioRecordingConfiguration>) {
                val voices = all.filter { it.clientAudioSource == MediaRecorder.AudioSource.VOICE_COMMUNICATION }
                val some = voices.size > 1 && voices.any { it.isClientSilenced }
                if (SystemClock.elapsedRealtime() - began < 10_000) before = some else if (!some) before = false
                silent = some && !before
                look(audio.mode)
            }
        }
        if (records != null) audio.registerAudioRecordingCallback(records, Handler(Looper.getMainLooper()))
        // One that goes on already isn't told, and neither is the end of one after this call.
        look(audio.mode)
        stopListening = {
            audio.unregisterAudioDeviceCallback(devices)
            if (records != null) audio.unregisterAudioRecordingCallback(records)
            audio.abandonAudioFocusRequest(talks)
            silence()
            silent = false
            look(AudioManager.MODE_NORMAL)
        }
    }

    @SuppressLint("WakelockTimeout")
    @Synchronized
    private fun atEar(on: Boolean) {
        try {
            if (on) near?.acquire() else if (near?.isHeld == true) near?.release(PowerManager.RELEASE_FLAG_WAIT_FOR_NO_PROXIMITY)
        } catch (problem: RuntimeException) {
            Log.w("Nacre", "The screen stays as it is at the ear", problem)
        }
    }

    /** What the page may call. */
    inner class Screen {
        @JavascriptInterface
        fun records(on: Boolean) {
            val audio = getSystemService(AudioManager::class.java)
            if (!on) audio.abandonAudioFocusRequest(speaks)
            else audio.requestAudioFocus(speaks)
        }

        /** Which chat the person wants to see, or nothing. Only once. */
        @JavascriptInterface
        fun pressed() = pressed.also {
            pressed = ""
            pageAsked = true
        }

        /** Whether a notification of this kind would show. The person can turn off all of them or one kind in Android's settings. */
        @JavascriptInterface
        fun shows(kind: String): Boolean {
            val manager = getSystemService(NotificationManager::class.java)
            return manager.areNotificationsEnabled() && manager.getNotificationChannel(kind)?.importance != NotificationManager.IMPORTANCE_NONE
        }

        @JavascriptInterface
        fun ready() = runOnUiThread {
            // The last one that was added is asked first, and the framework has one of its own.
            back.remove()
            onBackPressedDispatcher.addCallback(this@MainActivity, back)
            tell()
        }

        /** What goes on while another app is in front. Called again when the camera is turned on. */
        @JavascriptInterface
        fun keep(call: Boolean, connected: Boolean, offline: Boolean) = runOnUiThread {
            listen(call)
            CallService.set(this@MainActivity, call, connected, offline)
        }

        @JavascriptInterface
        fun ring(on: Boolean) = Ring.set(this@MainActivity, on)

        /** Whether the person is being asked now if calls may use the Bluetooth headset that is connected.
         *  Without that the page only knows the phone's own microphone and speaker. */
        @JavascriptInterface
        fun headset(): Boolean {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return false
            if (checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED) return false
            val kinds = setOf(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP, AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET)
            if (getSystemService(AudioManager::class.java).getDevices(AudioManager.GET_DEVICES_OUTPUTS).none { it.type in kinds }) return false
            runOnUiThread {
                requestPermissions(arrayOf(Manifest.permission.BLUETOOTH_CONNECT)) { web?.evaluateJavascript("window.nacreHeadset && window.nacreHeadset()", null) }
            }
            return true
        }

        /** In a call without pictures the screen goes dark at the ear, so that a cheek presses nothing. */
        @JavascriptInterface
        fun ear(on: Boolean) {
            wantsDark = on
            if (!on || lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) atEar(on)
        }

        /** While someone speaks a voice message or looks at somebody in a call. */
        @JavascriptInterface
        fun awake(on: Boolean) = runOnUiThread {
            if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }

        /** Whether to say so when the app isn't open any more, and nothing can reach the person. */
        @JavascriptInterface
        fun expects(on: Boolean) = CallService.expects(this@MainActivity, on)

        /** No pictures of the screen, also not in the list of open apps, and no presses through what another app lays over it. */
        @JavascriptInterface
        fun shield(on: Boolean) = runOnUiThread {
            if (on) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE) else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            shielded = on
            web?.filterTouchesWhenObscured = shielded || guarded
        }

        /** No presses through what another app lays over it, while the app asks something. */
        @JavascriptInterface
        fun guard(on: Boolean) = runOnUiThread {
            guarded = on
            web?.filterTouchesWhenObscured = shielded || guarded
        }

        /** Whether the phone's password manager may read and fill what stands in the page. It gets all fields of it. */
        @JavascriptInterface
        fun fills(on: Boolean) = runOnUiThread {
            web?.importantForAutofill = if (on) View.IMPORTANT_FOR_AUTOFILL_AUTO else View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        }

        /** Says that it's a secret: the system then doesn't show it, and keyboards that keep what was copied leave it out. */
        @JavascriptInterface
        fun copySecret(text: String) = runOnUiThread {
            val secret = ClipData.newPlainText("", text)
            secret.description.extras = PersistableBundle().apply {
                putBoolean("android.content.extra.IS_SENSITIVE", true)
                putBoolean(COPIED_HERE, true)
            }
            getSystemService(ClipboardManager::class.java).setPrimaryClip(secret)
        }

        /** The clock and the signs in the bars have to stand out from the app's own colors. */
        @JavascriptInterface
        fun dark(on: Boolean) = runOnUiThread {
            WindowCompat.getInsetsController(window, window.decorView).apply {
                isAppearanceLightStatusBars = !on
                isAppearanceLightNavigationBars = !on
            }
        }
    }
}
