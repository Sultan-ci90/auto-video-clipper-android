import { useEffect, useState, type FormEvent } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  Languages,
  Loader2,
  Play,
  Sparkles,
  Zap,
} from 'lucide-react';
import {
  mergeJobsWithLiveEvents,
  pickLatestFailedJob,
  pickLatestJobsByKey,
} from '../lib/studioMath';
import type { JobRow, LayoutMode, ProgressEvent } from '../types';

interface IngestBarProps {
  defaultTranslateLang: string;
  activeJobs: JobRow[];
  liveEvents: Record<string, ProgressEvent>;
  onSubmitProject: (payload: {
    url: string;
    category: string;
    default_layout: LayoutMode;
    translate_lang: string | null;
    auto_render_top_n: number;
  }) => Promise<void>;
}

const CATEGORIES = [
  { value: 'gaming', label: 'Gaming' },
  { value: 'podcast', label: 'Podcast' },
  { value: 'talkshow', label: 'Talkshow' },
  { value: 'irl', label: 'IRL / Vlog' },
  { value: 'general', label: 'General' },
];

const LAYOUTS: { value: LayoutMode; label: string }[] = [
  { value: 'auto', label: 'Auto (Pintar)' },
  { value: 'face', label: 'Face Tracking' },
  { value: 'split', label: 'Split-Screen (Facecam)' },
  { value: 'blur', label: 'Blur Fit (Full Layar)' },
];

function jobTypeLabel(jobType: string): string {
  switch (jobType) {
    case 'discover':
      return 'Discovery & Analisis';
    case 'prepare':
      return 'Siapkan Slice & Subtitle';
    case 'render':
      return 'Render MP4 9:16';
    default:
      return jobType;
  }
}

export function IngestBar({
  defaultTranslateLang,
  activeJobs,
  liveEvents,
  onSubmitProject,
}: IngestBarProps) {
  const [url, setUrl] = useState('');
  const [category, setCategory] = useState('gaming');
  const [layout, setLayout] = useState<LayoutMode>('auto');
  const [translateId, setTranslateId] = useState(
    () => defaultTranslateLang.trim().toLowerCase() === 'id',
  );
  const [autoRenderEnabled, setAutoRenderEnabled] = useState(false);
  const [autoRenderTopN, setAutoRenderTopN] = useState(3);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (defaultTranslateLang.trim().toLowerCase() === 'id') {
      setTranslateId(true);
    }
  }, [defaultTranslateLang]);

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    const trimmed = url.trim();
    if (!trimmed || submitting) return;
    setSubmitting(true);
    try {
      await onSubmitProject({
        url: trimmed,
        category,
        default_layout: layout,
        translate_lang: translateId ? 'id' : null,
        auto_render_top_n: autoRenderEnabled ? autoRenderTopN : 0,
      });
      setUrl('');
    } finally {
      setSubmitting(false);
    }
  }

  // Merge active DB jobs with live SSE progress events and keep only latest attempt per key
  const trackedJobs = mergeJobsWithLiveEvents(activeJobs, liveEvents);
  const latestJobs = pickLatestJobsByKey(trackedJobs);

  const runningOrQueued = latestJobs.filter(
    (j) => j.status === 'queued' || j.status === 'running',
  );
  const latestFailed = pickLatestFailedJob(trackedJobs);

  return (
    <section className="rounded-2xl border border-zinc-800/90 bg-zinc-900/80 p-4 shadow-xl shadow-black/30 backdrop-blur">
      <form onSubmit={handleSubmit} className="space-y-3">
        <div className="flex flex-col gap-3 lg:flex-row lg:items-center">
          <div className="relative flex-1">
            <input
              type="url"
              required
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder="Tempel link video/VOD: YouTube, Twitch, Kick, TikTok, Instagram, atau X..."
              aria-label="URL Video Sumber"
              className="w-full rounded-xl border border-zinc-700/80 bg-zinc-950/90 px-4 py-3 text-sm text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-amber-500 focus:ring-2 focus:ring-amber-500/20"
            />
          </div>

          <button
            type="submit"
            disabled={submitting || !url.trim()}
            className="inline-flex shrink-0 items-center justify-center gap-2 rounded-xl bg-amber-500 px-5 py-3 text-sm font-semibold text-zinc-950 shadow-lg shadow-amber-500/20 transition hover:bg-amber-400 disabled:cursor-not-allowed disabled:opacity-50"
          >
            {submitting ? (
              <>
                <Loader2 className="h-4 w-4 animate-spin" />
                Memproses...
              </>
            ) : (
              <>
                <Play className="h-4 w-4 fill-current" />
                Analisis & Cari Momen
              </>
            )}
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-3 text-xs">
          <label className="flex items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/70 px-3 py-1.5 text-zinc-300">
            <span className="text-zinc-500">Kategori:</span>
            <select
              value={category}
              onChange={(e) => setCategory(e.target.value)}
              aria-label="Kategori Konten"
              className="bg-transparent font-medium text-zinc-100 outline-none"
            >
              {CATEGORIES.map((c) => (
                <option key={c.value} value={c.value} className="bg-zinc-900">
                  {c.label}
                </option>
              ))}
            </select>
          </label>

          <label className="flex items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/70 px-3 py-1.5 text-zinc-300">
            <span className="text-zinc-500">Layout Default:</span>
            <select
              value={layout}
              onChange={(e) => setLayout(e.target.value as LayoutMode)}
              aria-label="Layout Default"
              className="bg-transparent font-medium text-zinc-100 outline-none"
            >
              {LAYOUTS.map((l) => (
                <option key={l.value} value={l.value} className="bg-zinc-900">
                  {l.label}
                </option>
              ))}
            </select>
          </label>

          <button
            type="button"
            onClick={() => setTranslateId((v) => !v)}
            aria-pressed={translateId}
            className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 font-medium transition ${
              translateId
                ? 'border-emerald-500/50 bg-emerald-500/15 text-emerald-300'
                : 'border-zinc-800 bg-zinc-950/70 text-zinc-400 hover:text-zinc-200'
            }`}
          >
            <Languages className="h-3.5 w-3.5" />
            Auto-Translate Subtitle (Indonesia): {translateId ? 'ON' : 'OFF'}
          </button>

          <div className="flex items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/70 px-3 py-1.5">
            <button
              type="button"
              onClick={() => setAutoRenderEnabled((v) => !v)}
              aria-pressed={autoRenderEnabled}
              className={`inline-flex items-center gap-1.5 font-medium transition ${
                autoRenderEnabled ? 'text-amber-300' : 'text-zinc-400 hover:text-zinc-200'
              }`}
            >
              <Zap className="h-3.5 w-3.5" />
              Full Auto-Render Top N:
            </button>

            {autoRenderEnabled ? (
              <select
                value={autoRenderTopN}
                onChange={(e) => setAutoRenderTopN(Number(e.target.value))}
                aria-label="Jumlah Top Klip Auto-Render"
                className="rounded bg-zinc-900 px-1.5 py-0.5 font-semibold text-amber-300 outline-none"
              >
                {Array.from({ length: 10 }, (_, idx) => idx + 1).map((n) => (
                  <option key={n} value={n} className="bg-zinc-900">
                    Top {n}
                  </option>
                ))}
              </select>
            ) : (
              <span className="rounded bg-zinc-800/80 px-2 py-0.5 text-[11px] text-zinc-300">
                0 (Review Kandidat Dulu)
              </span>
            )}
          </div>
        </div>
      </form>

      {(runningOrQueued.length > 0 || latestFailed !== null) && (
        <div className="mt-3 space-y-2 border-t border-zinc-800/80 pt-3">
          {runningOrQueued.map((job) => (
            <div
              key={job.id}
              className="rounded-xl border border-zinc-800 bg-zinc-950/80 px-3.5 py-2.5"
            >
              <div className="mb-1.5 flex items-center justify-between gap-2 text-xs">
                <div className="flex items-center gap-2 font-medium text-zinc-200">
                  <Sparkles className="h-3.5 w-3.5 animate-pulse text-amber-400" />
                  <span>{jobTypeLabel(job.job_type)}</span>
                  <span className="text-zinc-500">·</span>
                  <span className="text-zinc-300">{job.stage_msg || 'Menunggu worker...'}</span>
                </div>
                <span className="font-mono text-amber-300">{job.progress_pct}%</span>
              </div>
              <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
                <div
                  className="h-full rounded-full bg-gradient-to-r from-amber-500 to-emerald-400 transition-all duration-300"
                  style={{ width: `${Math.max(4, Math.min(100, job.progress_pct))}%` }}
                />
              </div>
            </div>
          ))}

          {latestFailed && (
            <div
              key={latestFailed.id}
              className="flex items-start gap-2 rounded-xl border border-rose-500/30 bg-rose-500/10 px-3.5 py-2 text-xs text-rose-200"
            >
              <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
              <div>
                <span className="font-semibold">{jobTypeLabel(latestFailed.job_type)} gagal:</span>{' '}
                <span>{latestFailed.error_msg || latestFailed.stage_msg}</span>
              </div>
            </div>
          )}
        </div>
      )}

      {runningOrQueued.length === 0 &&
        latestFailed === null &&
        latestJobs.some((j) => j.status === 'done') && (
          <div className="mt-3 flex items-center gap-2 border-t border-zinc-800/60 pt-2.5 text-xs text-emerald-400/90">
            <CheckCircle2 className="h-3.5 w-3.5" />
            <span>Semua job latar belakang selesai.</span>
          </div>
        )}
    </section>
  );
}
