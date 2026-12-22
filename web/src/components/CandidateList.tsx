import { useState } from 'react';
import {
  Brain,
  Check,
  Clock,
  Download,
  Film,
  FolderOpen,
  Loader2,
  Share2,
  Sliders,
  Smartphone,
  Sparkles,
  ThumbsDown,
  ThumbsUp,
  Trash2,
} from 'lucide-react';
import { clipDownloadUrl } from '../api';
import { saveClipToGallery, shareClip } from '../lib/androidBridge';
import { buildLatestClipMap, formatTimestamp } from '../lib/studioMath';
import type {
  CandidateRow,
  CandidateStatus,
  ChannelWeights,
  ClipRow,
  ProjectRow,
  ProjectStatus,
} from '../types';

interface CandidateListProps {
  projects: ProjectRow[];
  selectedProjectId: string | null;
  projectDetail: {
    project: ProjectRow;
    candidates: CandidateRow[];
    clips: ClipRow[];
    channel_weights: ChannelWeights;
  } | null;
  selectedCandidateId: string | null;
  loadingProject: boolean;
  onSelectProject: (projectId: string) => void;
  onDeleteProject: (projectId: string) => Promise<void>;
  onSelectCandidate: (candidateId: string) => void;
  onFeedback: (candidateId: string, action: 'approve' | 'reject') => Promise<void>;
  onQuickRender: (candidateId: string) => Promise<void>;
  isAndroid?: boolean;
  onNotify?: (type: 'success' | 'error' | 'info', message: string) => void;
}

function projectStatusBadge(status: ProjectStatus): { label: string; cls: string } {
  switch (status) {
    case 'queued':
      return { label: 'Antrean', cls: 'bg-zinc-800 text-zinc-300 border-zinc-700' };
    case 'discovering':
      return {
        label: 'Menganalisis',
        cls: 'bg-sky-500/15 text-sky-300 border-sky-500/40',
      };
    case 'awaiting_review':
      return {
        label: 'Siap Review',
        cls: 'bg-amber-500/15 text-amber-300 border-amber-500/40',
      };
    case 'rendering':
      return {
        label: 'Merender MP4',
        cls: 'bg-purple-500/15 text-purple-300 border-purple-500/40',
      };
    case 'done':
      return {
        label: 'Selesai',
        cls: 'bg-emerald-500/15 text-emerald-300 border-emerald-500/40',
      };
    case 'failed':
      return { label: 'Gagal', cls: 'bg-rose-500/15 text-rose-300 border-rose-500/40' };
  }
}

function candidateStatusBadge(status: CandidateStatus): { label: string; cls: string } {
  switch (status) {
    case 'pending':
      return { label: 'Pending', cls: 'bg-zinc-800 text-zinc-300 border-zinc-700' };
    case 'approved':
      return {
        label: 'Disetujui',
        cls: 'bg-emerald-500/15 text-emerald-300 border-emerald-500/40',
      };
    case 'rejected':
      return { label: 'Ditolak', cls: 'bg-rose-500/15 text-rose-300 border-rose-500/40' };
    case 'rendering':
      return {
        label: 'Rendering...',
        cls: 'bg-amber-500/15 text-amber-300 border-amber-500/40',
      };
    case 'rendered':
      return {
        label: 'MP4 Siap',
        cls: 'bg-emerald-500/20 text-emerald-200 border-emerald-400/50',
      };
  }
}

function formatPct(val: number): string {
  return `${Math.round(Math.max(0, Math.min(1, val)) * 100)}%`;
}

function formatDelta(val: number): string {
  const rounded = Number.isFinite(val) ? val : 0;
  const sign = rounded > 0 ? '+' : '';
  return `${sign}${rounded.toFixed(1)}s`;
}

export function CandidateList({
  projects,
  selectedProjectId,
  projectDetail,
  selectedCandidateId,
  loadingProject,
  onSelectProject,
  onDeleteProject,
  onSelectCandidate,
  onFeedback,
  onQuickRender,
  isAndroid = false,
  onNotify,
}: CandidateListProps) {
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [busyActionId, setBusyActionId] = useState<string | null>(null);

  const project = projectDetail?.project ?? null;
  const candidates = projectDetail?.candidates ?? [];
  const clips = projectDetail?.clips ?? [];
  const weights = projectDetail?.channel_weights ?? null;

  async function handleConfirmDelete(id: string) {
    setBusyActionId(`del:${id}`);
    try {
      await onDeleteProject(id);
      setConfirmDeleteId(null);
    } finally {
      setBusyActionId(null);
    }
  }

  async function handleFeedback(candidateId: string, action: 'approve' | 'reject') {
    setBusyActionId(`fb:${candidateId}:${action}`);
    try {
      await onFeedback(candidateId, action);
    } finally {
      setBusyActionId(null);
    }
  }

  async function handleRender(candidateId: string) {
    setBusyActionId(`render:${candidateId}`);
    try {
      await onQuickRender(candidateId);
    } finally {
      setBusyActionId(null);
    }
  }

  const latestClipByCandidate = buildLatestClipMap(clips);

  return (
    <aside className="flex flex-col gap-4">
      {/* Project History Switcher */}
      <div className="rounded-2xl border border-zinc-800/90 bg-zinc-900/80 p-4">
        <div className="mb-2.5 flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
            <FolderOpen className="h-3.5 w-3.5 text-amber-400" />
            <span>Riwayat Project ({projects.length})</span>
          </div>

          {project && (
            <span
              className={`rounded-full border px-2.5 py-0.5 text-[11px] font-medium ${
                projectStatusBadge(project.status).cls
              }`}
            >
              {projectStatusBadge(project.status).label}
            </span>
          )}
        </div>

        {projects.length === 0 ? (
          <p className="rounded-xl border border-dashed border-zinc-800 bg-zinc-950/60 p-3 text-xs text-zinc-500">
            Belum ada project. Tempel link video di atas untuk memulai.
          </p>
        ) : (
          <div className="space-y-2.5">
            <div className="flex items-center gap-2">
              <select
                value={selectedProjectId ?? ''}
                onChange={(e) => {
                  setConfirmDeleteId(null);
                  onSelectProject(e.target.value);
                }}
                aria-label="Pilih Project"
                className="w-full min-w-0 flex-1 rounded-xl border border-zinc-700/80 bg-zinc-950 px-3 py-2 text-xs font-medium text-zinc-100 outline-none focus:border-amber-500"
              >
                {projects.map((p) => (
                  <option key={p.id} value={p.id} className="bg-zinc-900">
                    {p.title?.trim() || p.source_url} ({p.platform})
                  </option>
                ))}
              </select>

              {selectedProjectId && confirmDeleteId !== selectedProjectId && (
                <button
                  type="button"
                  onClick={() => setConfirmDeleteId(selectedProjectId)}
                  title="Hapus Project"
                  className="inline-flex shrink-0 items-center justify-center rounded-xl border border-zinc-800 bg-zinc-950 p-2 text-zinc-400 transition hover:border-rose-500/50 hover:text-rose-400"
                >
                  <Trash2 className="h-4 w-4" />
                </button>
              )}
            </div>

            {selectedProjectId && confirmDeleteId === selectedProjectId && (
              <div className="flex items-center justify-between gap-2 rounded-xl border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs">
                <span className="text-rose-200">Hapus project &amp; semua file slice/klip?</span>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setConfirmDeleteId(null)}
                    className="rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-zinc-300 hover:bg-zinc-800"
                  >
                    Batal
                  </button>
                  <button
                    type="button"
                    disabled={busyActionId === `del:${selectedProjectId}`}
                    onClick={() => handleConfirmDelete(selectedProjectId)}
                    className="inline-flex items-center gap-1 rounded-lg bg-rose-600 px-2.5 py-1 font-semibold text-white hover:bg-rose-500 disabled:opacity-50"
                  >
                    {busyActionId === `del:${selectedProjectId}` ? (
                      <Loader2 className="h-3 w-3 animate-spin" />
                    ) : (
                      <Trash2 className="h-3 w-3" />
                    )}
                    Hapus
                  </button>
                </div>
              </div>
            )}

            {project && (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-zinc-400">
                <span className="font-medium text-zinc-200">
                  {project.channel_name || 'Channel tidak diketahui'}
                </span>
                <span>·</span>
                <span className="uppercase">{project.platform}</span>
                <span>·</span>
                <span>{project.category}</span>
                {project.duration_sec > 0 && (
                  <>
                    <span>·</span>
                    <span>Durasi {formatTimestamp(project.duration_sec, false)}</span>
                  </>
                )}
              </div>
            )}

            {project?.error_msg && (
              <p className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-2.5 py-1.5 text-xs text-rose-200">
                {project.error_msg}
              </p>
            )}
          </div>
        )}
      </div>

      {/* Channel Feedback Memory Card */}
      {weights && project && (
        <div className="rounded-2xl border border-zinc-800/90 bg-zinc-900/80 p-4">
          <div className="mb-2 flex items-center justify-between">
            <div className="flex items-center gap-2 text-xs font-semibold text-zinc-200">
              <Brain className="h-4 w-4 text-amber-400" />
              <span>Feedback Memory ("Makin Dipakai Makin Jago")</span>
            </div>
            <span className="rounded-full bg-zinc-800 px-2 py-0.5 text-[11px] font-medium text-zinc-300">
              {weights.sample_count} sampel
            </span>
          </div>

          <div className="mb-2 flex h-2 w-full overflow-hidden rounded-full bg-zinc-800">
            <div
              className="bg-amber-400 transition-all"
              style={{ width: `${Math.round(weights.w_llm * 100)}%` }}
              title={`LLM ${formatPct(weights.w_llm)}`}
            />
            <div
              className="bg-sky-400 transition-all"
              style={{ width: `${Math.round(weights.w_audio * 100)}%` }}
              title={`Audio ${formatPct(weights.w_audio)}`}
            />
            <div
              className="bg-violet-400 transition-all"
              style={{ width: `${Math.round(weights.w_chat * 100)}%` }}
              title={`Chat ${formatPct(weights.w_chat)}`}
            />
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
            <div className="flex flex-wrap items-center gap-2">
              <span className="inline-flex items-center gap-1 text-amber-300">
                <span className="h-2 w-2 rounded-full bg-amber-400" />
                LLM {formatPct(weights.w_llm)}
              </span>
              <span className="inline-flex items-center gap-1 text-sky-300">
                <span className="h-2 w-2 rounded-full bg-sky-400" />
                Audio {formatPct(weights.w_audio)}
              </span>
              <span className="inline-flex items-center gap-1 text-violet-300">
                <span className="h-2 w-2 rounded-full bg-violet-400" />
                Chat {formatPct(weights.w_chat)}
              </span>
            </div>
            <span className="text-zinc-400">
              Trim Δ: {formatDelta(weights.mean_start_delta)} / {formatDelta(weights.mean_end_delta)}
            </span>
          </div>
        </div>
      )}

      {/* Ranked Candidates List */}
      <div className="space-y-3">
        <div className="flex items-center justify-between px-1">
          <h2 className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
            <Sparkles className="h-3.5 w-3.5 text-amber-400" />
            Kandidat Klip Terbaik ({candidates.length})
          </h2>
          {loadingProject && <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-400" />}
        </div>

        {!project ? null : candidates.length === 0 ? (
          <div className="rounded-2xl border border-dashed border-zinc-800 bg-zinc-900/50 p-6 text-center text-xs text-zinc-400">
            {project.status === 'discovering' || project.status === 'queued'
              ? 'Sedang menganalisis audio, transkrip, dan momen puncak...'
              : 'Belum ada kandidat momen untuk project ini.'}
          </div>
        ) : (
          candidates.map((cand) => {
            const isSelected = cand.id === selectedCandidateId;
            const statusInfo = candidateStatusBadge(cand.status);
            const clip = latestClipByCandidate.get(cand.id);
            const duration = Math.max(0, cand.end_sec - cand.start_sec);

            return (
              <article
                key={cand.id}
                className={`rounded-2xl border p-4 transition ${
                  isSelected
                    ? 'border-amber-500/80 bg-zinc-900 shadow-lg shadow-amber-500/10'
                    : 'border-zinc-800/90 bg-zinc-900/70 hover:border-zinc-700'
                }`}
              >
                <div className="mb-2 flex items-start justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="inline-flex items-center rounded-lg bg-amber-500/20 px-2 py-0.5 text-xs font-bold text-amber-300">
                      #{cand.rank}
                    </span>
                    <span className="text-xs font-semibold text-zinc-100">
                      Skor {Math.round(cand.final_score * 100)}
                    </span>
                    <span className="inline-flex items-center gap-1 rounded-md bg-zinc-800 px-2 py-0.5 text-[11px] text-zinc-300">
                      <Clock className="h-3 w-3 text-zinc-400" />
                      {formatTimestamp(cand.start_sec)} – {formatTimestamp(cand.end_sec)} (
                      {duration.toFixed(1)}s)
                    </span>
                  </div>

                  <span
                    className={`shrink-0 rounded-full border px-2 py-0.5 text-[10px] font-semibold ${statusInfo.cls}`}
                  >
                    {statusInfo.label}
                  </span>
                </div>

                <h3 className="mb-1 line-clamp-2 text-sm font-semibold text-zinc-100">
                  {cand.social_title || cand.hook_banner || `Kandidat #${cand.rank}`}
                </h3>

                <p className="mb-2.5 text-xs leading-relaxed text-zinc-400">{cand.reason}</p>

                {/* Sub-score badges */}
                <div className="mb-3 flex flex-wrap items-center gap-1.5 text-[11px]">
                  <span className="rounded-md border border-amber-500/30 bg-amber-500/10 px-2 py-0.5 text-amber-300">
                    LLM {Math.round(cand.llm_score * 100)}
                  </span>
                  <span className="rounded-md border border-sky-500/30 bg-sky-500/10 px-2 py-0.5 text-sky-300">
                    Audio {Math.round(cand.audio_score * 100)}
                  </span>
                  <span className="rounded-md border border-violet-500/30 bg-violet-500/10 px-2 py-0.5 text-violet-300">
                    Chat {cand.chat_score !== null ? Math.round(cand.chat_score * 100) : '—'}
                  </span>
                  <span className="ml-auto rounded-md border border-zinc-700/80 bg-zinc-950 px-2 py-0.5 text-[10px] uppercase tracking-wide text-zinc-400">
                    {cand.suggested_layout}
                  </span>
                </div>

                {/* Action buttons */}
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    onClick={() => onSelectCandidate(cand.id)}
                    className={`inline-flex flex-1 items-center justify-center gap-1.5 rounded-xl px-3 py-2 text-xs font-semibold transition ${
                      isSelected
                        ? 'bg-amber-500 text-zinc-950'
                        : 'border border-zinc-700 bg-zinc-950 text-zinc-100 hover:border-amber-500/60 hover:text-amber-300'
                    }`}
                  >
                    <Sliders className="h-3.5 w-3.5" />
                    {isSelected ? 'Sedang Diedit' : 'Buka Editor Studio'}
                  </button>

                  <button
                    type="button"
                    onClick={() => handleFeedback(cand.id, 'approve')}
                    disabled={busyActionId !== null}
                    title="Approve (Suka)"
                    className={`inline-flex items-center gap-1 rounded-xl border px-2.5 py-2 text-xs font-medium transition ${
                      cand.status === 'approved'
                        ? 'border-emerald-500 bg-emerald-500/20 text-emerald-300'
                        : 'border-zinc-700 bg-zinc-950 text-zinc-300 hover:border-emerald-500/60 hover:text-emerald-300'
                    }`}
                  >
                    {busyActionId === `fb:${cand.id}:approve` ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <ThumbsUp className="h-3.5 w-3.5" />
                    )}
                    <span className="sr-only sm:not-sr-only">Approve</span>
                  </button>

                  <button
                    type="button"
                    onClick={() => handleFeedback(cand.id, 'reject')}
                    disabled={busyActionId !== null}
                    title="Reject (Kurang Cocok)"
                    className={`inline-flex items-center gap-1 rounded-xl border px-2.5 py-2 text-xs font-medium transition ${
                      cand.status === 'rejected'
                        ? 'border-rose-500 bg-rose-500/20 text-rose-300'
                        : 'border-zinc-700 bg-zinc-950 text-zinc-300 hover:border-rose-500/60 hover:text-rose-300'
                    }`}
                  >
                    {busyActionId === `fb:${cand.id}:reject` ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <ThumbsDown className="h-3.5 w-3.5" />
                    )}
                    <span className="sr-only sm:not-sr-only">Reject</span>
                  </button>

                  <button
                    type="button"
                    onClick={() => handleRender(cand.id)}
                    disabled={busyActionId !== null || cand.status === 'rendering'}
                    title="Quick Render MP4 9:16"
                    className="inline-flex items-center gap-1 rounded-xl border border-emerald-500/40 bg-emerald-500/15 px-3 py-2 text-xs font-semibold text-emerald-300 transition hover:bg-emerald-500/25 disabled:opacity-50"
                  >
                    {cand.status === 'rendering' || busyActionId === `render:${cand.id}` ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : cand.status === 'rendered' ? (
                      <Check className="h-3.5 w-3.5" />
                    ) : (
                      <Film className="h-3.5 w-3.5" />
                    )}
                    Render MP4
                  </button>

                  {clip && !isAndroid && (
                    <a
                      href={clipDownloadUrl(clip.id, true)}
                      className="inline-flex min-h-[40px] items-center gap-1 rounded-xl bg-emerald-500 px-2.5 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-emerald-400"
                      title="Unduh MP4 Hasil Render"
                    >
                      <Download className="h-3.5 w-3.5" />
                      Unduh
                    </a>
                  )}
                  {clip && isAndroid && (
                    <>
                      <button
                        type="button"
                        onClick={async () => {
                          const res = await saveClipToGallery(
                            clip.id,
                            `autoclip_${clip.id.slice(0, 8)}.mp4`,
                          );
                          if (res.ok) {
                            onNotify?.('success', res.message || 'Klip tersimpan ke Galeri!');
                          } else {
                            onNotify?.('error', res.error || 'Gagal menyimpan ke Galeri.');
                          }
                        }}
                        className="inline-flex min-h-[40px] items-center gap-1 rounded-xl bg-emerald-500 px-2.5 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-emerald-400"
                        title="Simpan MP4 ke Galeri HP"
                      >
                        <Smartphone className="h-3.5 w-3.5" />
                        Galeri
                      </button>
                      <button
                        type="button"
                        onClick={async () => {
                          const caption = [
                            cand.social_title,
                            cand.social_caption,
                            cand.hashtags.join(' '),
                          ]
                            .filter(Boolean)
                            .join('\n');
                          const res = await shareClip(clip.id, caption);
                          if (!res.ok) {
                            onNotify?.('error', res.error || 'Gagal membuka menu Bagikan.');
                          }
                        }}
                        className="inline-flex min-h-[40px] items-center gap-1 rounded-xl border border-amber-500/40 bg-amber-500/15 px-2.5 py-2 text-xs font-semibold text-amber-200 transition hover:bg-amber-500/25"
                        title="Bagikan ke TikTok / Reels / Shorts"
                      >
                        <Share2 className="h-3.5 w-3.5" />
                        Bagikan
                      </button>
                    </>
                  )}
                </div>
              </article>
            );
          })
        )}
      </div>
    </aside>
  );
}
