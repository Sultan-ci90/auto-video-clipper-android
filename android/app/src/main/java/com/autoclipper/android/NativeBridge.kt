package com.autoclipper.android

object NativeBridge {
    init {
        System.loadLibrary("clipper_android")
    }

    external fun startServer(
        dataDir: String,
        modelsDir: String,
        fontsDir: String,
        webDistDir: String,
        ortLibPath: String,
        ffmpegBin: String,
        ffprobeBin: String,
        ffmpegLdLibPath: String,
        fontconfigPath: String,
        sslCertFile: String,
        ytdlpBridgeUrl: String,
        ytdlpBridgeToken: String,
        preferredPort: Int,
    ): Int

    external fun stopServer()
}
