package com.autoclipper.android

import android.content.Intent
import android.net.Uri
import android.webkit.JavascriptInterface
import android.webkit.WebView
import com.yausername.youtubedl_android.YoutubeDL
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import org.json.JSONObject

class AndroidJsBridge(
    private val activity: MainActivity,
    private val webView: WebView,
    private val scope: CoroutineScope,
    private val baseUrlProvider: () -> String?,
    private val onRequestCookiesPicker: (reqId: String) -> Unit,
) {
    @JavascriptInterface
    fun isAndroid(): Boolean = true

    @JavascriptInterface
    fun saveClipToGallery(reqId: String, clipId: String, filename: String) {
        scope.launch(Dispatchers.IO) {
            val payload = try {
                val baseUrl = baseUrlProvider()
                    ?: throw IllegalStateException("Server lokal belum siap.")
                val info = MediaExportHelper.resolveClipFile(activity, baseUrl, clipId)
                val msg = MediaExportHelper.saveToGallery(
                    activity,
                    info.file,
                    filename.ifBlank { info.filename },
                )
                JSONObject().put("ok", true).put("message", msg)
            } catch (e: Exception) {
                JSONObject().put("ok", false).put("error", e.message ?: "Gagal menyimpan klip.")
            }
            resolveJs(reqId, payload)
        }
    }

    @JavascriptInterface
    fun shareClip(reqId: String, clipId: String, caption: String) {
        scope.launch(Dispatchers.IO) {
            try {
                val baseUrl = baseUrlProvider()
                    ?: throw IllegalStateException("Server lokal belum siap.")
                val info = MediaExportHelper.resolveClipFile(activity, baseUrl, clipId)
                activity.runOnUiThread {
                    try {
                        MediaExportHelper.shareClip(activity, info.file, caption)
                        resolveJs(reqId, JSONObject().put("ok", true).put("message", "Menu berbagi dibuka."))
                    } catch (e: Exception) {
                        resolveJs(reqId, JSONObject().put("ok", false).put("error", e.message ?: "Gagal berbagi."))
                    }
                }
            } catch (e: Exception) {
                resolveJs(reqId, JSONObject().put("ok", false).put("error", e.message ?: "Gagal menyiapkan klip."))
            }
        }
    }

    @JavascriptInterface
    fun pickCookiesFile(reqId: String) {
        activity.runOnUiThread {
            onRequestCookiesPicker(reqId)
        }
    }

    @JavascriptInterface
    fun updateYtDlp(reqId: String) {
        scope.launch(Dispatchers.IO) {
            val payload = try {
                val status = YoutubeDL.getInstance().updateYoutubeDL(
                    activity.applicationContext,
                    YoutubeDL.UpdateChannel.STABLE,
                )
                JSONObject()
                    .put("ok", true)
                    .put("status", status?.name ?: "UPDATED")
            } catch (e: Exception) {
                JSONObject().put("ok", false).put("error", e.message ?: "Gagal update yt-dlp.")
            }
            resolveJs(reqId, payload)
        }
    }

    @JavascriptInterface
    fun checkAppUpdate(reqId: String) {
        AppUpdater.checkForUpdate(activity, scope, silent = false) { ok, hasUpdate, message ->
            val payload = JSONObject()
                .put("ok", ok)
                .put("hasUpdate", hasUpdate)
            if (ok) {
                payload.put("message", message)
            } else {
                payload.put("error", message)
            }
            resolveJs(reqId, payload)
        }
    }

    @JavascriptInterface
    fun openExternalUrl(url: String) {
        if (!url.startsWith("http://") && !url.startsWith("https://")) return
        activity.runOnUiThread {
            try {
                activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
            } catch (_: Exception) {
            }
        }
    }

    fun resolveJs(reqId: String, payload: JSONObject) {
        val safeReqId = JSONObject.quote(reqId)
        val safeJson = JSONObject.quote(payload.toString())
        val js = "window.__androidBridgeResolve && window.__androidBridgeResolve($safeReqId, $safeJson);"
        webView.post { webView.evaluateJavascript(js, null) }
    }
}
