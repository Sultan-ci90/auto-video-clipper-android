package com.autoclipper.android

import android.content.Context
import android.content.res.AssetManager
import android.util.Log
import com.yausername.youtubedl_common.utils.ZipUtils
import java.io.File
import java.io.FileOutputStream

data class RuntimePaths(
    val dataDir: File,
    val modelsDir: File,
    val fontsDir: File,
    val webDistDir: File,
    val ffmpegBin: File,
    val ffprobeBin: File,
    val ffmpegLdLibPath: String,
    val fontconfigPath: String,
    val sslCertFile: String,
    val ortLibPath: String,
)

object AssetExtractor {
    private const val TAG = "AssetExtractor"
    private const val PREFS_NAME = "autoclipper_runtime"
    private const val KEY_ASSETS_VERSION = "extracted_assets_version"
    private const val KEY_FFMPEG_ZIP_SIZE = "extracted_ffmpeg_zip_size"

    fun prepare(context: Context): RuntimePaths {
        val runtimeRoot = File(context.filesDir, "runtime")
        val dataDir = File(context.filesDir, "data")
        val modelsDir = File(runtimeRoot, "models")
        val fontsDir = File(runtimeRoot, "fonts")
        val webDistDir = File(runtimeRoot, "web/dist")
        dataDir.mkdirs()

        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val currentVersion = BuildConfig.VERSION_CODE
        val extractedVersion = prefs.getInt(KEY_ASSETS_VERSION, -1)

        if (extractedVersion != currentVersion || !File(webDistDir, "index.html").isFile) {
            Log.i(TAG, "Extracting APK assets for versionCode=$currentVersion")
            runtimeRoot.deleteRecursively()
            modelsDir.mkdirs()
            fontsDir.mkdirs()
            webDistDir.mkdirs()

            copyAssetTree(context.assets, "web/dist", webDistDir)
            copyAssetTree(context.assets, "models", modelsDir)
            copyAssetTree(context.assets, "fonts", fontsDir)
            prefs.edit().putInt(KEY_ASSETS_VERSION, currentVersion).apply()
        }

        val nativeLibDir = File(context.applicationInfo.nativeLibraryDir)
        val ffmpegDir = File(context.noBackupFilesDir, "youtubedl-android/packages/ffmpeg")
        val ffmpegZip = File(nativeLibDir, "libffmpeg.zip.so")

        if (ffmpegZip.isFile) {
            val zipSize = ffmpegZip.length().toString()
            val prevSize = prefs.getString(KEY_FFMPEG_ZIP_SIZE, null)
            val libDir = File(ffmpegDir, "usr/lib")
            if (prevSize != zipSize || !libDir.isDirectory) {
                Log.i(TAG, "Extracting libffmpeg.zip.so ($zipSize bytes) with symlinks")
                ffmpegDir.deleteRecursively()
                ffmpegDir.mkdirs()
                ZipUtils.unzip(ffmpegZip, ffmpegDir)
                prefs.edit().putString(KEY_FFMPEG_ZIP_SIZE, zipSize).apply()
            }
        } else {
            Log.w(TAG, "libffmpeg.zip.so not found in ${nativeLibDir.absolutePath}")
        }

        val ffmpegUsrLib = File(ffmpegDir, "usr/lib")
        val ffmpegFonts = File(ffmpegDir, "usr/etc/fonts")
        val ffmpegCert = File(ffmpegDir, "usr/etc/tls/cert.pem")
        val pythonCert = File(
            context.noBackupFilesDir,
            "youtubedl-android/packages/python/usr/etc/tls/cert.pem",
        )
        val sslCertFile = when {
            ffmpegCert.isFile -> ffmpegCert.absolutePath
            pythonCert.isFile -> pythonCert.absolutePath
            else -> ""
        }

        return RuntimePaths(
            dataDir = dataDir,
            modelsDir = modelsDir,
            fontsDir = fontsDir,
            webDistDir = webDistDir,
            ffmpegBin = File(nativeLibDir, "libffmpeg.so"),
            ffprobeBin = File(nativeLibDir, "libffprobe.so"),
            ffmpegLdLibPath = listOf(nativeLibDir.absolutePath, ffmpegUsrLib.absolutePath)
                .filter { it.isNotBlank() }
                .joinToString(File.pathSeparator),
            fontconfigPath = if (ffmpegFonts.isDirectory) ffmpegFonts.absolutePath else "",
            sslCertFile = sslCertFile,
            ortLibPath = File(nativeLibDir, "libonnxruntime.so").absolutePath,
        )
    }

    private fun copyAssetTree(assets: AssetManager, assetPath: String, dest: File) {
        val entries = assets.list(assetPath) ?: return
        if (entries.isEmpty()) {
            dest.parentFile?.mkdirs()
            assets.open(assetPath).use { input ->
                FileOutputStream(dest).use { output ->
                    input.copyTo(output)
                }
            }
            return
        }
        dest.mkdirs()
        for (entry in entries) {
            copyAssetTree(assets, "$assetPath/$entry", File(dest, entry))
        }
    }
}
