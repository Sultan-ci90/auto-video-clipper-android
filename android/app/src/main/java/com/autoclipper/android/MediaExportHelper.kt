package com.autoclipper.android

import android.app.Activity
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL

object MediaExportHelper {
    data class ClipInfo(
        val file: File,
        val filename: String,
    )

    fun resolveClipFile(context: Context, baseUrl: String, clipId: String): ClipInfo {
        val conn = (URL("$baseUrl/api/clips/$clipId/info").openConnection() as HttpURLConnection)
            .apply {
                connectTimeout = 10_000
                readTimeout = 10_000
                requestMethod = "GET"
            }
        val code = conn.responseCode
        val raw = if (code in 200..299) {
            conn.inputStream.bufferedReader().use { it.readText() }
        } else {
            val err = conn.errorStream?.bufferedReader()?.use { it.readText() } ?: "HTTP $code"
            throw IllegalStateException("Gagal mengambil info klip: $err")
        }
        conn.disconnect()

        val obj = JSONObject(raw)
        val path = obj.getString("output_mp4_path")
        val filename = obj.optString("filename", "autoclip_${clipId.take(8)}.mp4")
        val dataRoot = File(context.filesDir, "data").canonicalFile
        val clipFile = File(path).canonicalFile
        require(clipFile.path.startsWith(dataRoot.path)) {
            "Lokasi klip di luar direktori data aplikasi."
        }
        require(clipFile.isFile) { "File klip belum tersedia di perangkat." }
        return ClipInfo(clipFile, filename)
    }

    fun saveToGallery(context: Context, clipFile: File, displayName: String): String {
        val safeName = displayName.ifBlank { "autoclip.mp4" }
            .let { if (it.endsWith(".mp4", ignoreCase = true)) it else "$it.mp4" }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.Video.Media.DISPLAY_NAME, safeName)
                put(MediaStore.Video.Media.MIME_TYPE, "video/mp4")
                put(
                    MediaStore.Video.Media.RELATIVE_PATH,
                    "${Environment.DIRECTORY_MOVIES}/AutoClipper",
                )
                put(MediaStore.Video.Media.IS_PENDING, 1)
            }
            val resolver = context.contentResolver
            val uri = resolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values)
                ?: throw IllegalStateException("Gagal membuat entri Galeri.")
            try {
                resolver.openOutputStream(uri)?.use { out ->
                    FileInputStream(clipFile).use { input -> input.copyTo(out) }
                } ?: throw IllegalStateException("Gagal menulis video ke Galeri.")

                values.clear()
                values.put(MediaStore.Video.Media.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
                return "Tersimpan di Movies/AutoClipper/$safeName"
            } catch (e: Exception) {
                resolver.delete(uri, null, null)
                throw e
            }
        } else {
            @Suppress("DEPRECATION")
            val moviesDir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_MOVIES),
                "AutoClipper",
            )
            moviesDir.mkdirs()
            val target = File(moviesDir, safeName)
            FileInputStream(clipFile).use { input ->
                FileOutputStream(target).use { out -> input.copyTo(out) }
            }
            return "Tersimpan di ${target.absolutePath}"
        }
    }

    fun shareClip(activity: Activity, clipFile: File, caption: String) {
        val uri = FileProvider.getUriForFile(
            activity,
            "${activity.packageName}.fileprovider",
            clipFile,
        )
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = "video/mp4"
            putExtra(Intent.EXTRA_STREAM, uri)
            if (caption.isNotBlank()) {
                putExtra(Intent.EXTRA_TEXT, caption)
            }
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        activity.startActivity(Intent.createChooser(intent, "Bagikan klip ke..."))
    }
}
