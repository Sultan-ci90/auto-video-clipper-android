# AGENTS.md — Auto Video Clipper Android

Projek ini adalah versi **Android `.apk` 100% lokal (tanpa deploy server)** dari `D:\auto-video-clipper`.

## Arsitektur
- **Native Shell (`android/`)**: Kotlin + Gradle (`minSdk = 26`, `targetSdk = 35`, `arm64-v8a`), `ClipperForegroundService`, `YoutubeDlBridgeServer` (`io.github.junkfood02.youtubedl-android:library:0.18.1`), FFmpeg Termux (`io.github.deniscerri:ytdlnis_packages.ffmpeg:9.0.2-1`), `com.microsoft.onnxruntime:onnxruntime-android:1.22.0`.
- **Embedded Backend (`crates/android-bridge` + `crates/*`)**: Rust Axum + SQLite + Tokio worker dikompilasi ke `libclipper_android.so` via `cargo-ndk` dan diakses lewat loopback `http://127.0.0.1:<port>`.
- **UI (`web/`)**: React + Vite + Tailwind Studio UI yang dimuat di dalam `Android WebView` dengan bridge `window.AndroidBridge` (`web/src/lib/androidBridge.ts`).
- **Build `.apk`**: Melalui GitHub Actions (`.github/workflows/build-apk.yml`) di runner `ubuntu-latest` agar laptop 8 GB RAM tidak perlu memasang Android SDK/NDK.

## Skill & Analisis REA (`morluto/rea`)
- Skill `reverse-engineer-anything` terpasang di `.agents/skills/reverse-engineer-anything/`.
- Bukti baseline & matriks paritas fitur berada di `docs/rea/` (`obligation-ledger.md`, `clipper-exe-audit.json`, `web-dist-evidence.json`).
- Jangan menebak perilaku aplikasi sumber; rujuk `docs/rea/obligation-ledger.md`.

## Perintah Verifikasi Lokal
```powershell
# Rust (aman untuk RAM 8 GB karena .cargo/config.toml membatasi jobs = 2)
cargo test --workspace

# React Web UI
cd web
npm test
npm run build
```

## Catatan Penting Android
- Gunakan `clipper_core::runtime::{ffmpeg_bin, ffprobe_bin, ytdlp_bin, ffmpeg_command_std, ffprobe_command_std}` — jangan pernah hardcode `"ffmpeg"` / `"ffprobe"` / `"yt-dlp"`.
- Gunakan `std::net::TcpStream` untuk panggilan loopback `yt-dlp` bridge (jangan pakai `reqwest::blocking` di dalam runtime Tokio).
- `android/app/src/main/AndroidManifest.xml` wajib menjaga `android:extractNativeLibs="true"` dan `packaging.jniLibs.useLegacyPackaging = true` agar binary `lib*.so` dapat dieksekusi di Android 10+.
- Fitur `whisper-cli` lokal, `--cookies-from-browser firefox`, dan TikTok OAuth sengaja ditunda (`DEFERRED`) di V1.
