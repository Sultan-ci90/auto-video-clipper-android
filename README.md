# Auto Video Clipper Android (Local `.apk`)

Porting **Auto Video Clipper Studio** (`D:\auto-video-clipper`) menjadi aplikasi **Android `.apk` yang berjalan 100% lokal di HP** tanpa perlu deploy server eksternal.

## Download APK (Langsung Install di HP)
- **Download langsung**: [auto-video-clipper-arm64.apk](https://github.com/Sultan-ci90/auto-video-clipper-android/releases/latest/download/auto-video-clipper-arm64.apk)
- **Halaman rilis**: [Releases terbaru](https://github.com/Sultan-ci90/auto-video-clipper-android/releases/latest)
- **Kebutuhan perangkat**: Android 8.0+ (API 26+), arsitektur `arm64-v8a`. (Aktifkan *Install unknown apps* jika diminta saat instalasi.)

## Arsitektur
- **Native Android Shell (`android/`)**: Kotlin + Gradle (`arm64-v8a`, Android 8.0+ / API 26+) dengan `ClipperForegroundService`, `MediaStore` Save ke Galeri, `FileProvider` Share Sheet, dan SAF picker untuk `cookies.txt`.
- **Embedded Rust Engine (`crates/android-bridge`)**: Axum REST + SSE + HTTP `206` Range server + SQLite WAL + Tokio single-concurrency worker yang dikompilasi ke `libclipper_android.so`.
- **UI Mobile (`web/`)**: Antarmuka React Studio Editor dimuat lewat `Android WebView` (`http://127.0.0.1:<port>`) dengan bridge `window.AndroidBridge`.
- **Media Pipeline Lokal**:
  - `io.github.junkfood02.youtubedl-android:library:0.18.1` (`yt-dlp` + Python embedded + tombol **Update yt-dlp**)
  - `io.github.deniscerri:ytdlnis_packages.ffmpeg:9.0.2-1` (Termux FFmpeg/FFprobe ARM64 JNI bundle)
  - `com.microsoft.onnxruntime:onnxruntime-android:1.22.0` + model `face_detection_yunet_2023mar.onnx`
- **Analisis & Verifikasi (`morluto/rea`)**: Skill `reverse-engineer-anything` terpasang di `.agents/skills/reverse-engineer-anything/`, bukti & *obligation ledger* ada di [`docs/rea/`](docs/rea/README.md).

## Cara Buka Projek di Antigravity
1. Di Antigravity, pilih **Open Folder** → **`D:\auto-video-clipper-android`**.
2. File panduan agen ada di [`AGENTS.md`](AGENTS.md).

## Cara Build `.apk` di GitHub Actions (Tanpa Install Android SDK di Laptop)
Laptop 8 GB RAM tidak perlu install JDK/Android SDK/NDK secara lokal.
1. Buat repository GitHub baru (kosong, boleh *private*).
2. Hubungkan dan push repo lokal ini:
   ```powershell
   cd D:\auto-video-clipper-android
   git remote add origin https://github.com/<USERNAME>/<REPO>.git
   git push -u origin main
   ```
3. Buka tab **Actions** di GitHub → tunggu workflow **Build Android APK (ARM64)** selesai hijau.
4. Unduh artifact **`auto-video-clipper-arm64-apk`** → ekstrak `app-debug.apk` → salin & install ke HP Android (`arm64-v8a`).

> **Catatan**: Workflow CI otomatis memverifikasi isi `.apk` (termasuk `libclipper_android.so`, `libonnxruntime.so`, `libffmpeg.so`, `libffprobe.so`, `libffmpeg.zip.so`, `libpython.so`, aset web, model YuNet, dan font) serta mencetak daftar library `libass` / `libx264` di ringkasan build GitHub Actions.

## Setup Pertama di HP
1. Buka aplikasi **Auto Video Clipper** (izinkan notifikasi agar Foreground Service menjaga proses render tetap hidup).
2. Tekan **Pengaturan** → isi **Gemini API Key** dan/atau **Groq API Key** (gratis).
3. *(Opsional untuk TikTok / IG / X / video age-gated)* Ekspor file Netscape `cookies.txt` dari browser lalu impor lewat tombol **Pilih File cookies.txt (HP)**.
4. Tempel link video → analisis momen → edit framing/subtitle dengan sentuhan jari di Studio Editor → **Render MP4 9:16** → **Simpan ke Galeri** atau **Bagikan**.

## Fitur yang Sengaja Ditunda di V1
- `whisper-cli` lokal (hemat ukuran APK & RAM HP; pakai Caption platform + Groq Whisper gratis).
- `--cookies-from-browser firefox` (Android membatasi akses profil browser lain; pakai `cookies.txt`).
- TikTok OAuth direct upload (diganti **Android Share Sheet** langsung ke aplikasi TikTok/Reels/Shorts di HP).

## Verifikasi Lokal
```powershell
# Rust workspace
cargo test --workspace

# React UI
cd web
npm test
npm run build
```
