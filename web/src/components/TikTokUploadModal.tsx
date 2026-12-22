import { useEffect, useState, type FormEvent } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  ClipboardCopy,
  Loader2,
  Plus,
  Send,
  Smartphone,
  UploadCloud,
  X,
} from 'lucide-react';
import { getTikTokCreatorInfo } from '../api';
import { composeTikTokCaption } from '../lib/studioMath';
import { TikTokLoginButton, TikTokLogo } from './TikTokIcon';
import type {
  CandidateRow,
  ClipRow,
  SocialAccountPublic,
  TikTokCreatorInfo,
  TikTokPublishMode,
  TikTokPublishPayload,
} from '../types';

const TIKTOK_CAPTION_MAX = 2200;

const PRIVACY_LABELS: Record<string, string> = {
  PUBLIC_TO_EVERYONE: 'Publik (Semua Orang)',
  MUTUAL_FOLLOW_FRIENDS: 'Teman (Saling Follow)',
  FOLLOWER_OF_CREATOR: 'Pengikut',
  SELF_ONLY: 'Privat (Hanya Saya)',
};

interface TikTokUploadModalProps {
  open: boolean;
  candidate: CandidateRow;
  latestClip: ClipRow | null;
  hasUnsavedChanges: boolean;
  initialTitle: string;
  initialCaption: string;
  initialHashtags: string[];
  accounts: SocialAccountPublic[];
  tiktokConfigured: boolean;
  connectingTikTok: boolean;
  submitting: boolean;
  onClose: () => void;
  onConnectTikTok: () => Promise<void>;
  onSubmit: (payload: Omit<TikTokPublishPayload, 'clip_id' | 'force_render'>) => Promise<void>;
}

export function TikTokUploadModal({
  open,
  candidate,
  latestClip,
  hasUnsavedChanges,
  initialTitle,
  initialCaption,
  initialHashtags,
  accounts,
  tiktokConfigured,
  connectingTikTok,
  submitting,
  onClose,
  onConnectTikTok,
  onSubmit,
}: TikTokUploadModalProps) {
  const [accountId, setAccountId] = useState('');
  const [mode, setMode] = useState<TikTokPublishMode>('inbox');
  const [caption, setCaption] = useState('');
  const [privacyLevel, setPrivacyLevel] = useState('SELF_ONLY');
  const [allowComment, setAllowComment] = useState(true);
  const [allowDuet, setAllowDuet] = useState(true);
  const [allowStitch, setAllowStitch] = useState(true);

  const [creatorInfo, setCreatorInfo] = useState<TikTokCreatorInfo | null>(null);
  const [loadingCreatorInfo, setLoadingCreatorInfo] = useState(false);
  const [creatorInfoError, setCreatorInfoError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setAccountId((prev) =>
      prev && accounts.some((a) => a.id === prev) ? prev : accounts[0]?.id ?? '',
    );
    setMode('inbox');
    setCaption(composeTikTokCaption(initialTitle, initialCaption, initialHashtags, TIKTOK_CAPTION_MAX));
    setCreatorInfo(null);
    setCreatorInfoError(null);
  }, [open, candidate.id, accounts, initialTitle, initialCaption, initialHashtags]);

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

  useEffect(() => {
    if (!open || mode !== 'direct' || !accountId) {
      return;
    }
    let cancelled = false;
    setLoadingCreatorInfo(true);
    setCreatorInfoError(null);
    void getTikTokCreatorInfo(accountId)
      .then((info) => {
        if (cancelled) return;
        setCreatorInfo(info);
        const options = info.privacy_level_options;
        if (options.length > 0) {
          setPrivacyLevel((prev) => (options.includes(prev) ? prev : options[0]));
        } else {
          setPrivacyLevel('SELF_ONLY');
        }
        setAllowComment(!info.comment_disabled);
        setAllowDuet(!info.duet_disabled);
        setAllowStitch(!info.stitch_disabled);
      })
      .catch((err) => {
        if (cancelled) return;
        setCreatorInfoError(
          err instanceof Error ? err.message : 'Gagal memuat info kreator TikTok.',
        );
      })
      .finally(() => {
        if (!cancelled) setLoadingCreatorInfo(false);
      });

    return () => {
      cancelled = true;
    };
  }, [open, mode, accountId]);

  if (!open) {
    return null;
  }

  const willAutoRender = hasUnsavedChanges || !latestClip;
  const privacyOptions =
    creatorInfo && creatorInfo.privacy_level_options.length > 0
      ? creatorInfo.privacy_level_options
      : ['SELF_ONLY'];
  const onlySelfOnly = privacyOptions.length === 1 && privacyOptions[0] === 'SELF_ONLY';

  async function handleFormSubmit(e: FormEvent) {
    e.preventDefault();
    if (!accountId || submitting) return;

    if (mode === 'inbox' && caption.trim()) {
      try {
        await navigator.clipboard.writeText(caption);
      } catch {
        // Clipboard permission is optional; user can copy again from the upload card.
      }
    }

    await onSubmit({
      account_id: accountId,
      mode,
      caption: caption.slice(0, TIKTOK_CAPTION_MAX),
      privacy_level: mode === 'direct' ? privacyLevel : null,
      disable_comment: mode === 'direct' ? !allowComment : false,
      disable_duet: mode === 'direct' ? !allowDuet : false,
      disable_stitch: mode === 'direct' ? !allowStitch : false,
    });
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-labelledby="tiktok-upload-modal-title"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-2xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
        <div className="mb-4 flex items-center justify-between gap-2 border-b border-zinc-800 pb-3">
          <div className="flex items-center gap-2">
            <UploadCloud className="h-5 w-5 text-amber-400" />
            <h2
              id="tiktok-upload-modal-title"
              className="text-sm font-bold text-zinc-100"
            >
              Upload Klip #{candidate.rank} ke TikTok
            </h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Tutup dialog upload TikTok"
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-900 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {accounts.length === 0 ? (
          <div className="space-y-4 rounded-xl border border-zinc-800 bg-zinc-900/60 p-7 text-center text-xs">
            <div className="mx-auto flex h-14 w-14 items-center justify-center rounded-2xl border border-zinc-700 bg-black shadow-lg">
              <TikTokLogo className="h-8 w-8" />
            </div>
            <div className="space-y-1.5">
              <p className="text-sm font-bold text-zinc-100">Masuk ke TikTok untuk Upload</p>
              <p className="mx-auto max-w-xs leading-relaxed text-zinc-400">
                Hubungkan akun TikTok langsung lewat halaman resmi TikTok. Setelah berhasil, form
                upload akan langsung terbuka otomatis.
              </p>
            </div>
            {!tiktokConfigured && (
              <p className="text-[11px] text-amber-300">
                Login TikTok belum diaktifkan pada server ini.
              </p>
            )}
            <div className="flex flex-col items-center gap-2 pt-1 sm:flex-row sm:justify-center">
              <button
                type="button"
                onClick={onClose}
                className="rounded-xl border border-zinc-700 bg-zinc-900 px-4 py-2 font-medium text-zinc-300 hover:bg-zinc-800"
              >
                Batal
              </button>
              <TikTokLoginButton
                label="Lanjutkan dengan TikTok"
                size="md"
                loading={connectingTikTok}
                configured={tiktokConfigured}
                onClick={() => void onConnectTikTok()}
              />
            </div>
          </div>
        ) : (
          <form onSubmit={handleFormSubmit} className="space-y-4 text-xs">
            {/* Pipeline status banner */}
            <div
              className={`flex items-start gap-2 rounded-xl border px-3 py-2.5 text-[11px] ${
                willAutoRender
                  ? 'border-amber-500/30 bg-amber-500/10 text-amber-200'
                  : 'border-emerald-500/30 bg-emerald-500/10 text-emerald-200'
              }`}
            >
              {willAutoRender ? (
                <Loader2 className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
              ) : (
                <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-400" />
              )}
              <span>
                {willAutoRender
                  ? 'Akan otomatis: Simpan Perubahan -> Render MP4 9:16 -> Upload ke TikTok.'
                  : 'MP4 9:16 terbaru sudah siap — akan langsung diunggah tanpa render ulang.'}
              </span>
            </div>

            {/* Target account selector */}
            <div className="space-y-1">
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium text-zinc-300">Akun TikTok Tujuan</span>
                <button
                  type="button"
                  disabled={connectingTikTok || !tiktokConfigured}
                  onClick={() => void onConnectTikTok()}
                  className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-300 hover:text-white disabled:opacity-40"
                >
                  {connectingTikTok ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <Plus className="h-3 w-3" />
                  )}
                  Tambah Akun
                </button>
              </div>
              <select
                value={accountId}
                onChange={(e) => setAccountId(e.target.value)}
                aria-label="Akun TikTok Tujuan"
                className="w-full rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-zinc-100 outline-none focus:border-amber-500"
              >
                {accounts.map((acc) => (
                  <option key={acc.id} value={acc.id}>
                    {acc.display_name}
                  </option>
                ))}
              </select>
            </div>

            {/* Mode selector */}
            <div className="space-y-1.5">
              <span className="font-medium text-zinc-300">Mode Pengiriman</span>
              <div className="grid gap-2 sm:grid-cols-2">
                <button
                  type="button"
                  onClick={() => setMode('inbox')}
                  className={`rounded-xl border p-3 text-left transition ${
                    mode === 'inbox'
                      ? 'border-amber-500 bg-amber-500/10 text-zinc-100'
                      : 'border-zinc-800 bg-zinc-900/60 text-zinc-400 hover:border-zinc-700'
                  }`}
                >
                  <div className="mb-1 flex items-center gap-1.5 font-semibold text-amber-300">
                    <Smartphone className="h-3.5 w-3.5" />
                    <span>Inbox / Draft (Disarankan)</span>
                  </div>
                  <p className="text-[11px] leading-snug text-zinc-400">
                    Video masuk ke Inbox TikTok di HP. Bisa langsung post Publik &amp; pilih musik.
                    Caption otomatis disalin ke clipboard.
                  </p>
                </button>

                <button
                  type="button"
                  onClick={() => setMode('direct')}
                  className={`rounded-xl border p-3 text-left transition ${
                    mode === 'direct'
                      ? 'border-emerald-500 bg-emerald-500/10 text-zinc-100'
                      : 'border-zinc-800 bg-zinc-900/60 text-zinc-400 hover:border-zinc-700'
                  }`}
                >
                  <div className="mb-1 flex items-center gap-1.5 font-semibold text-emerald-300">
                    <Send className="h-3.5 w-3.5" />
                    <span>Direct Post Langsung</span>
                  </div>
                  <p className="text-[11px] leading-snug text-zinc-400">
                    Tayang langsung ke profil TikTok beserta caption &amp; pengaturan interaksi.
                  </p>
                </button>
              </div>
            </div>

            {/* Direct Post mandatory creator settings */}
            {mode === 'direct' && (
              <div className="space-y-2.5 rounded-xl border border-zinc-800 bg-zinc-900/60 p-3">
                {loadingCreatorInfo ? (
                  <div className="flex items-center gap-2 text-[11px] text-zinc-400">
                    <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-400" />
                    Memuat pengaturan privasi dari TikTok...
                  </div>
                ) : creatorInfoError ? (
                  <div className="flex items-start gap-2 text-[11px] text-rose-300">
                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                    <span>{creatorInfoError}</span>
                  </div>
                ) : (
                  <>
                    <label className="block space-y-1">
                      <span className="font-medium text-zinc-300">Visibilitas (Privacy Level)</span>
                      <select
                        value={privacyLevel}
                        onChange={(e) => setPrivacyLevel(e.target.value)}
                        className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-3 py-2 text-zinc-100 outline-none focus:border-emerald-500"
                      >
                        {privacyOptions.map((opt) => (
                          <option key={opt} value={opt}>
                            {PRIVACY_LABELS[opt] ?? opt}
                          </option>
                        ))}
                      </select>
                    </label>

                    {onlySelfOnly && (
                      <p className="text-[11px] leading-snug text-amber-300/90">
                        Aplikasi TikTok masih berstatus belum diaudit, sehingga Direct Post dikunci
                        ke <strong>Privat (SELF_ONLY)</strong>. Gunakan mode{' '}
                        <strong>Inbox / Draft</strong> jika ingin langsung posting Publik lewat HP.
                      </p>
                    )}

                    <div className="flex flex-wrap gap-4 pt-1 text-[11px] text-zinc-300">
                      <label className="inline-flex cursor-pointer items-center gap-1.5">
                        <input
                          type="checkbox"
                          checked={allowComment}
                          disabled={creatorInfo?.comment_disabled}
                          onChange={(e) => setAllowComment(e.target.checked)}
                          className="accent-emerald-500"
                        />
                        Izinkan Komentar
                      </label>
                      <label className="inline-flex cursor-pointer items-center gap-1.5">
                        <input
                          type="checkbox"
                          checked={allowDuet}
                          disabled={creatorInfo?.duet_disabled}
                          onChange={(e) => setAllowDuet(e.target.checked)}
                          className="accent-emerald-500"
                        />
                        Izinkan Duet
                      </label>
                      <label className="inline-flex cursor-pointer items-center gap-1.5">
                        <input
                          type="checkbox"
                          checked={allowStitch}
                          disabled={creatorInfo?.stitch_disabled}
                          onChange={(e) => setAllowStitch(e.target.checked)}
                          className="accent-emerald-500"
                        />
                        Izinkan Stitch
                      </label>
                    </div>
                  </>
                )}
              </div>
            )}

            {/* Combined Caption + Hashtags */}
            <label className="block space-y-1">
              <div className="flex items-center justify-between">
                <span className="font-medium text-zinc-300">
                  {mode === 'inbox'
                    ? 'Caption & Hashtag (Otomatis Disalin ke Clipboard)'
                    : 'Caption & Hashtag TikTok'}
                </span>
                <span
                  className={`font-mono text-[10px] ${
                    caption.length > TIKTOK_CAPTION_MAX - 100 ? 'text-amber-300' : 'text-zinc-500'
                  }`}
                >
                  {caption.length} / {TIKTOK_CAPTION_MAX}
                </span>
              </div>
              <textarea
                rows={4}
                maxLength={TIKTOK_CAPTION_MAX}
                value={caption}
                onChange={(e) => setCaption(e.target.value)}
                className="w-full rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs leading-relaxed text-zinc-100 outline-none focus:border-amber-500"
              />
            </label>

            <div className="flex items-center justify-end gap-2 border-t border-zinc-800 pt-3">
              <button
                type="button"
                onClick={onClose}
                className="rounded-xl border border-zinc-700 bg-zinc-900 px-4 py-2 font-medium text-zinc-300 hover:bg-zinc-800"
              >
                Batal
              </button>
              <button
                type="submit"
                disabled={submitting || !accountId || (mode === 'direct' && loadingCreatorInfo)}
                className="inline-flex items-center gap-1.5 rounded-xl bg-amber-500 px-5 py-2 font-bold text-zinc-950 transition hover:bg-amber-400 disabled:cursor-not-allowed disabled:opacity-50"
              >
                {submitting ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : mode === 'inbox' ? (
                  <ClipboardCopy className="h-3.5 w-3.5" />
                ) : (
                  <Send className="h-3.5 w-3.5" />
                )}
                {mode === 'inbox' ? 'Salin & Kirim ke Inbox' : 'Publish ke TikTok'}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}
