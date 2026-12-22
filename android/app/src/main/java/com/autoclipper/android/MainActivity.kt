package com.autoclipper.android

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.view.Gravity
import android.view.View
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import org.json.JSONObject

class MainActivity : AppCompatActivity() {
    private lateinit var rootContainer: FrameLayout
    private lateinit var webView: WebView
    private lateinit var splashOverlay: LinearLayout
    private lateinit var statusText: TextView
    private lateinit var jsBridge: AndroidJsBridge

    private var activeBaseUrl: String? = null
    private var loadedUrl: String? = null
    private var pendingCookiesReqId: String? = null

    private val notificationPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { /* Service runs regardless */ }

    private val cookiesPickerLauncher = registerForActivityResult(
        ActivityResultContracts.OpenDocument(),
    ) { uri -> handleCookiesUri(uri) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        buildLayout()
        configureWebView()
        requestNotificationPermissionIfNeeded()
        startEngineService()
        observeEngineState()
        AppUpdater.checkForUpdate(this, lifecycleScope, silent = true)

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (::webView.isInitialized && webView.canGoBack()) {
                        webView.goBack()
                    } else {
                        isEnabled = false
                        onBackPressedDispatcher.onBackPressed()
                    }
                }
            },
        )
    }

    private fun buildLayout() {
        rootContainer = FrameLayout(this).apply {
            setBackgroundColor(Color.parseColor("#09090B"))
        }

        webView = WebView(this).apply {
            visibility = View.INVISIBLE
            setBackgroundColor(Color.parseColor("#09090B"))
        }

        val progress = ProgressBar(this).apply { isIndeterminate = true }
        val title = TextView(this).apply {
            text = "Auto Video Clipper Studio"
            setTextColor(Color.parseColor("#F4F4F5"))
            textSize = 18f
            gravity = Gravity.CENTER
            setPadding(0, 24, 0, 8)
        }
        statusText = TextView(this).apply {
            text = getString(R.string.notif_text_starting)
            setTextColor(Color.parseColor("#A1A1AA"))
            textSize = 13f
            gravity = Gravity.CENTER
            setPadding(48, 0, 48, 0)
        }

        splashOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.parseColor("#09090B"))
            addView(progress)
            addView(title)
            addView(statusText)
        }

        rootContainer.addView(
            webView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )
        rootContainer.addView(
            splashOverlay,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )
        setContentView(rootContainer)
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun configureWebView() {
        jsBridge = AndroidJsBridge(
            activity = this,
            webView = webView,
            scope = lifecycleScope,
            baseUrlProvider = { activeBaseUrl },
            onRequestCookiesPicker = { reqId ->
                pendingCookiesReqId = reqId
                cookiesPickerLauncher.launch(arrayOf("text/plain", "*/*"))
            },
        )

        webView.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            mediaPlaybackRequiresUserGesture = false
            allowFileAccess = false
            allowContentAccess = true
            mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
            cacheMode = WebSettings.LOAD_DEFAULT
        }

        webView.addJavascriptInterface(jsBridge, "AndroidBridge")
        webView.webChromeClient = WebChromeClient()
        webView.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(
                view: WebView?,
                request: WebResourceRequest?,
            ): Boolean {
                val uri = request?.url ?: return false
                val host = uri.host ?: ""
                if (host == "127.0.0.1" || host == "localhost") {
                    return false
                }
                jsBridge.openExternalUrl(uri.toString())
                return true
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                if (url != null && (url.startsWith("http://127.0.0.1") || url.startsWith("http://localhost"))) {
                    splashOverlay.visibility = View.GONE
                    webView.visibility = View.VISIBLE
                }
            }
        }
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) {
                notificationPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
    }

    private fun startEngineService() {
        val intent = Intent(this, ClipperForegroundService::class.java)
        ContextCompat.startForegroundService(this, intent)
    }

    private fun observeEngineState() {
        lifecycleScope.launch {
            ClipperForegroundService.globalState.collect { state ->
                when (state) {
                    is EngineState.Starting -> {
                        statusText.text = getString(R.string.notif_text_starting)
                    }
                    is EngineState.Ready -> {
                        activeBaseUrl = state.baseUrl
                        if (loadedUrl != state.baseUrl) {
                            loadedUrl = state.baseUrl
                            statusText.text = "Membuka Studio..."
                            webView.loadUrl(state.baseUrl)
                        }
                    }
                    is EngineState.Error -> {
                        splashOverlay.visibility = View.VISIBLE
                        webView.visibility = View.INVISIBLE
                        statusText.text = "Gagal memulai engine:\n${state.message}"
                    }
                }
            }
        }
    }

    private fun handleCookiesUri(uri: Uri?) {
        val reqId = pendingCookiesReqId ?: return
        pendingCookiesReqId = null
        if (uri == null) {
            jsBridge.resolveJs(reqId, JSONObject().put("ok", false))
            return
        }
        lifecycleScope.launch(Dispatchers.IO) {
            val payload = try {
                val filename = resolveDisplayName(uri) ?: "cookies.txt"
                val content = contentResolver.openInputStream(uri)?.bufferedReader()
                    ?.use { it.readText() }
                    ?: throw IllegalStateException("Tidak dapat membaca file cookies.")
                JSONObject()
                    .put("ok", true)
                    .put("filename", filename)
                    .put("content", content)
            } catch (e: Exception) {
                JSONObject().put("ok", false).put("error", e.message ?: "Gagal membaca file.")
            }
            jsBridge.resolveJs(reqId, payload)
        }
    }

    private fun resolveDisplayName(uri: Uri): String? {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) return cursor.getString(idx)
                }
            }
        return null
    }
}
