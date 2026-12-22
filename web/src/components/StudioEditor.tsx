import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react';
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ClipboardCopy,
  Crosshair,
  Download,
  Film,
  Loader2,
  Lock,
  Monitor,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Scissors,
  Share2,
  Smartphone,
  Sparkles,
  Subtitles,
  Trash2,
  UploadCloud,
  Volume2,
  VolumeX,
  Wand2,
} from 'lucide-react';
import { candidateStreamUrl, clipDownloadUrl, getTikTokUpload } from '../api';
import {
  DEFAULT_FACECAM_RECT,
  addCue,
  applyRectDrag,
  applyRectResize,
  clampNormalizedRect,
  composeTikTokCaption,
  computeCoverObjectPositionPercent,
  computeVerticalGuideStyleAtCenter,
  deleteCue,
  findActiveCueAndWord,
  formatTimestamp,
  isCueInsideTrim,
  isQueuedBackgroundPrewarm,
  mergeJobsWithLiveEvents,
  pickLatestClipForCandidate,
  pickLatestFailedJob,
  pickLatestJobsByKey,
  pickLatestUploadForCandidate,
  rectToPercentStyle,
  resolveLiveFramingAtTime,
  sliceTimeFromVod,
  updateCueText,
  updateCueTiming,
  vodTimeFromSlice,
  type LiveFramingState,
  type ResizeCorner,
} from '../lib/studioMath';
import { TikTokUploadModal } from './TikTokUploadModal';
import { saveClipToGallery, shareClip } from '../lib/androidBridge';
import type {
  CandidateRow,
  ClipRow,
  JobRow,
  LayoutMode,
  NormalizedRect,
  ProgressEvent,
  SocialAccountPublic,
  SocialUploadRow,
  SubtitleCue,
  TikTokPublishPayload,
  UpdateCandidatePayload,
} from '../types';

interface StudioEditorProps {
  candidate: CandidateRow | null;
  clips: ClipRow[];
  candidateJobs: JobRow[];
  candidateUploads: SocialUploadRow[];
  tiktokAccounts: SocialAccountPublic[];
  tiktokConfigured: boolean;
  connectingTikTok: boolean;
  liveEvents: Record<string, ProgressEvent>;
  onPrepare: (
    candidateId: string,
    forceRegenerateCues: boolean,
    preferWhisper?: boolean,
  ) => Promise<void>;
  onSave: (candidateId: string, patch: UpdateCandidatePayload) => Promise<CandidateRow>;
  onRender: (candidateId: string) => Promise<void>;
  onPublishTikTok: (candidateId: string, payload: TikTokPublishPayload) => Promise<void>;
  onUploadUpdated: (upload: SocialUploadRow) => void;
  onConnectTikTok: () => Promise<void>;
  isAndroid?: boolean;
  onNotify: (type: 'success' | 'error' | 'info', message: string) => void;
}

type PreviewViewMode = 'vertical_916' | 'source_169';

interface DragSession {
  kind: 'drag' | 'resize';
  corner?: ResizeCorner;
  startX: number;
  startY: number;
  startRect: NormalizedRect;
  containerW: number;
  containerH: number;
}

const STUDIO_LAYOUT_OPTIONS: { value: LayoutMode; label: string }[] = [
  { value: 'auto', label: 'Auto (Pintar)' },
  { value: 'face', label: 'Face Tracking' },
  { value: 'split', label: 'Split-Screen (PiP / Podcast)' },
  { value: 'blur', label: 'Blur Fit (Full Layar)' },
];

function parseHashtags(raw: string): string[] {
  return raw
    .split(/[\s,]+/)
    .map((s) => s.trim())
    .filter(Boolean)
    .map((tag) => (tag.startsWith('#') ? tag : `#${tag}`));
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 MB';
  const mb = bytes / (1024 * 1024);
  return `${mb.toFixed(1)} MB`;
}

interface NumericDraftInputProps {
  value: number;
  min?: number;
  max?: number;
  step?: number;
  ariaLabel: string;
  className: string;
  onCommit: (next: number) => void;
}

function NumericDraftInput({
  value,
  min = 0,
  max = Number.POSITIVE_INFINITY,
  step = 0.1,
  ariaLabel,
  className,
  onCommit,
}: NumericDraftInputProps) {
  const [focused, setFocused] = useState(false);
  const [draft, setDraft] = useState(() => value.toFixed(2));

  useEffect(() => {
    if (!focused) {
      setDraft(Number(value.toFixed(2)).toString());
    }
  }, [value, focused]);

  function commitValue(raw: string) {
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) {
      setDraft(Number(value.toFixed(2)).toString());
      return;
    }
    const clamped = Math.min(max, Math.max(min, parsed));
    onCommit(clamped);
    setDraft(Number(clamped.toFixed(2)).toString());
  }

  return (
    <input
      type="number"
      min={min}
      max={Number.isFinite(max) ? max : undefined}
      step={step}
      value={focused ? draft : Number(value.toFixed(2))}
      aria-label={ariaLabel}
      className={className}
      onFocus={() => {
        setFocused(true);
        setDraft(Number(value.toFixed(2)).toString());
      }}
      onChange={(e) => {
        const raw = e.target.value;
        setDraft(raw);
        const parsed = Number(raw);
        if (raw.trim() !== '' && Number.isFinite(parsed) && parsed >= min && parsed <= max) {
          onCommit(parsed);
        }
      }}
      onBlur={() => {
        setFocused(false);
        commitValue(draft);
      }}
      onKeyDown={(e) => {
        if (e.key === 'Enter') {
          e.currentTarget.blur();
        }
      }}
    />
  );
}

export function StudioEditor({
  candidate,
  clips,
  candidateJobs,
  candidateUploads,
  tiktokAccounts,
  tiktokConfigured,
  connectingTikTok,
  liveEvents,
  onPrepare,
  onSave,
  onRender,
  onPublishTikTok,
  onUploadUpdated,
  onConnectTikTok,
  isAndroid = false,
  onNotify,
}: StudioEditorProps) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const blurCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const facecamCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const dualUpperCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const dualLowerCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const overlayRef = useRef<HTMLDivElement | null>(null);
  const dragSessionRef = useRef<DragSession | null>(null);
  const autoPreparedIdsRef = useRef<Set<string>>(new Set());
  const playingWithinTrimRef = useRef(true);
  const relStartRef = useRef(0);
  const relEndRef = useRef(30);
  const viewModeRef = useRef<PreviewViewMode>('vertical_916');
  const liveFramingRef = useRef<LiveFramingState>({
    kind: 'face',
    centerXNorm: 0.5,
    badgeLabel: 'Auto',
  });

  const [activeCandId, setActiveCandId] = useState<string | null>(null);
  const [startSec, setStartSec] = useState(0);
  const [endSec, setEndSec] = useState(30);
  const [hookBanner, setHookBanner] = useState('');
  const [socialTitle, setSocialTitle] = useState('');
  const [socialCaption, setSocialCaption] = useState('');
  const [hashtagsRaw, setHashtagsRaw] = useState('');
  const [layout, setLayout] = useState<LayoutMode>('auto');
  const [facecamRect, setFacecamRect] = useState<NormalizedRect | null>(null);
  const [clearFacecamRequested, setClearFacecamRequested] = useState(false);
  const [cues, setCues] = useState<SubtitleCue[]>([]);

  const [trimDirty, setTrimDirty] = useState(false);
  const [metaDirty, setMetaDirty] = useState(false);
  const [layoutDirty, setLayoutDirty] = useState(false);
  const [facecamDirty, setFacecamDirty] = useState(false);
  const [cuesDirty, setCuesDirty] = useState(false);

  const [videoDuration, setVideoDuration] = useState(0);
  const [videoDims, setVideoDims] = useState<{ w: number; h: number }>({ w: 1920, h: 1080 });
  const [videoAspect, setVideoAspect] = useState('16 / 9');
  const [currentSliceTime, setCurrentSliceTime] = useState(0);
  const [isPlaying, setIsPlaying] = useState(false);
  const [isMuted, setIsMuted] = useState(false);
  const [viewMode, setViewMode] = useState<PreviewViewMode>('vertical_916');
  const [showFacecamOverride, setShowFacecamOverride] = useState(false);

  const [saving, setSaving] = useState(false);
  const [preparingCandidateId, setPreparingCandidateId] = useState<string | null>(null);
  const [prepareReqErrors, setPrepareReqErrors] = useState<Record<string, string>>({});
  const [rendering, setRendering] = useState(false);
  const [copiedSocial, setCopiedSocial] = useState(false);
  const [tiktokModalOpen, setTiktokModalOpen] = useState(false);
  const [publishingTikTok, setPublishingTikTok] = useState(false);

  // Sync draft state when candidate switches or refreshes from server
  useEffect(() => {
    if (!candidate) {
      setActiveCandId(null);
      return;
    }

    const switchedCandidate = candidate.id !== activeCandId;
    if (switchedCandidate) {
      setActiveCandId(candidate.id);
      setStartSec(candidate.start_sec);
      setEndSec(candidate.end_sec);
      setHookBanner(candidate.hook_banner);
      setSocialTitle(candidate.social_title);
      setSocialCaption(candidate.social_caption);
      setHashtagsRaw(candidate.hashtags.join(' '));
      setLayout(candidate.suggested_layout);
      setFacecamRect(candidate.facecam_rect);
      setClearFacecamRequested(false);
      setCues(candidate.subtitle_cues ?? []);
      setTrimDirty(false);
      setMetaDirty(false);
      setLayoutDirty(false);
      setFacecamDirty(false);
      setCuesDirty(false);
      setVideoDuration(0);
      setVideoDims({ w: 1920, h: 1080 });
      setVideoAspect('16 / 9');
      setCurrentSliceTime(
        sliceTimeFromVod(candidate.start_sec, candidate.actual_slice_start_sec),
      );
      setIsPlaying(false);
      setViewMode('vertical_916');
      setShowFacecamOverride(candidate.suggested_layout === 'split');
      return;
    }

    // Same candidate refreshed (e.g., prepare finished via SSE)
    if (!trimDirty) {
      setStartSec(candidate.start_sec);
      setEndSec(candidate.end_sec);
    }
    if (!metaDirty) {
      setHookBanner(candidate.hook_banner);
      setSocialTitle(candidate.social_title);
      setSocialCaption(candidate.social_caption);
      setHashtagsRaw(candidate.hashtags.join(' '));
    }
    if (!layoutDirty) {
      setLayout(candidate.suggested_layout);
    }
    if (!facecamDirty) {
      setFacecamRect(candidate.facecam_rect);
      setClearFacecamRequested(false);
    }
    if (!cuesDirty) {
      setCues(candidate.subtitle_cues ?? []);
    }
  }, [
    candidate,
    activeCandId,
    trimDirty,
    metaDirty,
    layoutDirty,
    facecamDirty,
    cuesDirty,
  ]);

  const hasUnsavedChanges =
    trimDirty || metaDirty || layoutDirty || facecamDirty || cuesDirty;

  // Live jobs targeting this candidate (keeping only latest attempt per job_type + candidate_id)
  const trackedCandidateJobs = useMemo(
    () => mergeJobsWithLiveEvents(candidateJobs, liveEvents),
    [candidateJobs, liveEvents],
  );

  const activeCandidateJob = useMemo(() => {
    const latest = pickLatestJobsByKey(trackedCandidateJobs);
    return (
      latest.find((j) => j.status === 'running' || j.status === 'queued') ?? null
    );
  }, [trackedCandidateJobs]);

  const latestFailedJob = useMemo(
    () => pickLatestFailedJob(trackedCandidateJobs),
    [trackedCandidateJobs],
  );

  const videoKey = candidate
    ? `${candidate.id}:${candidate.slice_video_path ?? ''}:${candidate.actual_slice_start_sec ?? ''}`
    : 'none';

  useEffect(() => {
    setIsPlaying(false);
    setVideoDuration(0);
    setCurrentSliceTime(
      candidate ? sliceTimeFromVod(candidate.start_sec, candidate.actual_slice_start_sec) : 0,
    );
  }, [videoKey]);

  const latestClip = useMemo(() => {
    if (!candidate) return null;
    return pickLatestClipForCandidate(clips, candidate.id);
  }, [candidate, clips]);

  const latestUpload = useMemo(() => {
    if (!candidate) return null;
    return pickLatestUploadForCandidate(candidateUploads, candidate.id);
  }, [candidate, candidateUploads]);

  const isActiveUpload =
    latestUpload !== null &&
    (latestUpload.status === 'queued_render' ||
      latestUpload.status === 'initializing' ||
      latestUpload.status === 'uploading' ||
      latestUpload.status === 'processing');

  useEffect(() => {
    if (!isActiveUpload || !latestUpload) return;
    let cancelled = false;
    const uploadId = latestUpload.id;
    const timer = window.setInterval(() => {
      void getTikTokUpload(uploadId)
        .then((row) => {
          if (cancelled) return;
          onUploadUpdated(row);
          if (row.status === 'inbox_ready') {
            onNotify(
              'success',
              'Video terkirim ke Inbox TikTok! Buka aplikasi TikTok di HP untuk tempel caption & posting.',
            );
          } else if (row.status === 'published') {
            onNotify('success', 'Video berhasil tayang di TikTok!');
          } else if (row.status === 'failed') {
            onNotify('error', row.error_msg || 'Upload ke TikTok gagal.');
          }
        })
        .catch(() => {
          // Retry on next tick
        });
    }, 1500);

    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [isActiveUpload, latestUpload?.id, onUploadUpdated, onNotify]);

  const isQueuedPrewarmOnly = isQueuedBackgroundPrewarm(activeCandidateJob);
  const isPreparingSlice =
    (candidate !== null && preparingCandidateId === candidate.id) ||
    (activeCandidateJob?.job_type === 'prepare' &&
      (activeCandidateJob.status === 'queued' ||
        activeCandidateJob.status === 'running'));
  const prepareReqError = candidate ? prepareReqErrors[candidate.id] ?? null : null;

  // Automatically trigger slice + subtitle + YuNet framing preparation (or backfill YuNet framing
  // on legacy already-sliced candidates) as soon as the user selects a candidate.
  useEffect(() => {
    if (!candidate) return;
    const targetId = candidate.id;
    const hasSlice = Boolean(candidate.slice_video_path);
    const hasFraming = Boolean(candidate.framing_analysis);
    if (hasSlice && hasFraming) {
      autoPreparedIdsRef.current.delete(`${targetId}:full`);
      autoPreparedIdsRef.current.delete(`${targetId}:framing`);
      setPrepareReqErrors((prev) => {
        if (!(targetId in prev)) return prev;
        const next = { ...prev };
        delete next[targetId];
        return next;
      });
      return;
    }
    const reqKey = `${targetId}:${hasSlice ? 'framing' : 'full'}`;
    if (preparingCandidateId === targetId) return;
    if (isPreparingSlice && !isQueuedPrewarmOnly) return;
    if (latestFailedJob?.job_type === 'prepare' || prepareReqError) return;
    if (autoPreparedIdsRef.current.has(reqKey)) return;

    autoPreparedIdsRef.current.add(reqKey);
    setPreparingCandidateId(targetId);
    void onPrepare(targetId, false, false)
      .catch((err) => {
        const msg = err instanceof Error ? err.message : 'Gagal menghubungi server untuk menyiapkan preview.';
        setPrepareReqErrors((prev) => ({ ...prev, [targetId]: msg }));
      })
      .finally(() => {
        setPreparingCandidateId((prev) => (prev === targetId ? null : prev));
      });
  }, [
    candidate,
    isPreparingSlice,
    isQueuedPrewarmOnly,
    latestFailedJob,
    onPrepare,
    prepareReqError,
    preparingCandidateId,
  ]);

  const sliceOrigin = candidate?.actual_slice_start_sec ?? 0;
  const relStart = candidate ? sliceTimeFromVod(startSec, sliceOrigin) : 0;
  const relEnd = candidate ? sliceTimeFromVod(endSec, sliceOrigin) : 30;
  const detectedPipRect = candidate?.framing_analysis?.detected_pip_facecam ?? null;
  const activeFacecamRect = clampNormalizedRect(
    facecamRect ?? detectedPipRect ?? DEFAULT_FACECAM_RECT,
  );

  const liveFraming = useMemo(
    () =>
      resolveLiveFramingAtTime(
        layout,
        facecamRect,
        candidate?.framing_analysis,
        currentSliceTime,
        videoDims.w,
        videoDims.h,
      ),
    [layout, facecamRect, candidate?.framing_analysis, currentSliceTime, videoDims.w, videoDims.h],
  );

  relStartRef.current = relStart;
  relEndRef.current = relEnd;
  viewModeRef.current = viewMode;
  liveFramingRef.current = liveFraming;

  const drawRectCoverToCanvas = useCallback(
    (v: HTMLVideoElement, canvas: HTMLCanvasElement | null, rect: NormalizedRect) => {
      const ctx = canvas?.getContext('2d');
      if (!canvas || !ctx) return;
      const cw = canvas.width;
      const ch = canvas.height;
      const rx = rect.x * v.videoWidth;
      const ry = rect.y * v.videoHeight;
      const rw = Math.max(2, rect.w * v.videoWidth);
      const rh = Math.max(2, rect.h * v.videoHeight);
      const srcRatio = rw / rh;
      const dstRatio = cw / ch;
      let sx = rx;
      let sy = ry;
      let sw = rw;
      let sh = rh;
      if (srcRatio > dstRatio) {
        sw = rh * dstRatio;
        sx = rx + (rw - sw) / 2;
      } else {
        sh = rw / dstRatio;
        sy = ry + (rh - sh) / 2;
      }
      ctx.clearRect(0, 0, cw, ch);
      ctx.drawImage(v, sx, sy, sw, sh, 0, 0, cw, ch);
    },
    [],
  );

  const drawPreviewCanvases = useCallback(() => {
    const v = videoRef.current;
    if (!v || v.readyState < 2 || v.videoWidth <= 0 || v.videoHeight <= 0) {
      return;
    }
    if (viewModeRef.current !== 'vertical_916') {
      return;
    }

    const state = liveFramingRef.current;
    if (state.kind === 'blur') {
      const canvas = blurCanvasRef.current;
      const ctx = canvas?.getContext('2d');
      if (canvas && ctx) {
        const cw = canvas.width;
        const ch = canvas.height;
        const srcRatio = v.videoWidth / v.videoHeight;
        const dstRatio = cw / ch;
        let sx = 0;
        let sy = 0;
        let sw = v.videoWidth;
        let sh = v.videoHeight;
        if (srcRatio > dstRatio) {
          sw = v.videoHeight * dstRatio;
          sx = (v.videoWidth - sw) / 2;
        } else {
          sh = v.videoWidth / dstRatio;
          sy = (v.videoHeight - sh) / 2;
        }
        ctx.drawImage(v, sx, sy, sw, sh, 0, 0, cw, ch);
      }
    } else if (state.kind === 'split_pip') {
      drawRectCoverToCanvas(v, facecamCanvasRef.current, state.facecam);
    } else if (state.kind === 'split_dual') {
      drawRectCoverToCanvas(v, dualUpperCanvasRef.current, state.upper);
      drawRectCoverToCanvas(v, dualLowerCanvasRef.current, state.lower);
    }
  }, [drawRectCoverToCanvas]);

  // Re-paint live 9:16 preview canvases when switching viewMode, layout, facecam rect, or active shot
  useEffect(() => {
    drawPreviewCanvases();
  }, [drawPreviewCanvases, viewMode, liveFraming]);

  // 60 FPS frame-accurate playhead & karaoke sync loop + Start/End Trim playback guard
  useEffect(() => {
    if (!isPlaying) return;
    let rafId = 0;

    const tick = () => {
      const v = videoRef.current;
      if (!v) return;
      const t = v.currentTime;
      if (playingWithinTrimRef.current && t >= relEndRef.current) {
        v.pause();
        v.currentTime = relEndRef.current;
        setCurrentSliceTime(relEndRef.current);
        drawPreviewCanvases();
        setIsPlaying(false);
        return;
      }
      setCurrentSliceTime(t);
      drawPreviewCanvases();
      if (!v.paused && !v.ended) {
        rafId = window.requestAnimationFrame(tick);
      }
    };

    rafId = window.requestAnimationFrame(tick);
    return () => {
      window.cancelAnimationFrame(rafId);
    };
  }, [isPlaying, drawPreviewCanvases]);

  if (!candidate) {
    return (
      <section className="flex min-h-[480px] flex-col items-center justify-center rounded-2xl border border-dashed border-zinc-800 bg-zinc-900/40 p-8 text-center">
        <Scissors className="mb-3 h-10 w-10 text-zinc-600" />
        <h2 className="text-base font-semibold text-zinc-200">Studio Editor Siap</h2>
        <p className="mt-1 max-w-md text-xs text-zinc-400">
          Pilih salah satu kandidat momen di sebelah kiri untuk memotong trim, menggeser kotak
          Facecam Split-Screen, mengedit subtitle karaoke, dan merender MP4 9:16.
        </p>
      </section>
    );
  }

  const clipDuration = Math.max(0, endSec - startSec);
  const maxSliceSec =
    videoDuration > 0 ? Math.max(videoDuration, relEnd) : Math.max(relEnd + 5, 10);
  const endTrimMax = videoDuration > 0 ? videoDuration : maxSliceSec;

  const showFacecamBox =
    viewMode === 'source_169' &&
    (showFacecamOverride || liveFraming.kind === 'split_pip');
  const verticalGuideStyle =
    viewMode === 'source_169' && liveFraming.kind === 'face'
      ? computeVerticalGuideStyleAtCenter(videoDims.w, videoDims.h, liveFraming.centerXNorm)
      : viewMode === 'source_169' && liveFraming.kind === 'blur'
        ? null
        : viewMode === 'source_169' && liveFraming.kind !== 'split_dual' && liveFraming.kind !== 'split_pip'
          ? computeVerticalGuideStyleAtCenter(videoDims.w, videoDims.h, 0.5)
          : null;
  const videoObjectPositionStyle =
    viewMode !== 'vertical_916'
      ? undefined
      : liveFraming.kind === 'face'
        ? {
            objectPosition: `${computeCoverObjectPositionPercent(
              liveFraming.centerXNorm,
              videoDims.w,
              videoDims.h,
              9 / 16,
            ).toFixed(2)}% 50%`,
          }
        : liveFraming.kind === 'split_pip'
          ? {
              objectPosition: `${computeCoverObjectPositionPercent(
                liveFraming.contentCenterXNorm,
                videoDims.w,
                videoDims.h,
                1080 / 1280,
              ).toFixed(2)}% 50%`,
            }
          : undefined;

  const activeKaraoke = findActiveCueAndWord(cues, currentSliceTime);
  const activeCue = activeKaraoke?.cue ?? null;

  function seekVideoToSlice(sec: number) {
    const v = videoRef.current;
    if (!v) return;
    const safeSec = Math.max(0, sec);
    v.currentTime = safeSec;
    playingWithinTrimRef.current =
      safeSec >= relStartRef.current - 0.15 && safeSec < relEndRef.current - 0.05;
    setCurrentSliceTime(safeSec);
    drawPreviewCanvases();
  }

  function togglePlayPause() {
    const v = videoRef.current;
    if (!v) return;
    if (v.paused || v.ended) {
      if (v.currentTime >= relEndRef.current - 0.05 || v.currentTime < 0) {
        v.currentTime = relStartRef.current;
        setCurrentSliceTime(relStartRef.current);
      }
      playingWithinTrimRef.current =
        v.currentTime >= relStartRef.current - 0.15 &&
        v.currentTime < relEndRef.current - 0.05;
      void v.play().catch(() => {});
    } else {
      v.pause();
    }
  }

  function toggleMute() {
    const v = videoRef.current;
    if (!v) return;
    v.muted = !v.muted;
    setIsMuted(v.muted);
  }

  function handleSliceStartChange(nextRelStart: number) {
    const safeRel = Math.max(
      0,
      Math.min(nextRelStart, Math.min(endTrimMax, relEnd) - 0.5),
    );
    setStartSec(vodTimeFromSlice(safeRel, sliceOrigin));
    setTrimDirty(true);
  }

  function handleSliceEndChange(nextRelEnd: number) {
    const safeRel = Math.max(relStart + 0.5, Math.min(nextRelEnd, endTrimMax));
    setEndSec(vodTimeFromSlice(safeRel, sliceOrigin));
    setTrimDirty(true);
  }

  function startPointerInteraction(
    e: ReactPointerEvent<HTMLElement>,
    kind: 'drag' | 'resize',
    corner?: ResizeCorner,
  ) {
    e.preventDefault();
    e.stopPropagation();
    const overlay = overlayRef.current;
    if (!overlay) return;
    const bounds = overlay.getBoundingClientRect();
    if (bounds.width <= 0 || bounds.height <= 0) return;

    e.currentTarget.setPointerCapture(e.pointerId);
    dragSessionRef.current = {
      kind,
      corner,
      startX: e.clientX,
      startY: e.clientY,
      startRect: activeFacecamRect,
      containerW: bounds.width,
      containerH: bounds.height,
    };
  }

  function handlePointerMove(e: ReactPointerEvent<HTMLElement>) {
    const session = dragSessionRef.current;
    if (!session) return;
    const dxNorm = (e.clientX - session.startX) / session.containerW;
    const dyNorm = (e.clientY - session.startY) / session.containerH;

    const updated =
      session.kind === 'drag'
        ? applyRectDrag(session.startRect, dxNorm, dyNorm)
        : applyRectResize(
            session.startRect,
            session.corner ?? 'se',
            dxNorm,
            dyNorm,
          );
    setFacecamRect(updated);
    setClearFacecamRequested(false);
    setFacecamDirty(true);
  }

  function endPointerInteraction() {
    dragSessionRef.current = null;
  }

  async function buildSavePayload(): Promise<UpdateCandidatePayload> {
    const patch: UpdateCandidatePayload = {
      start_sec: startSec,
      end_sec: endSec,
      hook_banner: hookBanner,
      social_title: socialTitle,
      social_caption: socialCaption,
      hashtags: parseHashtags(hashtagsRaw),
      suggested_layout: layout,
    };

    if (clearFacecamRequested) {
      patch.clear_facecam_rect = true;
    } else if (facecamRect) {
      patch.facecam_rect = clampNormalizedRect(facecamRect);
    }

    if (cuesDirty) {
      patch.subtitle_cues = cues;
    }

    return patch;
  }

  async function handleSaveClick(): Promise<boolean> {
    if (!candidate || saving) return false;
    setSaving(true);
    try {
      const patch = await buildSavePayload();
      const updated = await onSave(candidate.id, patch);
      setStartSec(updated.start_sec);
      setEndSec(updated.end_sec);
      setHookBanner(updated.hook_banner);
      setSocialTitle(updated.social_title);
      setSocialCaption(updated.social_caption);
      setHashtagsRaw(updated.hashtags.join(' '));
      setLayout(updated.suggested_layout);
      setFacecamRect(updated.facecam_rect);
      setClearFacecamRequested(false);
      setCues(updated.subtitle_cues ?? []);
      setTrimDirty(false);
      setMetaDirty(false);
      setLayoutDirty(false);
      setFacecamDirty(false);
      setCuesDirty(false);
      return true;
    } catch {
      return false;
    } finally {
      setSaving(false);
    }
  }

  async function handleRenderClick() {
    if (!candidate || rendering) return;
    setRendering(true);
    try {
      if (hasUnsavedChanges) {
        const savedOk = await handleSaveClick();
        if (!savedOk) return;
      }
      await onRender(candidate.id);
    } finally {
      setRendering(false);
    }
  }

  async function handlePrepareClick(
    forceRegenerateCues: boolean,
    preferWhisper: boolean = false,
  ) {
    if (!candidate || preparingCandidateId === candidate.id) return;
    const targetId = candidate.id;
    setPreparingCandidateId(targetId);
    setPrepareReqErrors((prev) => {
      if (!(targetId in prev)) return prev;
      const next = { ...prev };
      delete next[targetId];
      return next;
    });
    try {
      if (forceRegenerateCues || preferWhisper) {
        setCuesDirty(false);
      }
      await onPrepare(targetId, forceRegenerateCues, preferWhisper);
    } catch (err) {
      const msg =
        err instanceof Error
          ? err.message
          : 'Gagal menghubungi server untuk menyiapkan preview.';
      setPrepareReqErrors((prev) => ({ ...prev, [targetId]: msg }));
    } finally {
      setPreparingCandidateId((prev) => (prev === targetId ? null : prev));
    }
  }

  async function handleCopySocialAll() {
    const tags = parseHashtags(hashtagsRaw).join(' ');
    const text = [socialTitle.trim(), socialCaption.trim(), tags]
      .filter(Boolean)
      .join('\n\n');

    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
    }

    setCopiedSocial(true);
    onNotify('success', 'Judul, caption, dan hashtag disalin ke clipboard!');
    setTimeout(() => setCopiedSocial(false), 2000);
  }

  const layoutOptions =
    candidate.suggested_layout === 'passthrough_vertical' &&
    !STUDIO_LAYOUT_OPTIONS.some((o) => o.value === 'passthrough_vertical')
      ? [
          ...STUDIO_LAYOUT_OPTIONS,
          { value: 'passthrough_vertical' as LayoutMode, label: 'Passthrough 9:16' },
        ]
      : STUDIO_LAYOUT_OPTIONS;

  const isRenderingClip =
    rendering ||
    candidate.status === 'rendering' ||
    (activeCandidateJob?.job_type === 'render' &&
      (activeCandidateJob.status === 'queued' ||
        activeCandidateJob.status === 'running'));

  return (
    <section className="space-y-4 rounded-2xl border border-zinc-800/90 bg-zinc-900/80 p-4 sm:p-5">
      {/* Studio Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 pb-3.5">
        <div>
          <div className="flex flex-wrap items-center gap-2">
            <span className="rounded-lg bg-amber-500/20 px-2 py-0.5 text-xs font-bold text-amber-300">
              Studio Klip #{candidate.rank}
            </span>
            <span className="text-xs text-zinc-400">
              VOD {formatTimestamp(startSec)} – {formatTimestamp(endSec)} (
              <strong className="text-zinc-200">{clipDuration.toFixed(1)}s</strong>)
            </span>
            {hasUnsavedChanges && (
              <span className="rounded-full border border-amber-500/40 bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-300">
                Belum disimpan
              </span>
            )}
          </div>
          <p className="mt-1 text-xs text-zinc-400">{candidate.reason}</p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={saving || !hasUnsavedChanges}
            onClick={handleSaveClick}
            className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-700 bg-zinc-950 px-3.5 py-2 text-xs font-semibold text-zinc-100 transition hover:border-amber-500/60 hover:text-amber-300 disabled:cursor-not-allowed disabled:opacity-45"
          >
            {saving ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Save className="h-3.5 w-3.5" />
            )}
            Simpan Perubahan
          </button>

          <button
            type="button"
            disabled={isRenderingClip || saving}
            onClick={handleRenderClick}
            className="inline-flex items-center gap-1.5 rounded-xl bg-emerald-500 px-4 py-2 text-xs font-bold text-zinc-950 shadow-lg shadow-emerald-500/20 transition hover:bg-emerald-400 disabled:cursor-not-allowed disabled:opacity-50"
          >
            {isRenderingClip ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Film className="h-3.5 w-3.5" />
            )}
            Render MP4 9:16
          </button>

          {!isAndroid && (
            <button
              type="button"
              disabled={saving || publishingTikTok || isActiveUpload}
              onClick={() => setTiktokModalOpen(true)}
              className="inline-flex items-center gap-1.5 rounded-xl border border-amber-500/50 bg-amber-500/15 px-3.5 py-2 text-xs font-bold text-amber-200 transition hover:bg-amber-500/25 disabled:cursor-not-allowed disabled:opacity-50"
            >
              {isActiveUpload || publishingTikTok ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <UploadCloud className="h-3.5 w-3.5" />
              )}
              Upload ke TikTok
            </button>
          )}
        </div>
      </div>

      {/* Live TikTok Upload Status Card */}
      {!isAndroid && latestUpload && (
        <div
          className={`rounded-xl border px-3.5 py-2.5 text-xs ${
            latestUpload.status === 'failed'
              ? 'border-rose-500/35 bg-rose-500/10 text-rose-200'
              : latestUpload.status === 'inbox_ready' || latestUpload.status === 'published'
                ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-200'
                : 'border-sky-500/35 bg-sky-500/10 text-sky-200'
          }`}
        >
          <div className="mb-1 flex flex-wrap items-center justify-between gap-2">
            <span className="flex items-center gap-2 font-semibold">
              {isActiveUpload ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : latestUpload.status === 'failed' ? (
                <AlertCircle className="h-3.5 w-3.5 text-rose-400" />
              ) : (
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
              )}
              <span>
                TikTok ({latestUpload.mode === 'inbox' ? 'Inbox Draft' : 'Direct Post'}):{' '}
                {latestUpload.error_msg || latestUpload.stage_msg || latestUpload.status}
              </span>
            </span>
            <div className="flex items-center gap-2">
              {latestUpload.status === 'inbox_ready' && (
                <button
                  type="button"
                  onClick={() => {
                    const text =
                      latestUpload.caption ||
                      composeTikTokCaption(socialTitle, socialCaption, parseHashtags(hashtagsRaw));
                    void navigator.clipboard
                      .writeText(text)
                      .then(() => onNotify('success', 'Caption TikTok disalin ke clipboard!'))
                      .catch(() => onNotify('error', 'Gagal menyalin caption ke clipboard.'));
                  }}
                  className="inline-flex items-center gap-1 rounded-md border border-emerald-500/40 bg-zinc-950/80 px-2 py-0.5 text-[10px] font-semibold text-emerald-300 hover:bg-zinc-900"
                >
                  <ClipboardCopy className="h-3 w-3" />
                  Salin Caption
                </button>
              )}
              {latestUpload.status === 'failed' && (
                <button
                  type="button"
                  onClick={() => setTiktokModalOpen(true)}
                  className="inline-flex items-center gap-1 rounded-md border border-rose-500/40 bg-zinc-950/80 px-2 py-0.5 text-[10px] font-semibold text-rose-200 hover:bg-zinc-900"
                >
                  <RefreshCw className="h-3 w-3" />
                  Coba Upload Lagi
                </button>
              )}
              <span className="font-mono text-[11px]">{latestUpload.progress_pct}%</span>
            </div>
          </div>
          {isActiveUpload && (
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
              <div
                className="h-full rounded-full bg-sky-400 transition-all duration-300"
                style={{ width: `${Math.max(5, Math.min(100, latestUpload.progress_pct))}%` }}
              />
            </div>
          )}
        </div>
      )}

      {/* Live job progress for this candidate */}
      {activeCandidateJob && (
        <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 px-3.5 py-2.5">
          <div className="mb-1.5 flex items-center justify-between text-xs">
            <span className="flex items-center gap-2 font-medium text-amber-200">
              <Sparkles className="h-3.5 w-3.5 animate-pulse text-amber-400" />
              {activeCandidateJob.stage_msg || 'Memproses kandidat...'}
            </span>
            <span className="font-mono text-amber-300">
              {activeCandidateJob.progress_pct}%
            </span>
          </div>
          <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
            <div
              className="h-full rounded-full bg-amber-400 transition-all duration-300"
              style={{
                width: `${Math.max(5, Math.min(100, activeCandidateJob.progress_pct))}%`,
              }}
            />
          </div>
        </div>
      )}

      {!activeCandidateJob && latestFailedJob && (
        <div className="flex items-start gap-2 rounded-xl border border-rose-500/30 bg-rose-500/10 px-3.5 py-2.5 text-xs text-rose-200">
          <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
          <span>{latestFailedJob.error_msg || latestFailedJob.stage_msg}</span>
        </div>
      )}

      {/* Video Stage OR Auto-Preparing State */}
      {!candidate.slice_video_path ? (
        <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-zinc-700 bg-zinc-950/70 px-6 py-12 text-center">
          {isPreparingSlice || (!prepareReqError && latestFailedJob?.job_type !== 'prepare') ? (
            <>
              <Loader2 className="mb-3 h-9 w-9 animate-spin text-amber-400" />
              <h3 className="text-sm font-semibold text-zinc-100">
                Menyiapkan Preview 1080p &amp; Subtitle Otomatis...
              </h3>
              <p className="mt-1.5 max-w-lg text-xs leading-relaxed text-zinc-400">
                {activeCandidateJob?.stage_msg ||
                  'Memotong jendela video 1080p H.264 (±8 detik buffer) dan menyinkronkan subtitle karaoke...'}
              </p>
              <div className="mt-4 w-full max-w-xs">
                <div className="mb-1 flex justify-between text-[11px] font-mono text-amber-300">
                  <span>Progres</span>
                  <span>{activeCandidateJob?.progress_pct ?? 10}%</span>
                </div>
                <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-800">
                  <div
                    className="h-full rounded-full bg-amber-400 transition-all duration-300"
                    style={{
                      width: `${Math.max(8, Math.min(100, activeCandidateJob?.progress_pct ?? 10))}%`,
                    }}
                  />
                </div>
              </div>
            </>
          ) : (
            <>
              <AlertCircle className="mb-3 h-9 w-9 text-rose-400" />
              <h3 className="text-sm font-semibold text-zinc-100">
                Gagal Menyiapkan Preview Slice
              </h3>
              <p className="mt-1.5 max-w-lg text-xs leading-relaxed text-zinc-400">
                {prepareReqError ||
                  latestFailedJob?.error_msg ||
                  'Terjadi kendala saat mengambil potongan video kandidat ini.'}
              </p>
              <button
                type="button"
                disabled={isPreparingSlice}
                onClick={() => handlePrepareClick(false, false)}
                className="mt-4 inline-flex items-center gap-2 rounded-xl bg-amber-500 px-5 py-2.5 text-xs font-bold text-zinc-950 shadow-lg shadow-amber-500/20 transition hover:bg-amber-400 disabled:opacity-50"
              >
                <RefreshCw className="h-4 w-4" />
                Coba Siapkan Lagi
              </button>
            </>
          )}
        </div>
      ) : (
        <div className="grid gap-4 xl:grid-cols-12">
          {/* Left: Video Preview (9:16 Live OR 16:9 Source) + Facecam Overlay + Trim */}
          <div className="space-y-3 xl:col-span-7">
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
              <div className="flex flex-wrap items-center gap-2">
                {/* 9:16 vs 16:9 View Switcher */}
                <div
                  role="tablist"
                  aria-label="Mode Tampilan Preview"
                  className="inline-flex items-center rounded-lg border border-zinc-800 bg-zinc-950 p-0.5"
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={viewMode === 'vertical_916'}
                    onClick={() => setViewMode('vertical_916')}
                    className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[11px] font-semibold transition ${
                      viewMode === 'vertical_916'
                        ? 'bg-amber-500 text-zinc-950 shadow'
                        : 'text-zinc-400 hover:text-zinc-200'
                    }`}
                  >
                    <Smartphone className="h-3.5 w-3.5" />
                    Pratinjau 9:16
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={viewMode === 'source_169'}
                    onClick={() => setViewMode('source_169')}
                    className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[11px] font-semibold transition ${
                      viewMode === 'source_169'
                        ? 'bg-amber-500 text-zinc-950 shadow'
                        : 'text-zinc-400 hover:text-zinc-200'
                    }`}
                  >
                    <Monitor className="h-3.5 w-3.5" />
                    Sumber 16:9
                  </button>
                </div>

                <label className="flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-zinc-300">
                  <span className="text-zinc-500">Layout:</span>
                  <select
                    value={layout}
                    onChange={(e) => {
                      const next = e.target.value as LayoutMode;
                      setLayout(next);
                      setLayoutDirty(true);
                      if (next === 'split') setShowFacecamOverride(true);
                    }}
                    aria-label="Mode Layout Klip"
                    className="bg-transparent font-medium text-zinc-100 outline-none"
                  >
                    {layoutOptions.map((o) => (
                      <option key={o.value} value={o.value} className="bg-zinc-900">
                        {o.label}
                      </option>
                    ))}
                  </select>
                </label>

                <button
                  type="button"
                  onClick={() => {
                    if (viewMode === 'vertical_916') {
                      setViewMode('source_169');
                      setShowFacecamOverride(true);
                    } else {
                      setShowFacecamOverride((v) => !v);
                    }
                  }}
                  className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 font-medium transition ${
                    showFacecamBox
                      ? 'border-amber-500/50 bg-amber-500/15 text-amber-300'
                      : 'border-zinc-800 bg-zinc-950 text-zinc-400 hover:text-zinc-200'
                  }`}
                >
                  <Crosshair className="h-3.5 w-3.5" />
                  Kotak Facecam
                </button>

                <span className="inline-flex items-center gap-1 rounded-lg border border-zinc-800 bg-zinc-950/90 px-2 py-1 text-[11px] font-medium text-amber-300/90">
                  {liveFraming.badgeLabel}
                </span>
              </div>

              {showFacecamBox && (
                <div className="flex items-center gap-2">
                  <span className="font-mono text-[11px] text-zinc-400">
                    x:{activeFacecamRect.x.toFixed(2)} y:{activeFacecamRect.y.toFixed(2)} w:
                    {activeFacecamRect.w.toFixed(2)} h:{activeFacecamRect.h.toFixed(2)}
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      setFacecamRect(null);
                      setClearFacecamRequested(true);
                      setFacecamDirty(true);
                    }}
                    title="Reset ke deteksi otomatis YuNet"
                    className="inline-flex items-center gap-1 rounded-lg border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-white"
                  >
                    <RotateCcw className="h-3 w-3" />
                    Auto YuNet
                  </button>
                </div>
              )}
            </div>

            {/* Video Container + Dedicated Transport Controls Below Frame */}
            <div className="overflow-hidden rounded-2xl border border-zinc-800 bg-black">
              <div
                className={
                  viewMode === 'vertical_916'
                    ? 'flex justify-center bg-zinc-950/80 px-3 pt-3 pb-1'
                    : 'flex justify-center p-2 pb-0'
                }
              >
                <div
                  ref={overlayRef}
                  className={
                    viewMode === 'vertical_916'
                      ? 'relative w-full max-w-[300px] overflow-hidden rounded-2xl border border-zinc-700/80 bg-black shadow-2xl sm:max-w-[330px]'
                      : 'relative w-full overflow-hidden rounded-xl bg-black'
                  }
                  style={{
                    aspectRatio: viewMode === 'vertical_916' ? '9 / 16' : videoAspect,
                  }}
                >
                  {/* Blur Fit live background canvas (active in Blur mode and Auto wide-group Blur segments) */}
                  {viewMode === 'vertical_916' && liveFraming.kind === 'blur' && (
                    <canvas
                      ref={blurCanvasRef}
                      width={90}
                      height={160}
                      aria-hidden="true"
                      className="pointer-events-none absolute inset-0 z-0 h-full w-full scale-110 object-cover opacity-80 blur-xl"
                    />
                  )}

                  {/* Split-Screen PiP live Top 1/3 Facecam canvas */}
                  {viewMode === 'vertical_916' && liveFraming.kind === 'split_pip' && (
                    <canvas
                      ref={facecamCanvasRef}
                      width={540}
                      height={320}
                      onClick={togglePlayPause}
                      className="absolute inset-x-0 top-0 z-10 h-1/3 w-full cursor-pointer border-b border-zinc-800/90 bg-black object-cover"
                    />
                  )}

                  {/* Split-Screen Podcast 2-Speaker live 50:50 Top/Bottom canvases */}
                  {viewMode === 'vertical_916' && liveFraming.kind === 'split_dual' && (
                    <>
                      <canvas
                        ref={dualUpperCanvasRef}
                        width={540}
                        height={480}
                        onClick={togglePlayPause}
                        className="absolute inset-x-0 top-0 z-10 h-1/2 w-full cursor-pointer border-b border-zinc-800/90 bg-black object-cover"
                      />
                      <canvas
                        ref={dualLowerCanvasRef}
                        width={540}
                        height={480}
                        onClick={togglePlayPause}
                        className="absolute inset-x-0 bottom-0 z-10 h-1/2 w-full cursor-pointer bg-black object-cover"
                      />
                    </>
                  )}

                  {/* Single stable <video> element kept mounted across 9:16 <-> 16:9 and layout switches */}
                  <video
                    key={videoKey}
                    ref={videoRef}
                    src={candidateStreamUrl(candidate.id)}
                    preload="metadata"
                    onClick={togglePlayPause}
                    onLoadedMetadata={(e) => {
                      const v = e.currentTarget;
                      if (Number.isFinite(v.duration) && v.duration > 0) {
                        setVideoDuration(v.duration);
                      }
                      if (v.videoWidth > 0 && v.videoHeight > 0) {
                        setVideoDims({ w: v.videoWidth, h: v.videoHeight });
                        setVideoAspect(`${v.videoWidth} / ${v.videoHeight}`);
                      }
                      const initialSeek =
                        Number.isFinite(v.duration) && v.duration > 0
                          ? Math.min(relStartRef.current, Math.max(0, v.duration - 0.1))
                          : relStartRef.current;
                      if (initialSeek > 0) {
                        v.currentTime = initialSeek;
                      }
                      playingWithinTrimRef.current = true;
                      setCurrentSliceTime(initialSeek);
                      setIsMuted(v.muted);
                    }}
                    onLoadedData={() => drawPreviewCanvases()}
                    onSeeked={(e) => {
                      setCurrentSliceTime(e.currentTarget.currentTime);
                      drawPreviewCanvases();
                    }}
                    onTimeUpdate={(e) => {
                      if (e.currentTarget.paused) {
                        setCurrentSliceTime(e.currentTarget.currentTime);
                      }
                    }}
                    onPlay={() => setIsPlaying(true)}
                    onPause={() => setIsPlaying(false)}
                    onEnded={() => setIsPlaying(false)}
                    onVolumeChange={(e) => setIsMuted(e.currentTarget.muted)}
                    style={videoObjectPositionStyle}
                    className={
                      viewMode === 'source_169'
                        ? 'relative z-10 h-full w-full cursor-pointer object-contain'
                        : liveFraming.kind === 'split_dual'
                          ? 'pointer-events-none relative z-0 h-full w-full object-contain opacity-0'
                          : liveFraming.kind === 'split_pip'
                            ? 'absolute inset-x-0 bottom-0 z-10 h-2/3 w-full cursor-pointer object-cover'
                            : liveFraming.kind === 'face'
                              ? 'relative z-10 h-full w-full cursor-pointer object-cover transition-[object-position] duration-150 ease-out'
                              : 'relative z-10 h-full w-full cursor-pointer object-contain'
                    }
                  />

                  {/* Dynamic 9:16 crop guide overlay on 16:9 Source View */}
                  {verticalGuideStyle && (
                    <div className="pointer-events-none absolute inset-0 z-20">
                      <div
                        className="absolute inset-y-0 border-x-2 border-dashed border-amber-400/80 bg-amber-400/[0.04] transition-[left] duration-150 ease-out"
                        style={verticalGuideStyle}
                      >
                        <span className="absolute left-1/2 top-1.5 -translate-x-1/2 whitespace-nowrap rounded bg-zinc-950/85 px-1.5 py-0.5 text-[10px] font-semibold text-amber-300">
                          {liveFraming.kind === 'face' ? 'Fokus 9:16' : 'Batas 9:16'}
                        </span>
                      </div>
                    </div>
                  )}

                  {/* Podcast Dual-Speaker 50:50 crop guide overlay on 16:9 Source View */}
                  {viewMode === 'source_169' &&
                    !showFacecamBox &&
                    liveFraming.kind === 'split_dual' && (
                      <div className="pointer-events-none absolute inset-0 z-20">
                        <div
                          className="absolute rounded-lg border-2 border-dashed border-sky-400/85 bg-sky-400/[0.05]"
                          style={rectToPercentStyle(liveFraming.upper)}
                        >
                          <span className="absolute left-1.5 top-1 rounded bg-zinc-950/85 px-1.5 py-0.5 text-[10px] font-semibold text-sky-300">
                            Atas (50%)
                          </span>
                        </div>
                        <div
                          className="absolute rounded-lg border-2 border-dashed border-emerald-400/85 bg-emerald-400/[0.05]"
                          style={rectToPercentStyle(liveFraming.lower)}
                        >
                          <span className="absolute left-1.5 top-1 rounded bg-zinc-950/85 px-1.5 py-0.5 text-[10px] font-semibold text-emerald-300">
                            Bawah (50%)
                          </span>
                        </div>
                      </div>
                    )}

                  {/* Live Hook Banner preview (positioned at top safe-zone matching ASS 1080x1920) */}
                  {hookBanner.trim() && (
                    <div
                      className={`pointer-events-none absolute inset-x-0 z-20 flex justify-center px-3 ${
                        viewMode === 'vertical_916' ? 'top-[7%]' : 'top-3'
                      }`}
                    >
                      <div className="max-w-[90%] rounded-xl border-2 border-[#ffe600] bg-zinc-950/90 px-3 py-1.5 text-center text-[11px] font-extrabold uppercase tracking-wide text-white shadow-lg backdrop-blur-sm">
                        {hookBanner}
                      </div>
                    </div>
                  )}

                  {/* Live 60fps Karaoke Subtitle preview (positioned at lower-third safe-zone matching ASS) */}
                  {activeCue && (
                    <div
                      className={`pointer-events-none absolute inset-x-0 z-20 flex justify-center px-3 ${
                        viewMode === 'vertical_916' ? 'bottom-[21%]' : 'bottom-4'
                      }`}
                    >
                      <div className="max-w-[92%] rounded-lg bg-black/70 px-3 py-1 text-center text-sm font-extrabold leading-snug text-white drop-shadow-[0_2px_2px_rgba(0,0,0,0.95)] backdrop-blur-[2px]">
                        {activeCue.words.length > 0
                          ? activeCue.words.map((w, idx) => {
                              const activeWord =
                                activeKaraoke !== null && activeKaraoke.activeWordIndex === idx;
                              return (
                                <span
                                  key={`${w.word}-${idx}`}
                                  className={
                                    activeWord ? 'text-[#ffe600]' : 'text-white'
                                  }
                                >
                                  {w.word}{' '}
                                </span>
                              );
                            })
                          : activeCue.text}
                      </div>
                    </div>
                  )}

                  {/* Quick shortcut to adjust Facecam rect from 9:16 Split-Screen view */}
                  {viewMode === 'vertical_916' &&
                    (liveFraming.kind === 'split_pip' || liveFraming.kind === 'split_dual') && (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        setViewMode('source_169');
                        setShowFacecamOverride(true);
                      }}
                      className="absolute right-2 top-2 z-30 inline-flex items-center gap-1 rounded-lg border border-amber-400/50 bg-zinc-950/85 px-2 py-1 text-[10px] font-semibold text-amber-300 shadow backdrop-blur hover:bg-zinc-900"
                    >
                      <Crosshair className="h-3 w-3" />
                      Atur Facecam
                    </button>
                  )}

                  {/* Draggable + Resizable Normalized Facecam Overlay (1:1 exact inset-0 with overlayRef in 16:9 view) */}
                  {showFacecamBox && (
                    <div className="pointer-events-none absolute inset-0 z-30">
                      <div
                        role="region"
                        aria-label="Kotak Facecam Split-Screen"
                        onPointerDown={(e) => startPointerInteraction(e, 'drag')}
                        onPointerMove={handlePointerMove}
                        onPointerUp={endPointerInteraction}
                        onPointerCancel={endPointerInteraction}
                        style={rectToPercentStyle(activeFacecamRect)}
                        className="studio-touch-canvas pointer-events-auto absolute cursor-move touch-none rounded-lg border-2 border-amber-400 bg-amber-500/15 shadow-[0_0_0_1px_rgba(0,0,0,0.6)]"
                      >
                        <span className="pointer-events-none absolute left-1.5 top-1 rounded bg-zinc-950/85 px-1.5 py-0.5 text-[10px] font-bold text-amber-300">
                          {facecamRect ? 'Facecam Manual' : 'Facecam (Geser)'}
                        </span>

                        {(['nw', 'ne', 'sw', 'se'] as ResizeCorner[]).map((corner) => {
                          const posCls =
                            corner === 'nw'
                              ? '-left-1.5 -top-1.5 cursor-nwse-resize'
                              : corner === 'ne'
                                ? '-right-1.5 -top-1.5 cursor-nesw-resize'
                                : corner === 'sw'
                                  ? '-left-1.5 -bottom-1.5 cursor-nesw-resize'
                                  : '-right-1.5 -bottom-1.5 cursor-nwse-resize';
                          return (
                            <button
                              key={corner}
                              type="button"
                              aria-label={`Ubah ukuran sudut ${corner}`}
                              onPointerDown={(e) =>
                                startPointerInteraction(e, 'resize', corner)
                              }
                              onPointerMove={handlePointerMove}
                              onPointerUp={endPointerInteraction}
                              onPointerCancel={endPointerInteraction}
                              className={`studio-touch-canvas absolute h-5 w-5 rounded-full border border-zinc-950 bg-amber-400 shadow sm:h-3.5 sm:w-3.5 ${posCls}`}
                            />
                          );
                        })}
                      </div>
                    </div>
                  )}
                </div>
              </div>

              {/* Unobstructed playback transport bar below video frame */}
              <div className="mt-2 flex items-center gap-2.5 border-t border-zinc-800/80 bg-zinc-950/95 px-3 py-2 text-xs">
                <button
                  type="button"
                  onClick={togglePlayPause}
                  aria-label={isPlaying ? 'Jeda Preview' : 'Putar Preview'}
                  className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-amber-500 text-zinc-950 transition hover:bg-amber-400"
                >
                  {isPlaying ? (
                    <Pause className="h-3.5 w-3.5 fill-current" />
                  ) : (
                    <Play className="h-3.5 w-3.5 fill-current" />
                  )}
                </button>

                <span className="shrink-0 font-mono text-[11px] text-zinc-300">
                  {formatTimestamp(currentSliceTime)} / {formatTimestamp(videoDuration)}
                </span>

                <input
                  type="range"
                  min={0}
                  max={videoDuration > 0 ? videoDuration : maxSliceSec}
                  step={0.05}
                  value={Math.min(
                    currentSliceTime,
                    videoDuration > 0 ? videoDuration : maxSliceSec,
                  )}
                  onChange={(e) => seekVideoToSlice(Number(e.target.value))}
                  aria-label="Scrubber Posisi Video"
                  className="min-w-0 flex-1 accent-amber-400"
                />

                <button
                  type="button"
                  onClick={toggleMute}
                  aria-label={isMuted ? 'Nyalakan Audio' : 'Bisukan Audio'}
                  className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg border border-zinc-800 bg-zinc-900 text-zinc-300 transition hover:border-zinc-700 hover:text-white"
                >
                  {isMuted ? (
                    <VolumeX className="h-3.5 w-3.5 text-rose-400" />
                  ) : (
                    <Volume2 className="h-3.5 w-3.5" />
                  )}
                </button>
              </div>
            </div>

            {/* Dual Start / End Trim Controls */}
            <div className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-950/80 p-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                <div className="flex items-center gap-2 font-semibold text-zinc-200">
                  <Scissors className="h-4 w-4 text-amber-400" />
                  <span>Trim Klip (Timeline Slice)</span>
                </div>
                <div className="flex items-center gap-2 text-[11px] text-zinc-400">
                  <span>Playhead: {formatTimestamp(currentSliceTime)}</span>
                  <span>·</span>
                  <span>Durasi Klip: {clipDuration.toFixed(1)}s</span>
                  {sliceOrigin > 0 && (
                    <>
                      <span>·</span>
                      <span>Offset GOP: {sliceOrigin.toFixed(2)}s</span>
                    </>
                  )}
                </div>
              </div>

              {/* Visual trim bar */}
              <div className="relative h-2.5 w-full overflow-hidden rounded-full bg-zinc-800">
                <div
                  className="absolute inset-y-0 rounded-full bg-amber-500/70"
                  style={{
                    left: `${(relStart / maxSliceSec) * 100}%`,
                    width: `${Math.max(1, ((relEnd - relStart) / maxSliceSec) * 100)}%`,
                  }}
                />
                <div
                  className="absolute inset-y-0 w-0.5 bg-white"
                  style={{
                    left: `${Math.min(100, (currentSliceTime / maxSliceSec) * 100)}%`,
                  }}
                />
              </div>

              <div className="grid gap-3 sm:grid-cols-2">
                {/* Start Handle */}
                <div className="space-y-1.5 rounded-lg border border-zinc-800/80 bg-zinc-900/70 p-2.5 text-xs">
                  <div className="flex items-center justify-between">
                    <span className="font-medium text-emerald-300">Start Trim</span>
                    <span className="font-mono text-[11px] text-zinc-400">
                      VOD {formatTimestamp(startSec)}
                    </span>
                  </div>
                  <input
                    type="range"
                    min={0}
                    max={Math.max(0.5, Math.min(endTrimMax, relEnd) - 0.5)}
                    step={0.1}
                    value={relStart}
                    onChange={(e) => handleSliceStartChange(Number(e.target.value))}
                    aria-label="Slider Start Trim"
                    className="w-full accent-emerald-400"
                  />
                  <div className="flex items-center gap-1.5">
                    <NumericDraftInput
                      min={0}
                      max={Math.max(0.5, Math.min(endTrimMax, relEnd) - 0.5)}
                      step={0.1}
                      value={relStart}
                      onCommit={handleSliceStartChange}
                      ariaLabel="Waktu Start Slice (detik)"
                      className="w-20 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 outline-none focus:border-emerald-400"
                    />
                    <button
                      type="button"
                      onClick={() => handleSliceStartChange(currentSliceTime)}
                      className="flex-1 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] font-medium text-zinc-200 hover:border-emerald-500/60 hover:text-emerald-300"
                    >
                      Set dari posisi video saat ini
                    </button>
                    <button
                      type="button"
                      onClick={() => seekVideoToSlice(relStart)}
                      title="Loncat video ke Start"
                      className="rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:text-white"
                    >
                      <Play className="h-3 w-3" />
                    </button>
                  </div>
                </div>

                {/* End Handle */}
                <div className="space-y-1.5 rounded-lg border border-zinc-800/80 bg-zinc-900/70 p-2.5 text-xs">
                  <div className="flex items-center justify-between">
                    <span className="font-medium text-amber-300">End Trim</span>
                    <span className="font-mono text-[11px] text-zinc-400">
                      VOD {formatTimestamp(endSec)}
                    </span>
                  </div>
                  <input
                    type="range"
                    min={Math.min(endTrimMax, relStart + 0.5)}
                    max={endTrimMax}
                    step={0.1}
                    value={Math.min(relEnd, endTrimMax)}
                    onChange={(e) => handleSliceEndChange(Number(e.target.value))}
                    aria-label="Slider End Trim"
                    className="w-full accent-amber-400"
                  />
                  <div className="flex items-center gap-1.5">
                    <NumericDraftInput
                      min={relStart + 0.5}
                      max={endTrimMax}
                      step={0.1}
                      value={Math.min(relEnd, endTrimMax)}
                      onCommit={handleSliceEndChange}
                      ariaLabel="Waktu End Slice (detik)"
                      className="w-20 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-xs text-zinc-100 outline-none focus:border-amber-400"
                    />
                    <button
                      type="button"
                      onClick={() => handleSliceEndChange(currentSliceTime)}
                      className="flex-1 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] font-medium text-zinc-200 hover:border-amber-500/60 hover:text-amber-300"
                    >
                      Set dari posisi video saat ini
                    </button>
                    <button
                      type="button"
                      onClick={() => seekVideoToSlice(Math.max(0, relEnd - 2))}
                      title="Preview 2 detik sebelum End"
                      className="rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:text-white"
                    >
                      <Play className="h-3 w-3" />
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>

          {/* Right: Hook Banner + Inline Karaoke Subtitle Editor */}
          <div className="flex flex-col gap-3 xl:col-span-5">
            <div className="rounded-xl border border-zinc-800 bg-zinc-950/80 p-3.5">
              <label className="block space-y-1.5 text-xs">
                <span className="font-semibold text-zinc-200">
                  Hook Banner (Judul Pancingan di Atas Video)
                </span>
                <input
                  type="text"
                  value={hookBanner}
                  onChange={(e) => {
                    setHookBanner(e.target.value);
                    setMetaDirty(true);
                  }}
                  placeholder="Misal: MOMEN CLUTCH 1V4 PALING GILA!"
                  className="w-full rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs font-semibold text-amber-200 placeholder-zinc-500 outline-none focus:border-amber-500"
                />
              </label>
            </div>

            {/* Inline Karaoke Subtitle Editor */}
            <div className="flex flex-1 flex-col rounded-xl border border-zinc-800 bg-zinc-950/80 p-3.5">
              <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <Subtitles className="h-4 w-4 text-amber-400" />
                  <span className="text-xs font-semibold text-zinc-200">
                    Editor Subtitle Karaoke ({cues.length})
                  </span>
                </div>

                {candidate.cues_locked && !cuesDirty ? (
                  <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/40 bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold text-emerald-300">
                    <Lock className="h-3 w-3" />
                    Subtitle Terkunci (Manual)
                  </span>
                ) : cuesDirty ? (
                  <span className="inline-flex items-center gap-1 rounded-full border border-amber-500/40 bg-amber-500/15 px-2 py-0.5 text-[10px] font-semibold text-amber-300">
                    <Lock className="h-3 w-3" />
                    Diedit (Akan Dikunci)
                  </span>
                ) : null}
              </div>

              <div className="mb-2.5 flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={isPreparingSlice}
                  onClick={() => handlePrepareClick(true, false)}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-[11px] font-medium text-zinc-200 transition hover:border-amber-500/60 hover:text-amber-300 disabled:opacity-50"
                >
                  {isPreparingSlice ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <RefreshCw className="h-3 w-3" />
                  )}
                  Reset Caption Platform
                </button>

                <button
                  type="button"
                  disabled={isPreparingSlice}
                  onClick={() => handlePrepareClick(true, true)}
                  title="Transkrip ulang potongan audio klip ini menggunakan Groq Whisper / Whisper lokal"
                  className="inline-flex items-center gap-1.5 rounded-lg border border-sky-500/40 bg-sky-500/10 px-2.5 py-1.5 text-[11px] font-medium text-sky-200 transition hover:bg-sky-500/20 disabled:opacity-50"
                >
                  {isPreparingSlice ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <Wand2 className="h-3 w-3" />
                  )}
                  Transkrip Ulang (Whisper AI)
                </button>

                <button
                  type="button"
                  onClick={() => {
                    setCues((prev) => addCue(prev));
                    setCuesDirty(true);
                  }}
                  className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-[11px] font-medium text-zinc-200 transition hover:border-emerald-500/60 hover:text-emerald-300"
                >
                  <Plus className="h-3 w-3" />
                  Tambah Baris
                </button>
              </div>

              <div className="max-h-[360px] flex-1 space-y-2 overflow-y-auto pr-1">
                {cues.length === 0 ? (
                  <p className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-xs text-zinc-500">
                    Belum ada baris subtitle. Klik &quot;Tambah Baris&quot; atau
                    &quot;Reset Caption Platform&quot;.
                  </p>
                ) : (
                  cues.map((cue, idx) => {
                    const isPlayingCue = activeKaraoke?.cueIndex === idx;
                    const insideTrim = isCueInsideTrim(cue, relStart, relEnd);
                    return (
                      <div
                        key={idx}
                        className={`rounded-lg border p-2 text-xs transition ${
                          isPlayingCue
                            ? 'border-amber-500/60 bg-amber-500/10'
                            : insideTrim
                              ? 'border-zinc-800 bg-zinc-900/70'
                              : 'border-zinc-800/60 bg-zinc-950/40 opacity-55'
                        }`}
                      >
                        <div className="mb-1.5 flex items-center gap-1.5">
                          <button
                            type="button"
                            onClick={() => seekVideoToSlice(cue.start_sec)}
                            title="Loncat video ke baris ini"
                            className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-amber-300 hover:bg-zinc-700"
                          >
                            #{idx + 1}
                          </button>

                          {!insideTrim && (
                            <span className="rounded bg-zinc-800/90 px-1.5 py-0.5 text-[9px] font-medium text-zinc-400">
                              Di luar trim
                            </span>
                          )}

                          <NumericDraftInput
                            step={0.1}
                            min={0}
                            value={cue.start_sec}
                            onCommit={(nextStart) => {
                              setCues((prev) =>
                                updateCueTiming(prev, idx, nextStart, cue.end_sec),
                              );
                              setCuesDirty(true);
                            }}
                            ariaLabel={`Mulai cue ${idx + 1}`}
                            className="w-16 rounded border border-zinc-700 bg-zinc-950 px-1.5 py-0.5 font-mono text-[11px] text-zinc-200 outline-none focus:border-amber-500"
                          />
                          <span className="text-zinc-500">–</span>
                          <NumericDraftInput
                            step={0.1}
                            min={0}
                            value={cue.end_sec}
                            onCommit={(nextEnd) => {
                              setCues((prev) =>
                                updateCueTiming(prev, idx, cue.start_sec, nextEnd),
                              );
                              setCuesDirty(true);
                            }}
                            ariaLabel={`Selesai cue ${idx + 1}`}
                            className="w-16 rounded border border-zinc-700 bg-zinc-950 px-1.5 py-0.5 font-mono text-[11px] text-zinc-200 outline-none focus:border-amber-500"
                          />

                          <div className="ml-auto flex items-center gap-1">
                            <button
                              type="button"
                              onClick={() => {
                                setCues((prev) => addCue(prev, idx));
                                setCuesDirty(true);
                              }}
                              title="Sisipkan baris setelah ini"
                              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-emerald-300"
                            >
                              <Plus className="h-3 w-3" />
                            </button>
                            <button
                              type="button"
                              onClick={() => {
                                setCues((prev) => deleteCue(prev, idx));
                                setCuesDirty(true);
                              }}
                              title="Hapus baris"
                              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-rose-400"
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                        </div>

                        <input
                          type="text"
                          value={cue.text}
                          onChange={(e) => {
                            setCues((prev) => updateCueText(prev, idx, e.target.value));
                            setCuesDirty(true);
                          }}
                          aria-label={`Teks cue ${idx + 1}`}
                          className="w-full rounded border border-zinc-700/80 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-100 outline-none focus:border-amber-500"
                        />
                      </div>
                    );
                  })
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {/* Bottom grid: Panel Siap Upload + Rendered Final MP4 */}
      <div className="grid gap-4 lg:grid-cols-12">
        <div
          className={`rounded-xl border border-zinc-800 bg-zinc-950/80 p-4 ${
            latestClip ? 'lg:col-span-7' : 'lg:col-span-12'
          }`}
        >
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-xs font-semibold uppercase tracking-wider text-zinc-300">
              Panel Siap Upload (Shorts / TikTok / Reels)
            </h3>
            <button
              type="button"
              onClick={handleCopySocialAll}
              className="inline-flex items-center gap-1.5 rounded-lg border border-amber-500/40 bg-amber-500/15 px-3 py-1.5 text-xs font-semibold text-amber-300 transition hover:bg-amber-500/25"
            >
              {copiedSocial ? (
                <>
                  <Check className="h-3.5 w-3.5 text-emerald-300" />
                  Tersalin!
                </>
              ) : (
                <>
                  <ClipboardCopy className="h-3.5 w-3.5" />
                  Salin Semua (Judul + Caption + Hashtag)
                </>
              )}
            </button>
          </div>

          <div className="space-y-2.5 text-xs">
            <label className="block space-y-1">
              <span className="text-zinc-400">Judul Video (Title)</span>
              <input
                type="text"
                value={socialTitle}
                onChange={(e) => {
                  setSocialTitle(e.target.value);
                  setMetaDirty(true);
                }}
                className="w-full rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 outline-none focus:border-amber-500"
              />
            </label>

            <label className="block space-y-1">
              <span className="text-zinc-400">Caption / Deskripsi</span>
              <textarea
                rows={2}
                value={socialCaption}
                onChange={(e) => {
                  setSocialCaption(e.target.value);
                  setMetaDirty(true);
                }}
                className="w-full rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 outline-none focus:border-amber-500"
              />
            </label>

            <label className="block space-y-1">
              <span className="text-zinc-400">Hashtags (pisahkan spasi/koma)</span>
              <input
                type="text"
                value={hashtagsRaw}
                onChange={(e) => {
                  setHashtagsRaw(e.target.value);
                  setMetaDirty(true);
                }}
                placeholder="#shorts #gaming #highlight"
                className="w-full rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs text-sky-300 outline-none focus:border-amber-500"
              />
            </label>
          </div>
        </div>

        {/* Rendered Output Preview & Download */}
        {latestClip && (
          <div className="flex flex-col justify-between rounded-xl border border-emerald-500/30 bg-emerald-500/5 p-4 lg:col-span-5">
            <div className="mb-2 flex items-center justify-between gap-2">
              <div className="flex items-center gap-2 text-xs font-semibold text-emerald-300">
                <CheckCircle2 className="h-4 w-4" />
                <span>Hasil Render MP4 9:16 Siap!</span>
              </div>
              <span className="rounded bg-zinc-900 px-2 py-0.5 text-[11px] text-zinc-300">
                {latestClip.layout_used} · {formatBytes(latestClip.file_size_bytes)}
              </span>
            </div>

            <div className="mx-auto my-2 aspect-[9/16] w-full max-w-[200px] overflow-hidden rounded-xl border border-zinc-700 bg-black">
              <video
                key={latestClip.id}
                src={clipDownloadUrl(latestClip.id)}
                controls
                preload="metadata"
                className="h-full w-full object-contain"
              />
            </div>

            <div className="mt-2 flex items-center justify-between gap-2 text-[11px] text-zinc-400">
              <span>
                {latestClip.duration_sec.toFixed(1)}s · {(latestClip.render_ms / 1000).toFixed(1)}
                s render
              </span>
              <div className="flex flex-wrap items-center gap-2">
                {!isAndroid ? (
                  <>
                    <a
                      href={clipDownloadUrl(latestClip.id, true)}
                      className="inline-flex items-center gap-1.5 rounded-xl bg-emerald-500 px-3.5 py-2 text-xs font-bold text-zinc-950 transition hover:bg-emerald-400"
                    >
                      <Download className="h-3.5 w-3.5" />
                      Unduh MP4
                    </a>
                    <button
                      type="button"
                      disabled={publishingTikTok || isActiveUpload}
                      onClick={() => setTiktokModalOpen(true)}
                      className="inline-flex items-center gap-1.5 rounded-xl border border-amber-500/50 bg-amber-500/15 px-3.5 py-2 text-xs font-bold text-amber-200 transition hover:bg-amber-500/25 disabled:opacity-50"
                    >
                      <UploadCloud className="h-3.5 w-3.5" />
                      Upload ke TikTok
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      type="button"
                      onClick={async () => {
                        const res = await saveClipToGallery(
                          latestClip.id,
                          `autoclip_${latestClip.id.slice(0, 8)}.mp4`,
                        );
                        if (res.ok) {
                          onNotify('success', res.message || 'Klip tersimpan ke Galeri!');
                        } else {
                          onNotify('error', res.error || 'Gagal menyimpan ke Galeri.');
                        }
                      }}
                      className="inline-flex min-h-[44px] items-center gap-1.5 rounded-xl bg-emerald-500 px-4 py-2 text-xs font-bold text-zinc-950 transition hover:bg-emerald-400"
                    >
                      <Smartphone className="h-3.5 w-3.5" />
                      Simpan ke Galeri
                    </button>
                    <button
                      type="button"
                      onClick={async () => {
                        const caption = composeTikTokCaption(
                          socialTitle,
                          socialCaption,
                          parseHashtags(hashtagsRaw),
                        );
                        const res = await shareClip(latestClip.id, caption);
                        if (!res.ok) {
                          onNotify('error', res.error || 'Gagal membuka menu Bagikan.');
                        }
                      }}
                      className="inline-flex min-h-[44px] items-center gap-1.5 rounded-xl border border-amber-500/50 bg-amber-500/15 px-4 py-2 text-xs font-bold text-amber-200 transition hover:bg-amber-500/25"
                    >
                      <Share2 className="h-3.5 w-3.5" />
                      Bagikan
                    </button>
                  </>
                )}
              </div>
            </div>
          </div>
        )}
      </div>

      {!isAndroid && (
      <TikTokUploadModal
        open={tiktokModalOpen}
        candidate={candidate}
        latestClip={latestClip}
        hasUnsavedChanges={hasUnsavedChanges}
        initialTitle={socialTitle}
        initialCaption={socialCaption}
        initialHashtags={parseHashtags(hashtagsRaw)}
        accounts={tiktokAccounts}
        tiktokConfigured={tiktokConfigured}
        connectingTikTok={connectingTikTok}
        submitting={publishingTikTok}
        onClose={() => setTiktokModalOpen(false)}
        onConnectTikTok={onConnectTikTok}
        onSubmit={async (modalPayload) => {
          setPublishingTikTok(true);
          try {
            const needRender = hasUnsavedChanges || !latestClip;
            if (hasUnsavedChanges) {
              const patch = await buildSavePayload();
              await onSave(candidate.id, patch);
              setTrimDirty(false);
              setMetaDirty(false);
              setLayoutDirty(false);
              setFacecamDirty(false);
              setCuesDirty(false);
              setClearFacecamRequested(false);
            }
            await onPublishTikTok(candidate.id, {
              ...modalPayload,
              clip_id: needRender ? null : latestClip.id,
              force_render: needRender,
            });
            setTiktokModalOpen(false);
          } finally {
            setPublishingTikTok(false);
          }
        }}
      />
      )}
    </section>
  );
}
