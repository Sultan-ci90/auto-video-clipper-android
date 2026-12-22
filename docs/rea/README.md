# REA Evidence & Parity Ledger (`morluto/rea`)

Projek ini memakai skill **`reverse-engineer-anything`** dari [morluto/rea](https://github.com/morluto/rea) yang terpasang di [`.agents/skills/reverse-engineer-anything/`](../../.agents/skills/reverse-engineer-anything/SKILL.md) untuk mendokumentasikan perilaku aplikasi sumber (`D:\auto-video-clipper`) dan memverifikasi hasil build Android (`.apk` / `.so`).

## Bukti Tersimpan (`docs/rea/`)
- [`clipper-exe-audit.json`](clipper-exe-audit.json): hasil `rea@7.2.0 audit-release-exposure` pada `D:\auto-video-clipper\target\release\clipper.exe`.
- [`web-dist-summary.json`](web-dist-summary.json) & [`web-dist-evidence.json`](web-dist-evidence.json): hasil `rea@7.2.0 analyze-javascript-application` (`--semantic-analysis structure-only`) pada `D:\auto-video-clipper\web\dist`.
- [`obligation-ledger.md`](obligation-ledger.md): matriks paritas fitur Desktop vs Android V1.

## Konfigurasi MCP `rea` (Opsional)
CLI `rea` v7.2.0 sudah terpasang global di PC ini. Jika Anda juga ingin mengaktifkan MCP server `rea` di Antigravity secara global, tambahkan entri berikut ke `C:\Users\sulta\.gemini\config\mcp_config.json` (backup file lama lebih dulu):

```json
{
  "mcpServers": {
    "rea": {
      "command": "rea",
      "args": ["mcp"]
    }
  }
}
```

## Audit APK Setelah Build di GitHub Actions
Setelah mengunduh `auto-video-clipper-arm64.apk` dari tab **Actions**, Anda dapat memverifikasinya dengan CLI `rea`:

```powershell
rea inspect-android-package .\app-debug.apk --detail summary --evidence_output .\docs\rea\apk-evidence.json
rea inspect-android-jni-bindings .\app-debug.apk --detail summary --evidence_output .\docs\rea\apk-jni-evidence.json
```
*(Catatan: `inspect-android-package` membutuhkan JDK 17+ dan JADX headless MCP JAR bila dijalankan lokal; lihat `.agents/skills/reverse-engineer-anything/references/android-applications.md`.)*
