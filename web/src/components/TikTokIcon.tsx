import { Loader2 } from 'lucide-react';

interface TikTokLogoProps {
  className?: string;
}

/** Multi-layer TikTok musical-note brand mark (cyan, rose, white). */
export function TikTokLogo({ className = 'h-4 w-4' }: TikTokLogoProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      className={className}
    >
      <path
        d="M16.6 5.82c.96 1.07 2.28 1.75 3.75 1.88v3.13a7.17 7.17 0 0 1-3.75-1.08v5.56a5.92 5.92 0 1 1-5.92-5.92c.37 0 .74.03 1.09.1v3.21a2.78 2.78 0 1 0 1.7 2.61V2.5h3.13v3.32Z"
        fill="#25F4EE"
        transform="translate(-0.75 -0.45)"
      />
      <path
        d="M16.6 5.82c.96 1.07 2.28 1.75 3.75 1.88v3.13a7.17 7.17 0 0 1-3.75-1.08v5.56a5.92 5.92 0 1 1-5.92-5.92c.37 0 .74.03 1.09.1v3.21a2.78 2.78 0 1 0 1.7 2.61V2.5h3.13v3.32Z"
        fill="#FE2C55"
        transform="translate(0.75 0.45)"
      />
      <path
        d="M16.6 5.82c.96 1.07 2.28 1.75 3.75 1.88v3.13a7.17 7.17 0 0 1-3.75-1.08v5.56a5.92 5.92 0 1 1-5.92-5.92c.37 0 .74.03 1.09.1v3.21a2.78 2.78 0 1 0 1.7 2.61V2.5h3.13v3.32Z"
        fill="#FFFFFF"
      />
    </svg>
  );
}

interface TikTokLoginButtonProps {
  label?: string;
  loading?: boolean;
  disabled?: boolean;
  configured?: boolean;
  size?: 'sm' | 'md' | 'lg';
  fullWidth?: boolean;
  onClick: () => void;
}

export function TikTokLoginButton({
  label = 'Masuk dengan TikTok',
  loading = false,
  disabled = false,
  configured = true,
  size = 'md',
  fullWidth = false,
  onClick,
}: TikTokLoginButtonProps) {
  const isDisabled = disabled || loading || !configured;
  const sizeClass =
    size === 'sm'
      ? 'px-3 py-1.5 text-xs gap-1.5 rounded-xl'
      : size === 'lg'
        ? 'px-5 py-2.5 text-sm gap-2 rounded-xl'
        : 'px-4 py-2 text-xs gap-2 rounded-xl';

  return (
    <button
      type="button"
      disabled={isDisabled}
      onClick={onClick}
      title={!configured ? 'Login TikTok belum diaktifkan di server' : undefined}
      className={`inline-flex items-center justify-center border border-zinc-700 bg-black font-semibold text-white shadow-sm transition hover:border-zinc-500 hover:bg-zinc-900 disabled:cursor-not-allowed disabled:opacity-50 ${sizeClass} ${fullWidth ? 'w-full' : ''}`}
    >
      {loading ? (
        <Loader2 className="h-4 w-4 animate-spin text-white" />
      ) : (
        <TikTokLogo className={size === 'lg' ? 'h-5 w-5 shrink-0' : 'h-4 w-4 shrink-0'} />
      )}
      <span>{label}</span>
    </button>
  );
}
