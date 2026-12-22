import { useEffect, useRef, useState } from 'react';
import { ChevronDown, Loader2, Trash2 } from 'lucide-react';
import type { SocialAccountPublic } from '../types';
import { TikTokLoginButton, TikTokLogo } from './TikTokIcon';

interface TikTokNavbarMenuProps {
  accounts: SocialAccountPublic[];
  configured: boolean;
  connecting: boolean;
  onConnect: () => Promise<void>;
  onDisconnect: (accountId: string) => Promise<void>;
}

export function TikTokNavbarMenu({
  accounts,
  configured,
  connecting,
  onConnect,
  onDisconnect,
}: TikTokNavbarMenuProps) {
  const [open, setOpen] = useState(false);
  const [disconnectingId, setDisconnectingId] = useState<string | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    function onPointerDown(e: MouseEvent) {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    }
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === 'Escape') {
        setOpen(false);
      }
    }
    window.addEventListener('mousedown', onPointerDown);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('mousedown', onPointerDown);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  if (accounts.length === 0) {
    return (
      <TikTokLoginButton
        label="Masuk TikTok"
        size="sm"
        loading={connecting}
        configured={configured}
        onClick={() => void onConnect()}
      />
    );
  }

  const primary = accounts[0];
  const extraCount = accounts.length - 1;

  async function handleDisconnect(accountId: string) {
    setDisconnectingId(accountId);
    try {
      await onDisconnect(accountId);
    } finally {
      setDisconnectingId(null);
    }
  }

  return (
    <div ref={containerRef} className="relative">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        aria-haspopup="menu"
        className="inline-flex items-center gap-2 rounded-xl border border-zinc-700/80 bg-zinc-900 px-2.5 py-1 text-xs font-semibold text-zinc-100 transition hover:border-zinc-500 hover:bg-zinc-800"
      >
        <TikTokLogo className="h-3.5 w-3.5 shrink-0" />
        {primary.avatar_url ? (
          <img
            src={primary.avatar_url}
            alt={primary.display_name}
            width={20}
            height={20}
            className="h-5 w-5 shrink-0 rounded-full object-cover"
          />
        ) : (
          <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-zinc-800 text-[10px] font-bold text-white">
            {(primary.display_name || 'T').slice(0, 1).toUpperCase()}
          </span>
        )}
        <span className="max-w-[120px] truncate">{primary.display_name}</span>
        {extraCount > 0 && (
          <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-300">
            +{extraCount}
          </span>
        )}
        <ChevronDown className="h-3.5 w-3.5 text-zinc-400" />
      </button>

      {open && (
        <div
          role="menu"
          className="absolute right-0 top-full z-40 mt-2 w-72 rounded-2xl border border-zinc-800 bg-zinc-950 p-3 shadow-2xl"
        >
          <div className="mb-2 flex items-center justify-between px-1">
            <span className="text-[11px] font-semibold text-zinc-300">
              Akun TikTok Terhubung
            </span>
            <span className="rounded-full bg-zinc-900 px-2 py-0.5 text-[10px] text-zinc-400">
              {accounts.length}
            </span>
          </div>

          <div className="space-y-1.5">
            {accounts.map((acc) => (
              <div
                key={acc.id}
                className="flex items-center justify-between gap-2 rounded-xl border border-zinc-800/80 bg-zinc-900/70 px-2.5 py-2"
              >
                <div className="flex min-w-0 items-center gap-2">
                  {acc.avatar_url ? (
                    <img
                      src={acc.avatar_url}
                      alt={acc.display_name}
                      width={28}
                      height={28}
                      className="h-7 w-7 shrink-0 rounded-full object-cover"
                    />
                  ) : (
                    <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-zinc-800 text-[11px] font-bold text-white">
                      {(acc.display_name || 'T').slice(0, 1).toUpperCase()}
                    </div>
                  )}
                  <span className="truncate text-xs font-medium text-zinc-100">
                    {acc.display_name}
                  </span>
                </div>

                <button
                  type="button"
                  disabled={disconnectingId === acc.id}
                  onClick={() => void handleDisconnect(acc.id)}
                  title="Putuskan akun TikTok"
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[10px] font-medium text-rose-300 hover:bg-rose-500/20 disabled:opacity-40"
                >
                  {disconnectingId === acc.id ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <Trash2 className="h-3 w-3" />
                  )}
                  Putuskan
                </button>
              </div>
            ))}
          </div>

          <div className="mt-3 border-t border-zinc-800 pt-2.5">
            <TikTokLoginButton
              label="+ Tambah Akun TikTok"
              size="sm"
              fullWidth
              loading={connecting}
              configured={configured}
              onClick={() => {
                setOpen(false);
                void onConnect();
              }}
            />
          </div>
        </div>
      )}
    </div>
  );
}
