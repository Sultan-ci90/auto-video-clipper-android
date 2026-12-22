import { useEffect, useRef, useState, type ChangeEvent, type FormEvent } from 'react';
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Cookie,
  Download,
  Eye,
  EyeOff,
  KeyRound,
  Loader2,
  Palette,
  RefreshCw,
  Save,
  Trash2,
  Upload,
  X,
  XCircle,
} from 'lucide-react';
import { TikTokLoginButton, TikTokLogo } from './TikTokIcon';
import { checkAppUpdate, pickCookiesFile, updateYtDlp } from '../lib/androidBridge';
import type {
  CookieMode,
  DoctorResponse,
  EncoderBackend,
  PreferredEncoder,
  SettingsMap,
  SocialAccountPublic,
} from '../types';

interface SettingsModalProps {
  open: boolean;
  doctor: DoctorResponse | null;
  settings: SettingsMap | null;
  tiktokAccounts: SocialAccountPublic[];
  tiktokConfigured: boolean;
  connectingTikTok: boolean;
  onClose: () => void;
  onRefreshDoctor: () => Promise<void>;
  onSaveSettings: (patch: Partial<SettingsMap>) => Promise<SettingsMap>;
  onUploadCookies: (content: string) => Promise<void>;
  onConnectTikTok: () => Promise<void>;
  onDisconnectTikTok: (accountId: string) => Promise<void>;
  isAndroid?: boolean;
  onNotify?: (type: 'success' | 'error' | 'info', message: string) => void;
}

function encoderLabel(encoder: EncoderBackend): string {
  switch (encoder) {
    case 'qsv':
      return 'Intel QuickSync (h264_qsv)';
    case 'nvenc':
      return 'NVIDIA NVENC (h264_nvenc)';
    case 'libx264':
      return 'CPU Software (libx264)';
  }
}

export function SettingsModal({
  open,
  doctor,
  settings,
  tiktokAccounts,
  tiktokConfigured,
  connectingTikTok,
  onClose,
  onRefreshDoctor,
  onSaveSettings,
  onUploadCookies,
  onConnectTikTok,
  onDisconnectTikTok,
  isAndroid = false,
  onNotify,
}: SettingsModalProps) {
  const [form, setForm] = useState<Partial<SettingsMap>>({});
  const [cookiesText, setCookiesText] = useState('');
  const [showSecrets, setShowSecrets] = useState(false);
  const [refreshingDoctor, setRefreshingDoctor] = useState(false);
  const [saving, setSaving] = useState(false);
  const [uploadingCookies, setUploadingCookies] = useState(false);
  const [updatingYtDlp, setUpdatingYtDlp] = useState(false);
  const [checkingAppUpdate, setCheckingAppUpdate] = useState(false);
  const [pickingCookies, setPickingCookies] = useState(false);
  const [disconnectingId, setDisconnectingId] = useState<string | null>(null);

  const initializedForOpenRef = useRef(false);

  useEffect(() => {
    if (!open) {
      initializedForOpenRef.current = false;
      return;
    }
    if (settings && !initializedForOpenRef.current) {
      setForm({ ...settings });
      initializedForOpenRef.current = true;
    }
  }, [open, settings]);

  useEffect(() => {
    if (!open) return;
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === 'Escape') {
        onClose();
      }
    }
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  async function handleRefreshDoctor() {
    setRefreshingDoctor(true);
    try {
      await onRefreshDoctor();
    } finally {
      setRefreshingDoctor(false);
    }
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setSaving(true);
    try {
      await onSaveSettings(form);
      onClose();
    } finally {
      setSaving(false);
    }
  }

  async function handleCookieFileChange(e: ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    const text = await file.text();
    setCookiesText(text);
  }

  async function handleUploadCookiesClick() {
    const trimmed = cookiesText.trim();
    if (!trimmed || uploadingCookies) return;
    setUploadingCookies(true);
    try {
      await onUploadCookies(trimmed);
      setForm((prev) => ({ ...prev, cookie_mode: 'cookies_file' }));
      setCookiesText('');
    } finally {
      setUploadingCookies(false);
    }
  }

  async function handleDisconnectClick(accountId: string) {
    setDisconnectingId(accountId);
    try {
      await onDisconnectTikTok(accountId);
    } finally {
      setDisconnectingId(null);
    }
  }

  async function handleUpdateYtDlpClick() {
    if (updatingYtDlp) return;
    setUpdatingYtDlp(true);
    try {
      const res = await updateYtDlp();
      if (res.ok) {
        onNotify?.(
          'success',
          `yt-dlp diperbarui (${res.status || res.version || 'OK'}).`,
        );
        await onRefreshDoctor();
      } else {
        onNotify?.('error', res.error || 'Gagal memperbarui yt-dlp.');
      }
    } finally {
      setUpdatingYtDlp(false);
    }
  }

  async function handleCheckAppUpdateClick() {
    if (checkingAppUpdate) return;
    setCheckingAppUpdate(true);
    try {
      const res = await checkAppUpdate();
      if (res.ok) {
        onNotify?.(
          res.hasUpdate ? 'info' : 'success',
          res.message || (res.hasUpdate ? 'Update baru tersedia.' : 'Aplikasi sudah versi terbaru.'),
        );
      } else {
        onNotify?.('error', res.error || 'Gagal memeriksa pembaruan aplikasi.');
      }
    } finally {
      setCheckingAppUpdate(false);
    }
  }

  async function handlePickAndroidCookies() {
    if (pickingCookies) return;
    setPickingCookies(true);
    try {
      const res = await pickCookiesFile();
      if (!res.ok) {
        if (res.error) onNotify?.('error', res.error);
        return;
      }
      if (res.content && res.content.trim().length > 0) {
        await onUploadCookies(res.content);
        setForm((prev) => ({ ...prev, cookie_mode: 'cookies_file' }));
        onNotify?.(
          'success',
          `Cookies dari ${res.filename || 'cookies.txt'} berhasil disimpan.`,
        );
      }
    } finally {
      setPickingCookies(false);
    }
  }

  const doctorItems = doctor
    ? [
        { label: 'FFmpeg', ok: doctor.ffmpeg_ok },
        { label: 'ffprobe', ok: doctor.ffprobe_ok },
        { label: 'yt-dlp', ok: doctor.ytdlp_ok },
        { label: 'YuNet ONNX', ok: doctor.yunet_ok },
        { label: isAndroid ? 'ORT (.so)' : 'ORT DLL', ok: doctor.ort_dll_ok },
        ...(typeof doctor.libass_ok === 'boolean'
          ? [{ label: 'libass', ok: doctor.libass_ok }]
          : []),
        ...(!isAndroid
          ? [{ label: 'Whisper CLI', ok: doctor.whisper_cli_ok, optional: true }]
          : []),
      ]
    : [];

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-label="Pengaturan Studio & System Doctor"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="flex max-h-[90vh] w-full max-w-3xl flex-col overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-950 shadow-2xl">
        {/* Modal Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
          <div>
            <h2 className="text-base font-bold text-zinc-100">
              Pengaturan Studio &amp; System Doctor
            </h2>
            <p className="text-xs text-zinc-400">
              Konfigurasi API Key gratis, branding watermark, encoder hardware, dan autentikasi
              cookies.
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Tutup Pengaturan"
            className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-5 w-5" />
          </button>
        </div>

        {/* Scrollable Content */}
        <form onSubmit={handleSave} className="flex-1 space-y-5 overflow-y-auto p-5 text-xs">
          {/* System Doctor Panel */}
          <section className="rounded-xl border border-zinc-800 bg-zinc-900/70 p-4">
            <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 font-semibold text-zinc-100">
                <Activity className="h-4 w-4 text-emerald-400" />
                <span>System Doctor</span>
                {doctor && (
                  <span className="rounded-full border border-emerald-500/40 bg-emerald-500/15 px-2.5 py-0.5 text-[11px] text-emerald-300">
                    {encoderLabel(doctor.encoder)}
                  </span>
                )}
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {isAndroid && (
                  <>
                    <button
                      type="button"
                      disabled={checkingAppUpdate}
                      onClick={handleCheckAppUpdateClick}
                      className="inline-flex min-h-[36px] items-center gap-1.5 rounded-lg border border-sky-500/40 bg-sky-500/15 px-3 py-1.5 text-[11px] font-semibold text-sky-200 transition hover:bg-sky-500/25 disabled:opacity-50"
                    >
                      {checkingAppUpdate ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <Download className="h-3.5 w-3.5" />
                      )}
                      Cek Update App
                    </button>

                    <button
                      type="button"
                      disabled={updatingYtDlp}
                      onClick={handleUpdateYtDlpClick}
                      className="inline-flex min-h-[36px] items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/15 px-3 py-1.5 text-[11px] font-semibold text-amber-200 transition hover:bg-amber-500/25 disabled:opacity-50"
                    >
                      {updatingYtDlp ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <RefreshCw className="h-3.5 w-3.5" />
                      )}
                      Update yt-dlp
                    </button>
                  </>
                )}

                <button
                  type="button"
                  disabled={refreshingDoctor}
                  onClick={handleRefreshDoctor}
                className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 text-[11px] font-medium text-zinc-200 hover:border-amber-500/60 hover:text-amber-300 disabled:opacity-50"
              >
                  <RefreshCw
                    className={`h-3.5 w-3.5 ${refreshingDoctor ? 'animate-spin' : ''}`}
                  />
                  Refresh Check
                </button>
              </div>
            </div>

            {doctor ? (
              <div className="space-y-3">
                <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
                  {doctorItems.map((item) => (
                    <div
                      key={item.label}
                      className="flex items-center justify-between rounded-lg border border-zinc-800 bg-zinc-950/80 px-3 py-2"
                    >
                      <span className="font-medium text-zinc-300">
                        {item.label}
                        {item.optional && (
                          <span className="ml-1 text-[10px] text-zinc-500">(opsional)</span>
                        )}
                      </span>
                      {item.ok ? (
                        <CheckCircle2 className="h-4 w-4 text-emerald-400" />
                      ) : item.optional ? (
                        <span className="h-2.5 w-2.5 rounded-full bg-zinc-600" />
                      ) : (
                        <XCircle className="h-4 w-4 text-rose-400" />
                      )}
                    </div>
                  ))}
                </div>

                <div className="text-[11px] text-zinc-400">
                  Data Dir: <code className="text-zinc-200">{doctor.data_dir}</code>
                </div>

                {doctor.warnings.length > 0 && (
                  <div className="space-y-1 rounded-lg border border-amber-500/30 bg-amber-500/10 p-2.5 text-[11px] text-amber-200">
                    {doctor.warnings.map((w, idx) => (
                      <div key={idx} className="flex items-start gap-1.5">
                        <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                        <span>{w}</span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            ) : (
              <div className="flex items-center gap-2 text-zinc-400">
                <Loader2 className="h-4 w-4 animate-spin" />
                <span>Memeriksa status sistem...</span>
              </div>
            )}
          </section>

          {/* API Keys (Free Tier) */}
          <section className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/70 p-4">
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2 font-semibold text-zinc-100">
                <KeyRound className="h-4 w-4 text-amber-400" />
                <span>API Keys (Gratis / Free Tier)</span>
              </div>
              <button
                type="button"
                onClick={() => setShowSecrets((v) => !v)}
                className="inline-flex items-center gap-1 text-[11px] text-zinc-400 hover:text-zinc-200"
              >
                {showSecrets ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                {showSecrets ? 'Sembunyikan' : 'Tampilkan Key'}
              </button>
            </div>

            <div className="grid gap-3 sm:grid-cols-2">
              <label className="space-y-1">
                <span className="text-zinc-300">Gemini API Key (Skoring &amp; Terjemahan)</span>
                <input
                  type={showSecrets ? 'text' : 'password'}
                  value={form.gemini_api_key ?? ''}
                  onChange={(e) => setForm({ ...form, gemini_api_key: e.target.value })}
                  placeholder="AIza..."
                  className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
                />
              </label>

              <label className="space-y-1">
                <span className="text-zinc-300">Groq API Key (Whisper Word-Level Cepat)</span>
                <input
                  type={showSecrets ? 'text' : 'password'}
                  value={form.groq_api_key ?? ''}
                  onChange={(e) => setForm({ ...form, groq_api_key: e.target.value })}
                  placeholder="gsk_..."
                  className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
                />
              </label>
            </div>

            <details className="rounded-lg border border-zinc-800 bg-zinc-950/60 p-3">
              <summary className="cursor-pointer font-medium text-zinc-300">
                Opsi Lanjutan: Custom OpenAI-Compatible &amp; Whisper CLI Lokal
              </summary>
              <div className="mt-3 grid gap-3 sm:grid-cols-2">
                <label className="space-y-1">
                  <span className="text-zinc-400">Custom OpenAI Base URL</span>
                  <input
                    type="text"
                    value={form.custom_openai_url ?? ''}
                    onChange={(e) => setForm({ ...form, custom_openai_url: e.target.value })}
                    placeholder="https://openrouter.ai/api/v1"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 text-zinc-100 outline-none focus:border-amber-500"
                  />
                </label>

                <label className="space-y-1">
                  <span className="text-zinc-400">Custom LLM Model</span>
                  <input
                    type="text"
                    value={form.custom_llm_model ?? ''}
                    onChange={(e) => setForm({ ...form, custom_llm_model: e.target.value })}
                    placeholder="meta-llama/llama-3.3-70b-instruct"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 text-zinc-100 outline-none focus:border-amber-500"
                  />
                </label>

                <label className="space-y-1 sm:col-span-2">
                  <span className="text-zinc-400">Custom OpenAI API Key</span>
                  <input
                    type={showSecrets ? 'text' : 'password'}
                    value={form.custom_openai_key ?? ''}
                    onChange={(e) => setForm({ ...form, custom_openai_key: e.target.value })}
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 text-zinc-100 outline-none focus:border-amber-500"
                  />
                </label>

                {!isAndroid && (
                  <>
                    <label className="space-y-1">
                      <span className="text-zinc-400">Path whisper-cli.exe</span>
                      <input
                        type="text"
                        value={form.whisper_cli_path ?? ''}
                        onChange={(e) => setForm({ ...form, whisper_cli_path: e.target.value })}
                        placeholder="C:\tools\whisper-cli.exe"
                        className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 text-zinc-100 outline-none focus:border-amber-500"
                      />
                    </label>

                    <label className="space-y-1">
                      <span className="text-zinc-400">Path Model Whisper (.bin)</span>
                      <input
                        type="text"
                        value={form.whisper_model_path ?? ''}
                        onChange={(e) => setForm({ ...form, whisper_model_path: e.target.value })}
                        placeholder="C:\models\ggml-base.bin"
                        className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-1.5 text-zinc-100 outline-none focus:border-amber-500"
                      />
                    </label>
                  </>
                )}
              </div>
            </details>
          </section>

          {/* Branding Clipper & Encoder */}
          <section className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/70 p-4">
            <div className="flex items-center gap-2 font-semibold text-zinc-100">
              <Palette className="h-4 w-4 text-amber-400" />
              <span>Branding Clipper &amp; Encoder</span>
            </div>

            <div className="grid gap-3 sm:grid-cols-3">
              <label className="space-y-1">
                <span className="text-zinc-300">Default @watermark</span>
                <input
                  type="text"
                  value={form.watermark_text ?? ''}
                  onChange={(e) => setForm({ ...form, watermark_text: e.target.value })}
                  placeholder="@NamaChannelKamu"
                  className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
                />
              </label>

              <label className="space-y-1">
                <span className="text-zinc-300">Preferred Encoder</span>
                <select
                  value={(form.preferred_encoder as PreferredEncoder) ?? 'auto'}
                  onChange={(e) => setForm({ ...form, preferred_encoder: e.target.value })}
                  className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
                >
                  <option value="auto">Auto (Deteksi GPU/QSV)</option>
                  <option value="qsv">Intel QuickSync (QSV)</option>
                  <option value="nvenc">NVIDIA NVENC</option>
                  <option value="libx264">CPU libx264</option>
                </select>
              </label>

              <label className="space-y-1">
                <span className="text-zinc-300">Default Terjemahan</span>
                <select
                  value={form.default_translate_lang ?? ''}
                  onChange={(e) => setForm({ ...form, default_translate_lang: e.target.value })}
                  className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
                >
                  <option value="">Off (Bahasa Asli)</option>
                  <option value="id">Indonesia (id)</option>
                  <option value="en">English (en)</option>
                </select>
              </label>
            </div>

            <label className="inline-flex cursor-pointer items-center gap-2 text-zinc-200">
              <input
                type="checkbox"
                checked={form.show_source_credit !== 'false'}
                onChange={(e) =>
                  setForm({
                    ...form,
                    show_source_credit: e.target.checked ? 'true' : 'false',
                  })
                }
                className="h-4 w-4 rounded border-zinc-700 bg-zinc-950 accent-amber-500"
              />
              <span>Tampilkan Kredit Sumber Channel (&quot;Sumber: Nama Channel&quot;)</span>
            </label>
          </section>

          {/* Cookies Auth */}
          <section className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/70 p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 font-semibold text-zinc-100">
                <Cookie className="h-4 w-4 text-amber-400" />
                <span>Autentikasi Cookies (TikTok / IG / X / Age-Gated)</span>
              </div>

              {(form.cookies_file_path || settings?.cookies_file_path) && (
                <span className="rounded bg-zinc-950 px-2 py-0.5 font-mono text-[10px] text-emerald-300">
                  File: {form.cookies_file_path || settings?.cookies_file_path}
                </span>
              )}
            </div>

            {!isAndroid ? (
              <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 text-[11px] leading-relaxed text-amber-200">
                <div className="mb-1 flex items-center gap-1.5 font-semibold text-amber-300">
                  <AlertTriangle className="h-3.5 w-3.5" />
                  <span>Catatan Penting Windows: Chrome / Edge / Brave v20 App-Bound Encryption</span>
                </div>
                Browser berbasis Chromium terbaru di Windows mengenkripsi cookie dengan kunci{' '}
                <code>v20</code> App-Bound Encryption sehingga <code>yt-dlp</code> tidak dapat
                membaca cookie langsung dari Chrome/Edge/Brave. Gunakan mode{' '}
                <strong>Firefox</strong> (tanpa v20) atau ekspor file Netscape{' '}
                <code>cookies.txt</code> dari browser via ekstensi{' '}
                <em>Get cookies.txt LOCALLY</em> lalu unggah di bawah ini.
              </div>
            ) : (
              <div className="rounded-xl border border-sky-500/30 bg-sky-500/10 p-3 text-[11px] leading-relaxed text-sky-200">
                Di Android, gunakan file Netscape <code>cookies.txt</code> untuk video age-gated,
                TikTok, Instagram, atau X. Ekspor file dari browser Anda lalu pilih lewat tombol di
                bawah.
              </div>
            )}

            <label className="block space-y-1">
              <span className="text-zinc-300">Mode Autentikasi Cookies</span>
              <select
                value={
                  isAndroid && form.cookie_mode === 'firefox'
                    ? 'none'
                    : ((form.cookie_mode as CookieMode) ?? 'none')
                }
                onChange={(e) => setForm({ ...form, cookie_mode: e.target.value })}
                className="min-h-[42px] w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
              >
                <option value="none">Tanpa Cookies (Video Publik)</option>
                {!isAndroid && (
                  <option value="firefox">Baca Cookies dari Firefox Browser</option>
                )}
                <option value="cookies_file">Gunakan File Netscape cookies.txt</option>
              </select>
            </label>

            <div className="space-y-2 rounded-lg border border-zinc-800 bg-zinc-950/70 p-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-medium text-zinc-300">
                  Unggah atau Tempel Isi <code>cookies.txt</code>
                </span>
                {isAndroid ? (
                  <button
                    type="button"
                    disabled={pickingCookies}
                    onClick={handlePickAndroidCookies}
                    className="inline-flex min-h-[40px] cursor-pointer items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/15 px-3 py-1.5 text-[11px] font-semibold text-amber-200 hover:bg-amber-500/25 disabled:opacity-50"
                  >
                    {pickingCookies ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Upload className="h-3.5 w-3.5" />
                    )}
                    Pilih File cookies.txt (HP)
                  </button>
                ) : (
                  <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-[11px] font-medium text-zinc-200 hover:border-amber-500/60">
                    <Upload className="h-3.5 w-3.5" />
                    Pilih File .txt
                    <input
                      type="file"
                      accept=".txt,text/plain"
                      onChange={handleCookieFileChange}
                      className="hidden"
                    />
                  </label>
                )}
              </div>

              <textarea
                rows={3}
                value={cookiesText}
                onChange={(e) => setCookiesText(e.target.value)}
                placeholder="# Netscape HTTP Cookie File&#10;.youtube.com	TRUE	/	TRUE	..."
                className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 font-mono text-[11px] text-zinc-200 placeholder-zinc-600 outline-none focus:border-amber-500"
              />

              <div className="flex justify-end">
                <button
                  type="button"
                  disabled={!cookiesText.trim() || uploadingCookies}
                  onClick={handleUploadCookiesClick}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-800 px-3 py-1.5 text-[11px] font-semibold text-zinc-100 transition hover:bg-zinc-700 disabled:opacity-40"
                >
                  {uploadingCookies ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Upload className="h-3.5 w-3.5" />
                  )}
                  Simpan cookies.txt ke Server
                </button>
              </div>
            </div>
          </section>

          {/* Connected TikTok Accounts (Zero-Config for end users, hidden on Android V1) */}
          {!isAndroid && (
          <section className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/60 p-4 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 font-semibold text-zinc-200">
                <TikTokLogo className="h-4 w-4" />
                <span>Akun TikTok Terhubung</span>
              </div>
              <span className="rounded bg-zinc-950 px-2 py-0.5 text-[11px] text-zinc-400">
                {tiktokAccounts.length} akun terhubung
              </span>
            </div>

            <div className="space-y-2 rounded-lg border border-zinc-800 bg-zinc-950/70 p-3">
              {tiktokAccounts.length === 0 ? (
                <p className="text-center text-[11px] text-zinc-400">
                  Belum ada akun TikTok terhubung. Klik tombol di bawah untuk langsung login lewat
                  TikTok.
                </p>
              ) : (
                <div className="space-y-2">
                  {tiktokAccounts.map((acc) => {
                    const expiresDate = new Date(acc.expires_at);
                    const isValidDate = !Number.isNaN(expiresDate.getTime());
                    return (
                      <div
                        key={acc.id}
                        className="flex items-center justify-between gap-3 rounded-lg border border-zinc-800 bg-zinc-900/80 px-3 py-2"
                      >
                        <div className="flex min-w-0 items-center gap-2.5">
                          {acc.avatar_url ? (
                            <img
                              src={acc.avatar_url}
                              alt={acc.display_name}
                              width={32}
                              height={32}
                              className="h-8 w-8 shrink-0 rounded-full object-cover"
                            />
                          ) : (
                            <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-zinc-800 text-xs font-bold text-white">
                              {(acc.display_name || 'T').slice(0, 1).toUpperCase()}
                            </div>
                          )}
                          <div className="min-w-0">
                            <p className="truncate font-semibold text-zinc-100">
                              {acc.display_name}
                            </p>
                            <p className="truncate text-[10px] text-zinc-400">
                              {isValidDate
                                ? `Token aktif s.d. ${expiresDate.toLocaleString('id-ID')}`
                                : 'Token tersimpan (auto-refresh)'}
                            </p>
                          </div>
                        </div>

                        <button
                          type="button"
                          disabled={disconnectingId === acc.id}
                          onClick={() => handleDisconnectClick(acc.id)}
                          className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-rose-500/30 bg-rose-500/10 px-2.5 py-1.5 text-[11px] font-medium text-rose-300 hover:bg-rose-500/20 disabled:opacity-40"
                        >
                          {disconnectingId === acc.id ? (
                            <Loader2 className="h-3 w-3 animate-spin" />
                          ) : (
                            <Trash2 className="h-3 w-3" />
                          )}
                          Putuskan
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}

              <div className="flex items-center justify-between gap-2 pt-1">
                {!tiktokConfigured ? (
                  <span className="text-[11px] text-amber-300">
                    Login TikTok belum diaktifkan di server.
                  </span>
                ) : (
                  <span />
                )}
                <TikTokLoginButton
                  label={
                    tiktokAccounts.length === 0
                      ? 'Masuk dengan TikTok'
                      : '+ Tambah Akun TikTok'
                  }
                  size="sm"
                  loading={connectingTikTok}
                  configured={tiktokConfigured}
                  onClick={() => void onConnectTikTok()}
                />
              </div>
            </div>
          </section>
          )}

          {/* Footer actions */}
          <div className="flex items-center justify-end gap-2 border-t border-zinc-800 pt-4">
            <button
              type="button"
              onClick={onClose}
              className="rounded-xl border border-zinc-700 bg-zinc-900 px-4 py-2 text-xs font-medium text-zinc-300 hover:bg-zinc-800"
            >
              Tutup
            </button>
            <button
              type="submit"
              disabled={saving}
              className="inline-flex items-center gap-1.5 rounded-xl bg-amber-500 px-5 py-2 text-xs font-bold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-50"
            >
              {saving ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Save className="h-3.5 w-3.5" />
              )}
              Simpan Pengaturan
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
