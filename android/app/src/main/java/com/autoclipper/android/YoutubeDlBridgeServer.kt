package com.autoclipper.android

import android.content.Context
import android.util.Log
import com.yausername.youtubedl_android.YoutubeDL
import com.yausername.youtubedl_android.YoutubeDLRequest
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.charset.StandardCharsets
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Lightweight loopback-only HTTP/1.1 server that lets the embedded Rust server invoke
 * `youtubedl-android` (`YoutubeDL.getInstance().execute(...)` and `updateYoutubeDL(...)`)
 * without needing a separate Python subprocess bridge or duplicating SSL/runtime setup.
 */
class YoutubeDlBridgeServer(
    private val context: Context,
    private val ffmpegBinPath: String,
) {
    private val running = AtomicBoolean(false)
    private val executor = Executors.newCachedThreadPool()
    private var serverSocket: ServerSocket? = null

    val authToken: String = UUID.randomUUID().toString().replace("-", "")
    var port: Int = 0
        private set

    val execUrl: String
        get() = "http://127.0.0.1:$port/exec"

    fun start(): Int {
        if (running.getAndSet(true)) return port
        val socket = ServerSocket(0, 16, InetAddress.getByName("127.0.0.1"))
        serverSocket = socket
        port = socket.localPort
        Log.i(TAG, "YoutubeDlBridgeServer listening on 127.0.0.1:$port")

        executor.execute {
            while (running.get()) {
                try {
                    val client = socket.accept()
                    executor.execute { handleClient(client) }
                } catch (e: Exception) {
                    if (running.get()) {
                        Log.w(TAG, "Bridge accept error: ${e.message}")
                    }
                }
            }
        }
        return port
    }

    fun stop() {
        running.set(false)
        try {
            serverSocket?.close()
        } catch (_: Exception) {
        }
        serverSocket = null
        executor.shutdownNow()
    }

    private fun handleClient(socket: Socket) {
        socket.use { sock ->
            try {
                sock.soTimeout = 600_000
                val input = BufferedInputStream(sock.getInputStream())
                val headerBytes = readUntilHeaderEnd(input) ?: return
                val headerText = String(headerBytes, StandardCharsets.ISO_8859_1)
                val lines = headerText.split("\r\n")
                val requestLine = lines.firstOrNull() ?: return
                val parts = requestLine.split(" ")
                if (parts.size < 2) {
                    writeJson(sock, 400, JSONObject().put("error", "malformed request"))
                    return
                }

                val method = parts[0]
                val path = parts[1].substringBefore('?')
                val headers = mutableMapOf<String, String>()
                for (i in 1 until lines.size) {
                    val idx = lines[i].indexOf(':')
                    if (idx > 0) {
                        headers[lines[i].substring(0, idx).trim().lowercase()] =
                            lines[i].substring(idx + 1).trim()
                    }
                }

                val token = headers["x-clipper-token"] ?: ""
                if (token != authToken) {
                    writeJson(sock, 403, JSONObject().put("error", "forbidden"))
                    return
                }

                val contentLength = headers["content-length"]?.toIntOrNull() ?: 0
                val bodyBytes = readExact(input, contentLength)
                val bodyStr = String(bodyBytes, StandardCharsets.UTF_8)

                when {
                    method == "POST" && path == "/exec" -> handleExec(sock, bodyStr)
                    method == "POST" && path == "/update" -> handleUpdate(sock)
                    else -> writeJson(sock, 404, JSONObject().put("error", "not found"))
                }
            } catch (e: Exception) {
                Log.e(TAG, "Bridge client error", e)
                try {
                    writeJson(
                        sock,
                        500,
                        JSONObject()
                            .put("exit_code", 1)
                            .put("stdout", "")
                            .put("stderr", e.message ?: "bridge error"),
                    )
                } catch (_: Exception) {
                }
            }
        }
    }

    private fun handleExec(socket: Socket, bodyStr: String) {
        val json = JSONObject(bodyStr)
        val argsArray = json.optJSONArray("args") ?: JSONArray()
        val argsList = mutableListOf<String>()
        for (i in 0 until argsArray.length()) {
            argsList.add(argsArray.getString(i))
        }

        val sepIdx = argsList.indexOf("--")
        val optionArgs = if (sepIdx >= 0) argsList.subList(0, sepIdx) else argsList
        val positionalArgs = if (sepIdx >= 0 && sepIdx + 1 < argsList.size) {
            argsList.subList(sepIdx + 1, argsList.size)
        } else {
            emptyList()
        }

        val isYouTube = positionalArgs.any { arg ->
            val lower = arg.lowercase()
            lower.contains("youtube.com") || lower.contains("youtu.be")
        }

        var resp = runYoutubeDlRequest(
            buildRequest(
                optionArgs = optionArgs,
                positionalArgs = positionalArgs,
                overrideExtractorArgs = null,
                disableCache = false,
            ),
        )

        if (isYouTube && resp.optInt("exit_code", 1) != 0) {
            val combinedErr = "${resp.optString("stderr")} ${resp.optString("stdout")}"
            if (combinedErr.contains("403", ignoreCase = true)) {
                Log.w(TAG, "YouTube HTTP 403 detected; retrying with fallback player_client and --no-cache-dir")
                resp = runYoutubeDlRequest(
                    buildRequest(
                        optionArgs = optionArgs,
                        positionalArgs = positionalArgs,
                        overrideExtractorArgs = "youtube:player_client=android_vr,tv,web",
                        disableCache = true,
                    ),
                )
            }
        }
        writeJson(socket, 200, resp)
    }

    private fun buildRequest(
        optionArgs: List<String>,
        positionalArgs: List<String>,
        overrideExtractorArgs: String?,
        disableCache: Boolean,
    ): YoutubeDLRequest {
        val request = YoutubeDLRequest(emptyList())
        if (ffmpegBinPath.isNotBlank() && File(ffmpegBinPath).isFile) {
            request.addOption("--ffmpeg-location", ffmpegBinPath)
        }

        val hasJsRuntime = optionArgs.any { it == "--js-runtimes" || it.startsWith("--js-runtimes=") }
        val qjsBin = File(context.applicationInfo.nativeLibraryDir, "libqjs.so")
        if (!hasJsRuntime && qjsBin.isFile) {
            request.addOption("--js-runtimes", "quickjs:${qjsBin.absolutePath}")
            val hasRemoteComponents = optionArgs.any {
                it == "--remote-components" || it.startsWith("--remote-components=")
            }
            if (!hasRemoteComponents) {
                request.addOption("--remote-components", "ejs:github")
            }
        }

        if (disableCache) {
            request.addOption("--no-cache-dir")
        }

        var i = 0
        while (i < optionArgs.size) {
            val opt = optionArgs[i]
            val next = optionArgs.getOrNull(i + 1)
            if (overrideExtractorArgs != null && opt == "--extractor-args") {
                i += if (next != null && !next.startsWith("-")) 2 else 1
                continue
            }
            if (overrideExtractorArgs != null && opt.startsWith("--extractor-args=")) {
                i += 1
                continue
            }
            if (opt.startsWith("-") && next != null && !next.startsWith("-")) {
                request.addOption(opt, next)
                i += 2
            } else {
                request.addOption(opt)
                i += 1
            }
        }

        if (overrideExtractorArgs != null) {
            request.addOption("--extractor-args", overrideExtractorArgs)
        }

        for (pos in positionalArgs) {
            request.addCommands(listOf(pos))
        }
        return request
    }

    private fun runYoutubeDlRequest(request: YoutubeDLRequest): JSONObject {
        return try {
            val result = YoutubeDL.getInstance().execute(request)
            JSONObject()
                .put("exit_code", result.exitCode)
                .put("stdout", result.out ?: "")
                .put("stderr", result.err ?: "")
        } catch (e: Exception) {
            JSONObject()
                .put("exit_code", 1)
                .put("stdout", "")
                .put("stderr", e.message ?: "yt-dlp execution failed")
        }
    }

    private fun handleUpdate(socket: Socket) {
        val resp = try {
            val status = YoutubeDL.getInstance().updateYoutubeDL(
                context,
                YoutubeDL.UpdateChannel.STABLE,
            )
            JSONObject()
                .put("ok", true)
                .put("status", status?.name ?: "UPDATED")
        } catch (e: Exception) {
            JSONObject()
                .put("ok", false)
                .put("error", e.message ?: "update failed")
        }
        writeJson(socket, 200, resp)
    }

    private fun readUntilHeaderEnd(input: BufferedInputStream): ByteArray? {
        val out = ByteArrayOutputStream()
        var matched = 0
        while (out.size() < 65_536) {
            val b = input.read()
            if (b == -1) return null
            out.write(b)
            matched = when {
                (matched == 0 || matched == 2) && b == '\r'.code -> matched + 1
                (matched == 1 || matched == 3) && b == '\n'.code -> matched + 1
                b == '\r'.code -> 1
                else -> 0
            }
            if (matched == 4) return out.toByteArray()
        }
        return null
    }

    private fun readExact(input: BufferedInputStream, length: Int): ByteArray {
        if (length <= 0) return ByteArray(0)
        val buffer = ByteArray(length)
        var offset = 0
        while (offset < length) {
            val read = input.read(buffer, offset, length - offset)
            if (read == -1) break
            offset += read
        }
        return if (offset == length) buffer else buffer.copyOf(offset)
    }

    private fun writeJson(socket: Socket, status: Int, payload: JSONObject) {
        val body = payload.toString().toByteArray(StandardCharsets.UTF_8)
        val reason = when (status) {
            200 -> "OK"
            400 -> "Bad Request"
            403 -> "Forbidden"
            404 -> "Not Found"
            else -> "Internal Server Error"
        }
        val header = buildString {
            append("HTTP/1.1 $status $reason\r\n")
            append("Content-Type: application/json; charset=utf-8\r\n")
            append("Content-Length: ${body.size}\r\n")
            append("Connection: close\r\n\r\n")
        }.toByteArray(StandardCharsets.ISO_8859_1)

        val out = socket.getOutputStream()
        out.write(header)
        out.write(body)
        out.flush()
    }

    companion object {
        private const val TAG = "YtDlpBridgeServer"
    }
}
