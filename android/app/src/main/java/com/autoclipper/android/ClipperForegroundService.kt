package com.autoclipper.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Binder
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import com.yausername.youtubedl_android.YoutubeDL
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

sealed class EngineState {
    data object Starting : EngineState()
    data class Ready(val baseUrl: String, val port: Int) : EngineState()
    data class Error(val message: String) : EngineState()
}

class ClipperForegroundService : Service() {
    inner class LocalBinder : Binder() {
        fun service(): ClipperForegroundService = this@ClipperForegroundService
    }

    private val binder = LocalBinder()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var bridgeServer: YoutubeDlBridgeServer? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var started = false

    val state: StateFlow<EngineState> = engineStateFlow.asStateFlow()

    override fun onCreate() {
        super.onCreate()
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            shutdownEngine()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        val notif = buildNotification(getString(R.string.notif_text_starting))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notif,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } else {
            startForeground(NOTIFICATION_ID, notif)
        }

        if (!started) {
            started = true
            acquireWakeLock()
            scope.launch { bootEngine() }
        }
        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onDestroy() {
        shutdownEngine()
        scope.cancel()
        super.onDestroy()
    }

    private fun bootEngine() {
        try {
            engineStateFlow.value = EngineState.Starting
            YoutubeDL.getInstance().init(applicationContext)

            val paths = AssetExtractor.prepare(applicationContext)
            val bridge = YoutubeDlBridgeServer(
                context = applicationContext,
                ffmpegBinPath = paths.ffmpegBin.absolutePath,
            )
            bridge.start()
            bridgeServer = bridge

            val port = NativeBridge.startServer(
                dataDir = paths.dataDir.absolutePath,
                modelsDir = paths.modelsDir.absolutePath,
                fontsDir = paths.fontsDir.absolutePath,
                webDistDir = paths.webDistDir.absolutePath,
                ortLibPath = paths.ortLibPath,
                ffmpegBin = paths.ffmpegBin.absolutePath,
                ffprobeBin = paths.ffprobeBin.absolutePath,
                ffmpegLdLibPath = paths.ffmpegLdLibPath,
                fontconfigPath = paths.fontconfigPath,
                sslCertFile = paths.sslCertFile,
                ytdlpBridgeUrl = bridge.execUrl,
                ytdlpBridgeToken = bridge.authToken,
                preferredPort = 3000,
            )

            if (port <= 0) {
                throw IllegalStateException("Rust embedded server failed to bind (port=$port)")
            }

            val baseUrl = "http://127.0.0.1:$port"
            engineStateFlow.value = EngineState.Ready(baseUrl, port)
            updateNotification(getString(R.string.notif_text_ready))
            Log.i(TAG, "Auto Video Clipper local engine ready at $baseUrl")
            scope.launch { autoUpdateYtDlpIfStale() }
        } catch (e: Exception) {
            Log.e(TAG, "Engine startup failed", e)
            val msg = e.message ?: "Gagal memulai engine lokal."
            engineStateFlow.value = EngineState.Error(msg)
            updateNotification("Error: $msg")
        }
    }

    private fun autoUpdateYtDlpIfStale() {
        try {
            val prefs = getSharedPreferences("autoclipper_runtime", MODE_PRIVATE)
            val key = "ytdlp_last_auto_update_ms"
            val now = System.currentTimeMillis()
            val last = prefs.getLong(key, 0L)
            val dayMs = 24L * 60L * 60L * 1000L
            if (now - last < dayMs) return

            Log.i(TAG, "Auto-updating yt-dlp in background (STABLE channel)...")
            val status = YoutubeDL.getInstance().updateYoutubeDL(
                applicationContext,
                YoutubeDL.UpdateChannel.STABLE,
            )
            prefs.edit().putLong(key, now).apply()
            Log.i(TAG, "Auto-update yt-dlp selesai: $status")
        } catch (e: Exception) {
            Log.w(TAG, "Auto-update yt-dlp gagal: ${e.message}")
        }
    }

    private fun shutdownEngine() {
        try {
            NativeBridge.stopServer()
        } catch (e: Exception) {
            Log.w(TAG, "stopServer error: ${e.message}")
        }
        bridgeServer?.stop()
        bridgeServer = null
        releaseWakeLock()
        started = false
    }

    private fun acquireWakeLock() {
        val pm = getSystemService(POWER_SERVICE) as? PowerManager ?: return
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "AutoClipper::EngineWakeLock")
            .apply {
                setReferenceCounted(false)
                acquire(60 * 60 * 1000L)
            }
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.let { if (it.isHeld) it.release() }
        } catch (_: Exception) {
        }
        wakeLock = null
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                getString(R.string.notif_channel_name),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = getString(R.string.notif_channel_desc)
            }
            val nm = getSystemService(NotificationManager::class.java)
            nm?.createNotificationChannel(channel)
        }
    }

    private fun buildNotification(text: String): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        val openPi = PendingIntent.getActivity(
            this,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val stopIntent = Intent(this, ClipperForegroundService::class.java).apply {
            action = ACTION_STOP
        }
        val stopPi = PendingIntent.getService(
            this,
            1,
            stopIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setContentTitle(getString(R.string.notif_title))
            .setContentText(text)
            .setContentIntent(openPi)
            .setOngoing(true)
            .addAction(0, getString(R.string.notif_action_stop), stopPi)
            .build()
    }

    private fun updateNotification(text: String) {
        val nm = getSystemService(NotificationManager::class.java)
        nm?.notify(NOTIFICATION_ID, buildNotification(text))
    }

    companion object {
        private const val TAG = "ClipperFGS"
        private const val CHANNEL_ID = "clipper_engine"
        private const val NOTIFICATION_ID = 1001
        const val ACTION_STOP = "com.autoclipper.android.ACTION_STOP"

        private val engineStateFlow = MutableStateFlow<EngineState>(EngineState.Starting)
        val globalState: StateFlow<EngineState> = engineStateFlow.asStateFlow()
    }
}
