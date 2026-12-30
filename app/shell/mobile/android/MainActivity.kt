package io.github.orion2809.nacre

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PersistableBundle
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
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

class MainActivity : TauriActivity() {
    private var web: WebView? = null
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

    override fun onCreate(savedInstanceState: Bundle?) {
        // Android took the screen away while the app went on in the background, and now wants a new
        // one. The page and its engine can't move into it, so the whole app starts again.
        if (opened) startAgain()
        opened = true
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // Some phones read along what apps show, to suggest things later. Not here.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            getSystemService(ContentCaptureManager::class.java)?.isContentCaptureEnabled = false
        }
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

    private fun startAgain() {
        startActivity(Intent.makeRestartActivityTask(componentName))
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
        if (lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) startAgain() else finish()
        return true
    }

    override fun onDestroy() {
        CallService.set(this, call = false, stay = false)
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

    private companion object {
        /** Whether this process has had a screen before. */
        var opened = false
    }

    private fun tell() {
        web?.evaluateJavascript("window.nacreBars && window.nacreBars($top, $bottom)", null)
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        web = webView
        sizeText(resources.configuration)
        webView.addJavascriptInterface(Screen(), "NacreScreen")
    }

    /** What the page may call. */
    inner class Screen {
        @JavascriptInterface
        fun ready() = runOnUiThread {
            // The last one that was added is asked first, and the framework has one of its own.
            back.remove()
            onBackPressedDispatcher.addCallback(this@MainActivity, back)
            tell()
        }

        /** What goes on while another app is in front. Called again when the camera is turned on. */
        @JavascriptInterface
        fun keep(call: Boolean, connected: Boolean) = runOnUiThread { CallService.set(this@MainActivity, call, connected) }

        /**
         * A phone that lies on a table for a while cuts every app off from the network, also one that shows
         * a notice. Messages would come hours later, and calls not at all. Only the person can allow it.
         */
        @JavascriptInterface
        fun always() = runOnUiThread {
            if (getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)) return@runOnUiThread
            try {
                startActivity(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName")))
            } catch (error: ActivityNotFoundException) {
                Log.w("Nacre", "This phone has no question about the battery")
            }
        }

        /** No pictures of the screen, also not in the list of open apps, and no presses through what another app lays over it. */
        @JavascriptInterface
        fun shield(on: Boolean) = runOnUiThread {
            if (on) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE) else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            web?.filterTouchesWhenObscured = on
        }

        /** Says that it's a secret: the system then doesn't show it, and keyboards that keep what was copied leave it out. */
        @JavascriptInterface
        fun copySecret(text: String) = runOnUiThread {
            val secret = ClipData.newPlainText("", text)
            secret.description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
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
