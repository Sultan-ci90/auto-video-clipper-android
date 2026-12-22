package com.autoclipper.android

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Log
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.FileProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL

object AppUpdater {
    private const val TAG = "AppUpdater"
    private const val MAX_REDIRECTS = 5
    private const val MIN_APK_BYTES = 1_000_000L

    data class UpdateInfo(
        val versionCode: Int,
        val versionName: String,
        val apkUrl: String,
        val notes: String,
    )

    fun checkForUpdate(
        activity: AppCompatActivity,
        scope: CoroutineScope,
        silent: Boolean,
        onResult: ((ok: Boolean, hasUpdate: Boolean, message: String) -> Unit)? = null,
    ) {
        scope.launch(Dispatchers.IO) {
            try {
                val info = fetchManifest(BuildConfig.UPDATE_MANIFEST_URL)
                if (info.versionCode > BuildConfig.VERSION_CODE) {
                    val msg = "Versi baru v${info.versionName} tersedia."
                    withContext(Dispatchers.Main) {
                        if (!activity.isFinishing && !activity.isDestroyed) {
                            showUpdateDialog(activity, scope, info)
                        }
                        onResult?.invoke(true, true, msg)
                    }
                } else {
                    val msg = "Aplikasi sudah versi terbaru (v${BuildConfig.VERSION_NAME})."
                    withContext(Dispatchers.Main) {
                        onResult?.invoke(true, false, msg)
                    }
                }
            } catch (e: Exception) {
                Log.w(TAG, "Update check failed: ${e.message}")
                val errMsg = e.message ?: "Gagal memeriksa pembaruan."
                withContext(Dispatchers.Main) {
                    if (!silent) {
                        onResult?.invoke(false, false, errMsg)
                    } else {
                        onResult?.invoke(true, false, "")
                    }
                }
            }
        }
    }

    private fun fetchManifest(urlStr: String): UpdateInfo {
        val conn = openWithRedirects(urlStr)
        try {
            val code = conn.responseCode
            if (code !in 200..299) {
                throw IllegalStateException("HTTP $code saat memeriksa versi terbaru.")
            }
            val body = conn.inputStream.bufferedReader().use { it.readText() }
            val json = JSONObject(body)
            val versionCode = json.getInt("versionCode")
            val versionName = json.optString("versionName", versionCode.toString())
            val apkUrl = json.getString("apkUrl").trim()
            val notes = json.optString("notes", "")
            require(apkUrl.startsWith("https://")) {
                "URL unduhan APK harus menggunakan HTTPS."
            }
            return UpdateInfo(
                versionCode = versionCode,
                versionName = versionName,
                apkUrl = apkUrl,
                notes = notes,
            )
        } finally {
            conn.disconnect()
        }
    }

    private fun openWithRedirects(urlStr: String): HttpURLConnection {
        var currentUrl = urlStr
        repeat(MAX_REDIRECTS) {
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                connectTimeout = 15_000
                readTimeout = 30_000
                instanceFollowRedirects = false
                requestMethod = "GET"
                setRequestProperty("User-Agent", "AutoVideoClipperAndroid/${BuildConfig.VERSION_NAME}")
            }
            val code = conn.responseCode
            if (code == HttpURLConnection.HTTP_MOVED_PERM ||
                code == HttpURLConnection.HTTP_MOVED_TEMP ||
                code == HttpURLConnection.HTTP_SEE_OTHER ||
                code == 307 ||
                code == 308
            ) {
                val location = conn.getHeaderField("Location")
                conn.disconnect()
                if (location.isNullOrBlank()) {
                    throw IllegalStateException("Redirect tanpa header Location (HTTP $code).")
                }
                currentUrl = URL(URL(currentUrl), location).toString()
                return@repeat
            }
            return conn
        }
        throw IllegalStateException("Terlalu banyak redirect saat menghubungi server update.")
    }

    private fun showUpdateDialog(
        activity: AppCompatActivity,
        scope: CoroutineScope,
        info: UpdateInfo,
    ) {
        val message = buildString {
            append("Versi terpasang: v${BuildConfig.VERSION_NAME}\n")
            append("Versi terbaru: v${info.versionName}")
            if (info.notes.isNotBlank()) {
                append("\n\n${info.notes}")
            }
        }
        AlertDialog.Builder(activity)
            .setTitle("Update Tersedia (v${info.versionName})")
            .setMessage(message)
            .setPositiveButton("Update Sekarang") { _, _ ->
                startDownloadAndInstall(activity, scope, info)
            }
            .setNegativeButton("Nanti", null)
            .show()
    }

    private fun startDownloadAndInstall(
        activity: AppCompatActivity,
        scope: CoroutineScope,
        info: UpdateInfo,
    ) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !activity.packageManager.canRequestPackageInstalls()
        ) {
            AlertDialog.Builder(activity)
                .setTitle("Izin Install Diperlukan")
                .setMessage(
                    "Aktifkan izin \"Install unknown apps\" untuk Auto Video Clipper agar pembaruan dapat dipasang langsung.",
                )
                .setPositiveButton("Buka Pengaturan") { _, _ ->
                    val intent = Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:${activity.packageName}"),
                    )
                    activity.startActivity(intent)
                }
                .setNegativeButton("Batal", null)
                .show()
            return
        }

        val density = activity.resources.displayMetrics.density
        val pad = (24 * density).toInt()
        val progressBar = ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal).apply {
            isIndeterminate = false
            max = 100
            progress = 0
        }
        val percentText = TextView(activity).apply {
            text = "Menyiapkan unduhan... 0%"
            setPadding(0, (12 * density).toInt(), 0, 0)
        }
        val container = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, (16 * density).toInt(), pad, (16 * density).toInt())
            addView(
                progressBar,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ),
            )
            addView(percentText)
        }

        val dialog = AlertDialog.Builder(activity)
            .setTitle("Mengunduh v${info.versionName}...")
            .setView(container)
            .setCancelable(false)
            .create()
        dialog.show()

        scope.launch(Dispatchers.IO) {
            val updatesDir = File(activity.cacheDir, "updates").apply { mkdirs() }
            val apkFile = File(updatesDir, "update.apk")
            try {
                downloadApk(info.apkUrl, apkFile) { pct ->
                    activity.runOnUiThread {
                        if (pct >= 0) {
                            progressBar.isIndeterminate = false
                            progressBar.progress = pct
                            percentText.text = "Mengunduh... $pct%"
                        } else {
                            progressBar.isIndeterminate = true
                            percentText.text = "Mengunduh..."
                        }
                    }
                }
                if (!apkFile.isFile || apkFile.length() < MIN_APK_BYTES) {
                    throw IllegalStateException("File APK hasil unduhan tidak lengkap atau korup.")
                }
                withContext(Dispatchers.Main) {
                    if (dialog.isShowing) dialog.dismiss()
                    launchInstaller(activity, apkFile)
                }
            } catch (e: Exception) {
                Log.e(TAG, "APK update download failed", e)
                apkFile.delete()
                withContext(Dispatchers.Main) {
                    if (dialog.isShowing) dialog.dismiss()
                    if (!activity.isFinishing && !activity.isDestroyed) {
                        AlertDialog.Builder(activity)
                            .setTitle("Gagal Mengunduh Update")
                            .setMessage(e.message ?: "Terjadi kesalahan saat mengunduh APK.")
                            .setPositiveButton("Buka di Browser") { _, _ ->
                                try {
                                    activity.startActivity(
                                        Intent(Intent.ACTION_VIEW, Uri.parse(info.apkUrl)),
                                    )
                                } catch (_: Exception) {
                                }
                            }
                            .setNegativeButton("Tutup", null)
                            .show()
                    }
                }
            }
        }
    }

    private fun downloadApk(urlStr: String, dest: File, onProgress: (Int) -> Unit) {
        val conn = openWithRedirects(urlStr)
        try {
            val code = conn.responseCode
            if (code !in 200..299) {
                throw IllegalStateException("Gagal mengunduh APK (HTTP $code).")
            }
            val totalBytes = conn.contentLengthLong
            var downloaded = 0L
            var lastPct = -1
            conn.inputStream.use { input ->
                FileOutputStream(dest).use { output ->
                    val buffer = ByteArray(16 * 1024)
                    while (true) {
                        val read = input.read(buffer)
                        if (read == -1) break
                        output.write(buffer, 0, read)
                        downloaded += read
                        if (totalBytes > 0L) {
                            val pct = ((downloaded * 100L) / totalBytes).toInt().coerceIn(0, 100)
                            if (pct != lastPct) {
                                lastPct = pct
                                onProgress(pct)
                            }
                        } else if (lastPct == -1) {
                            lastPct = -2
                            onProgress(-1)
                        }
                    }
                }
            }
        } finally {
            conn.disconnect()
        }
    }

    private fun launchInstaller(activity: AppCompatActivity, apkFile: File) {
        val uri = FileProvider.getUriForFile(
            activity,
            "${activity.packageName}.fileprovider",
            apkFile,
        )
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        activity.startActivity(intent)
    }
}
