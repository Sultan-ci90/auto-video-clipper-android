# Reconstruction Obligation Ledger: Desktop → Android Local APK (V1)

> Disusun berdasarkan bukti statis REA (`rea@7.2.0`) dan inspeksi source code `D:\auto-video-clipper`.
> Tag status: `OBSERVED` (terlihat langsung pada artefak/source), `PORTED` (diadaptasi ke Android V1), `DEFERRED` (sengaja ditunda di luar V1).

## 1. Bukti Baseline (`morluto/rea`)
| Artefak Sumber | Perintah REA | Evidence ID / Digest | Temuan Utama & Keterbatasan |
| --- | --- | --- | --- |
| `D:\auto-video-clipper\target\release\clipper.exe` | `rea audit-release-exposure` | `ev_500533e5...b9f78` (`sha256: b9fbb8d7...abee3`) | `OBSERVED`: PE binary, 0 exposed checks, 0 companion `.pdb`/`.map`. `UNKNOWN`: metadata dependensi Rust tidak tertanam. Inventory mencakup root bytes saja. |
| `D:\auto-video-clipper\web\dist` | `rea analyze-javascript-application --semantic-analysis structure-only` | `ev_341fc95d...e04524` (`sha256: b29baf4e...6fc2a`) | `OBSERVED`: 2 file relevan (`index.html` + 1 bundle JS), 364,646 bytes, 100,598 AST nodes, 0 parse failures. Mode `structure-only` (12 semantic unknowns; tidak mengeksekusi JS). |

## 2. Paritas Endpoint HTTP / SSE (`crates/api/src/lib.rs`)
| Method & Path | Fungsi | Status Android V1 | Catatan Porting |
| --- | --- | --- | --- |
| `GET /api/system/doctor` | Cek FFmpeg, FFprobe, yt-dlp, YuNet, ORT, encoder | `PORTED` | Menambah `platform: "android"` & `libass_ok`; skip probe QSV/NVENC & warning `whisper-cli` di Android |
| `GET /api/settings`, `PUT /api/settings` | Baca/simpan konfigurasi di SQLite | `PORTED` | Tersimpan di `filesDir/data/clipper.db` |
| `POST /api/settings/cookies` | Import Netscape `cookies.txt` | `PORTED` | Didukung picker SAF native (`window.AndroidBridge.pickCookiesFile()`) |
| `POST /api/projects`, `GET /api/projects` | Buat & daftar proyek | `PORTED` | Jalan penuh di Rust embedded server |
| `GET /api/projects/{id}`, `DELETE /api/projects/{id}` | Detail & hapus proyek | `PORTED` | Jalan penuh |
| `POST /api/candidates/{id}/prepare` | Lazy download/slice + ASR + framing YuNet | `PORTED` | `yt-dlp` via `YoutubeDlBridgeServer`; YuNet via `libonnxruntime.so` |
| `PUT /api/candidates/{id}` | Simpan trim, cues (`cues_locked`), facecam rect | `PORTED` | Jalan penuh |
| `POST /api/candidates/{id}/feedback` | Feedback memory (approve/reject/trim EMA) | `PORTED` | Jalan penuh |
| `POST /api/candidates/{id}/render` | Render 9:16 MP4 + karaoke `.ass` + hook banner | `PORTED` | Menggunakan `libffmpeg.so` Termux (`libass` + `libx264` + `LD_LIBRARY_PATH` & `FONTCONFIG_PATH`) |
| `GET /api/candidates/{id}/stream` | HTTP `206` Range streaming ke `<video>` | `PORTED` | WebView mengakses `http://127.0.0.1:<port>` (cleartext loopback diizinkan di `network_security_config.xml`) |
| `GET /api/clips/{id}/download` | Unduh hasil klip MP4 | `PORTED` | Didukung juga export native `MediaStore` |
| `GET /api/clips/{id}/info` | *(Baru untuk Android)* Metadata path klip lokal | `PORTED` | Digunakan Kotlin `MediaExportHelper` untuk Save ke Galeri & Share Sheet |
| `GET /api/events` | Stream progress SSE | `PORTED` | Jalan penuh di loopback WebView |
| `/api/tiktok/*` (7 routes) | TikTok OAuth & direct upload API | `DEFERRED` | UI disembunyikan di Android V1; diganti **Android Share Sheet** (`Intent.ACTION_SEND`) |

## 3. Skema Database SQLite (`migrations/`)
| File Migrasi | Tabel | Status Android V1 |
| --- | --- | --- |
| `0001_init.sql` | `projects`, `candidates`, `clips`, `feedback_events`, `channel_profiles`, `jobs`, `settings` | `PORTED` |
| `0002_framing_plan.sql` | Kolom framing plan pada `candidates` | `PORTED` |
| `0003_tiktok_publishing.sql` | Tabel akun & upload TikTok | `PORTED` (skema tetap ikut agar kompatibel 1:1 dengan `clipper-db`, fitur disembunyikan di UI) |

## 4. Pipeline Media & AI
| Komponen | Desktop (`D:\auto-video-clipper`) | Android APK V1 (`D:\auto-video-clipper-android`) | Status |
| --- | --- | --- | --- |
| TLS HTTP Client (`reqwest`) | `native-tls` (Schannel/OpenSSL) | `rustls-tls` (cross-compile friendly tanpa OpenSSL) | `PORTED` |
| Downloader (`yt-dlp`) | Subprocess `yt-dlp` + `--js-runtimes node` | `youtubedl-android:0.18.1` via loopback bridge `127.0.0.1` + `updateYoutubeDL()` | `PORTED` |
| Cookie Firefox (`--cookies-from-browser`) | Firefox profile desktop | Ditolak ramah di Android; arahkan ke `cookies.txt` | `DEFERRED` |
| FFmpeg / FFprobe | Binary sistem (`h264_qsv`/`nvenc`/`libx264`) | `io.github.deniscerri:ytdlnis_packages.ffmpeg:9.0.2-1` (`libffmpeg.so`/`libffprobe.so`/`libffmpeg.zip.so`, `libx264`) | `PORTED` |
| Face Detection (YuNet ONNX) | `onnxruntime.dll` (win-x64) | `com.microsoft.onnxruntime:onnxruntime-android:1.22.0` (`libonnxruntime.so`) | `PORTED` |
| Transkripsi Tier 1 (Platform Captions) | `json3` / `vtt` | Sama persis | `PORTED` |
| Transkripsi Tier 2 (Cloud ASR) | Groq Whisper / OpenAI-compatible | Sama persis (`rustls-tls`) | `PORTED` |
| Transkripsi Tier 3 (Local `whisper-cli`) | Binary CPU `whisper.cpp` | Tidak dibundel di APK V1 (hemat ukuran & RAM) | `DEFERRED` |
| LLM Virality Scoring & Translation | Gemini / Groq / OpenAI-compatible | Sama persis (`rustls-tls`) | `PORTED` |
| Background Execution | Terminal / proses lokal PC | `ClipperForegroundService` (`dataSync`) + notifikasi + tombol Stop | `PORTED` |

## 5. Adaptasi UI React Mobile (`web/`)
| Area | Perubahan Android V1 |
| --- | --- |
| Safe area & viewport | `viewport-fit=cover`, `env(safe-area-inset-*)`, target sentuh `min-h-[44px]` |
| `StudioEditor.tsx` | Layout stack vertikal di layar `< lg`, `touch-action: none` + PointerEvent pada kanvas drag/resize |
| Export klip | Tombol native **Simpan ke Galeri** (`MediaStore.Video`) & **Bagikan** (`FileProvider` + Share Sheet) |
| Pengaturan | Hide Firefox cookie & `whisper-cli` warning; tambah **Pilih file cookies.txt** & **Update yt-dlp** |
| TikTok OAuth UI | Disembunyikan saat `isAndroidApp() \|\| doctor?.platform === 'android'` |
