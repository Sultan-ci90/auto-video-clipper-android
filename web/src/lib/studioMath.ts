import type {
  ClipRow,
  FaceShot,
  JobRow,
  LayoutMode,
  NormalizedRect,
  ProgressEvent,
  SliceFramingAnalysis,
  SocialUploadRow,
  SubtitleCue,
  WordTiming,
} from '../types';

export const MIN_FACECAM_SIZE = 0.08;
export const DEFAULT_FACECAM_RECT: NormalizedRect = {
  x: 0.02,
  y: 0.02,
  w: 0.28,
  h: 0.28,
};

const MIN_CUE_DURATION_SEC = 0.05;

export type ResizeCorner = 'nw' | 'ne' | 'sw' | 'se';

function clampNumber(value: number, min: number, max: number, fallback: number): number {
  const safe = Number.isFinite(value) ? value : fallback;
  return Math.min(max, Math.max(min, safe));
}

export function clampNormalizedRect(
  rect: NormalizedRect,
  minSize: number = MIN_FACECAM_SIZE,
): NormalizedRect {
  const safeMin = clampNumber(minSize, 0.01, 1, MIN_FACECAM_SIZE);
  const w = clampNumber(rect.w, safeMin, 1, DEFAULT_FACECAM_RECT.w);
  const h = clampNumber(rect.h, safeMin, 1, DEFAULT_FACECAM_RECT.h);
  const x = clampNumber(rect.x, 0, Math.max(0, 1 - w), 0);
  const y = clampNumber(rect.y, 0, Math.max(0, 1 - h), 0);
  return { x, y, w, h };
}

export function applyRectDrag(
  rect: NormalizedRect,
  dxNorm: number,
  dyNorm: number,
  minSize: number = MIN_FACECAM_SIZE,
): NormalizedRect {
  const base = clampNormalizedRect(rect, minSize);
  const dx = Number.isFinite(dxNorm) ? dxNorm : 0;
  const dy = Number.isFinite(dyNorm) ? dyNorm : 0;
  const x = clampNumber(base.x + dx, 0, Math.max(0, 1 - base.w), base.x);
  const y = clampNumber(base.y + dy, 0, Math.max(0, 1 - base.h), base.y);
  return { x, y, w: base.w, h: base.h };
}

export function applyRectResize(
  rect: NormalizedRect,
  corner: ResizeCorner,
  dxNorm: number,
  dyNorm: number,
  minSize: number = MIN_FACECAM_SIZE,
): NormalizedRect {
  const base = clampNormalizedRect(rect, minSize);
  const safeMin = clampNumber(minSize, 0.01, 1, MIN_FACECAM_SIZE);
  const dx = Number.isFinite(dxNorm) ? dxNorm : 0;
  const dy = Number.isFinite(dyNorm) ? dyNorm : 0;

  const left = base.x;
  const top = base.y;
  const right = base.x + base.w;
  const bottom = base.y + base.h;

  switch (corner) {
    case 'nw': {
      const nextLeft = clampNumber(left + dx, 0, right - safeMin, left);
      const nextTop = clampNumber(top + dy, 0, bottom - safeMin, top);
      return {
        x: nextLeft,
        y: nextTop,
        w: right - nextLeft,
        h: bottom - nextTop,
      };
    }
    case 'ne': {
      const nextRight = clampNumber(right + dx, left + safeMin, 1, right);
      const nextTop = clampNumber(top + dy, 0, bottom - safeMin, top);
      return {
        x: left,
        y: nextTop,
        w: nextRight - left,
        h: bottom - nextTop,
      };
    }
    case 'sw': {
      const nextLeft = clampNumber(left + dx, 0, right - safeMin, left);
      const nextBottom = clampNumber(bottom + dy, top + safeMin, 1, bottom);
      return {
        x: nextLeft,
        y: top,
        w: right - nextLeft,
        h: nextBottom - top,
      };
    }
    case 'se': {
      const nextRight = clampNumber(right + dx, left + safeMin, 1, right);
      const nextBottom = clampNumber(bottom + dy, top + safeMin, 1, bottom);
      return {
        x: left,
        y: top,
        w: nextRight - left,
        h: nextBottom - top,
      };
    }
  }
}

export function rectToPercentStyle(rect: NormalizedRect): {
  left: string;
  top: string;
  width: string;
  height: string;
} {
  const c = clampNormalizedRect(rect);
  return {
    left: `${(c.x * 100).toFixed(2)}%`,
    top: `${(c.y * 100).toFixed(2)}%`,
    width: `${(c.w * 100).toFixed(2)}%`,
    height: `${(c.h * 100).toFixed(2)}%`,
  };
}

export function updateCueText(
  cues: SubtitleCue[],
  index: number,
  text: string,
): SubtitleCue[] {
  if (index < 0 || index >= cues.length) {
    return cues;
  }
  return cues.map((cue, idx) => (idx === index ? { ...cue, text } : cue));
}

function rescaleWords(
  words: WordTiming[],
  oldStart: number,
  oldEnd: number,
  newStart: number,
  newEnd: number,
): WordTiming[] {
  if (words.length === 0) {
    return [];
  }
  const oldSpan = oldEnd - oldStart;
  const newSpan = newEnd - newStart;
  if (!Number.isFinite(oldSpan) || oldSpan <= 1e-6) {
    const step = newSpan / words.length;
    return words.map((w, i) => ({
      ...w,
      start_sec: newStart + step * i,
      end_sec: newStart + step * (i + 1),
    }));
  }

  return words.map((w) => {
    const relS = clampNumber((w.start_sec - oldStart) / oldSpan, 0, 1, 0);
    const relE = clampNumber((w.end_sec - oldStart) / oldSpan, relS, 1, relS);
    const s = newStart + relS * newSpan;
    const e = Math.max(s, newStart + relE * newSpan);
    return {
      ...w,
      start_sec: s,
      end_sec: e,
    };
  });
}

export function updateCueTiming(
  cues: SubtitleCue[],
  index: number,
  startSec: number,
  endSec: number,
): SubtitleCue[] {
  if (index < 0 || index >= cues.length) {
    return cues;
  }
  return cues.map((cue, idx) => {
    if (idx !== index) {
      return cue;
    }
    const nextStart = Number.isFinite(startSec)
      ? Math.max(0, startSec)
      : Math.max(0, cue.start_sec);
    const rawEnd = Number.isFinite(endSec)
      ? Math.max(0, endSec)
      : Math.max(nextStart + MIN_CUE_DURATION_SEC, cue.end_sec);
    const nextEnd = Math.max(nextStart + MIN_CUE_DURATION_SEC, rawEnd);

    return {
      ...cue,
      start_sec: nextStart,
      end_sec: nextEnd,
      words: rescaleWords(cue.words, cue.start_sec, cue.end_sec, nextStart, nextEnd),
    };
  });
}

export function addCue(
  cues: SubtitleCue[],
  afterIndex?: number,
  defaults?: Partial<SubtitleCue>,
): SubtitleCue[] {
  const hasValidAfter =
    afterIndex !== undefined &&
    Number.isInteger(afterIndex) &&
    afterIndex >= 0 &&
    afterIndex < cues.length;
  const insertAt = hasValidAfter ? afterIndex + 1 : cues.length;

  const prevEnd = insertAt > 0 && Number.isFinite(cues[insertAt - 1].end_sec)
    ? Math.max(0, cues[insertAt - 1].end_sec)
    : 0;

  const startSec =
    defaults?.start_sec !== undefined && Number.isFinite(defaults.start_sec)
      ? Math.max(0, defaults.start_sec)
      : prevEnd;

  const endSec =
    defaults?.end_sec !== undefined && Number.isFinite(defaults.end_sec)
      ? Math.max(startSec + MIN_CUE_DURATION_SEC, defaults.end_sec)
      : startSec + 1.5;

  const newCue: SubtitleCue = {
    start_sec: startSec,
    end_sec: endSec,
    text: defaults?.text ?? 'Teks baru',
    words: defaults?.words ? [...defaults.words] : [],
  };

  return [...cues.slice(0, insertAt), newCue, ...cues.slice(insertAt)];
}

export function deleteCue(cues: SubtitleCue[], index: number): SubtitleCue[] {
  if (index < 0 || index >= cues.length) {
    return cues;
  }
  return cues.filter((_, idx) => idx !== index);
}

export function sliceTimeFromVod(
  vodSec: number,
  actualSliceStartSec: number | null | undefined,
): number {
  const origin =
    actualSliceStartSec !== null &&
    actualSliceStartSec !== undefined &&
    Number.isFinite(actualSliceStartSec)
      ? Math.max(0, actualSliceStartSec)
      : 0;
  const safeVod = Number.isFinite(vodSec) ? vodSec : 0;
  return Math.max(0, safeVod - origin);
}

export function vodTimeFromSlice(
  sliceSec: number,
  actualSliceStartSec: number | null | undefined,
): number {
  const origin =
    actualSliceStartSec !== null &&
    actualSliceStartSec !== undefined &&
    Number.isFinite(actualSliceStartSec)
      ? Math.max(0, actualSliceStartSec)
      : 0;
  const safeSlice = Number.isFinite(sliceSec) ? Math.max(0, sliceSec) : 0;
  return origin + safeSlice;
}

function pad2(n: number): string {
  return n.toString().padStart(2, '0');
}

export function formatTimestamp(totalSec: number, includeDecimals: boolean = true): string {
  const safe = Number.isFinite(totalSec) ? Math.max(0, totalSec) : 0;
  if (includeDecimals) {
    const totalTenths = Math.round(safe * 10);
    const tenths = totalTenths % 10;
    const wholeSec = Math.floor(totalTenths / 10);
    const hours = Math.floor(wholeSec / 3600);
    const mins = Math.floor((wholeSec % 3600) / 60);
    const secs = wholeSec % 60;
    if (hours > 0) {
      return `${hours}:${pad2(mins)}:${pad2(secs)}.${tenths}`;
    }
    return `${pad2(mins)}:${pad2(secs)}.${tenths}`;
  }

  const wholeSec = Math.round(safe);
  const hours = Math.floor(wholeSec / 3600);
  const mins = Math.floor((wholeSec % 3600) / 60);
  const secs = wholeSec % 60;
  if (hours > 0) {
    return `${hours}:${pad2(mins)}:${pad2(secs)}`;
  }
  return `${pad2(mins)}:${pad2(secs)}`;
}

function parseSubMillisecondNanos(iso: string): number {
  const match = /\.([0-9]+)(?:Z|[+-][0-9]{2}:[0-9]{2})$/.exec(iso.trim());
  if (!match) return 0;
  const padded = match[1].padEnd(9, '0').slice(3, 9);
  const parsed = Number(padded);
  return Number.isFinite(parsed) ? parsed : 0;
}

export function isClipNewer(candidateClip: ClipRow, currentBest: ClipRow): boolean {
  const msA = Date.parse(candidateClip.created_at);
  const msB = Date.parse(currentBest.created_at);
  if (Number.isFinite(msA) && Number.isFinite(msB)) {
    if (msA !== msB) {
      return msA > msB;
    }
    const subA = parseSubMillisecondNanos(candidateClip.created_at);
    const subB = parseSubMillisecondNanos(currentBest.created_at);
    if (subA !== subB) {
      return subA > subB;
    }
    return false;
  }
  if (candidateClip.created_at !== currentBest.created_at) {
    return candidateClip.created_at > currentBest.created_at;
  }
  return false;
}

export function pickLatestClipForCandidate(
  clips: readonly ClipRow[],
  candidateId: string,
): ClipRow | null {
  let best: ClipRow | null = null;
  for (const clip of clips) {
    if (clip.candidate_id !== candidateId) continue;
    if (best === null || isClipNewer(clip, best)) {
      best = clip;
    }
  }
  return best;
}

export function buildLatestClipMap(clips: readonly ClipRow[]): Map<string, ClipRow> {
  const map = new Map<string, ClipRow>();
  for (const clip of clips) {
    const existing = map.get(clip.candidate_id);
    if (!existing || isClipNewer(clip, existing)) {
      map.set(clip.candidate_id, clip);
    }
  }
  return map;
}

function parseCreatedAtMs(iso: string | undefined): number | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : null;
}

function isJobAttemptLater(candidate: JobRow, current: JobRow): boolean {
  const msA = parseCreatedAtMs(candidate.created_at);
  const msB = parseCreatedAtMs(current.created_at);
  if (msA !== null && msB !== null) {
    if (msA !== msB) {
      return msA > msB;
    }
    const subA = parseSubMillisecondNanos(candidate.created_at);
    const subB = parseSubMillisecondNanos(current.created_at);
    if (subA !== subB) {
      return subA > subB;
    }
  }
  // SQLite returns jobs ASC (oldest-first), so equal timestamps resolve to the later item.
  return true;
}

export function mergeJobsWithLiveEvents(
  jobs: readonly JobRow[],
  liveEvents: Record<string, ProgressEvent>,
): JobRow[] {
  return jobs.map((job) => {
    const live = liveEvents[job.id];
    return live
      ? {
          ...job,
          job_type: live.job_type,
          status: live.status,
          progress_pct: live.progress_pct,
          stage_msg: live.stage_msg,
          error_msg: live.error_msg,
        }
      : job;
  });
}

export function pickLatestJobsByKey(jobs: readonly JobRow[]): JobRow[] {
  const latestByKey = new Map<string, JobRow>();
  for (const job of jobs) {
    const key = `${job.job_type}:${job.candidate_id ?? ''}`;
    const existing = latestByKey.get(key);
    if (!existing || isJobAttemptLater(job, existing)) {
      latestByKey.set(key, job);
    }
  }
  return Array.from(latestByKey.values());
}

export function pickLatestFailedJob(jobs: readonly JobRow[]): JobRow | null {
  const latest = pickLatestJobsByKey(jobs);
  let newestFailed: JobRow | null = null;
  for (const job of latest) {
    if (job.status !== 'failed') continue;
    if (!newestFailed || isJobAttemptLater(job, newestFailed)) {
      newestFailed = job;
    }
  }
  return newestFailed;
}

export interface ActiveKaraokeMatch {
  cue: SubtitleCue;
  cueIndex: number;
  activeWordIndex: number;
}

/**
 * Finds the active subtitle cue and gap-free active word index at `timeSec`.
 * Picks the latest matching cue when cues overlap and mirrors ASS monotonic
 * word windows (`starts[i] <= t < starts[i + 1]`).
 */
export function findActiveCueAndWord(
  cues: readonly SubtitleCue[],
  timeSec: number,
): ActiveKaraokeMatch | null {
  if (!Number.isFinite(timeSec) || cues.length === 0) {
    return null;
  }

  let matchedIdx = -1;
  for (let i = 0; i < cues.length; i++) {
    const c = cues[i];
    if (!Number.isFinite(c.start_sec) || !Number.isFinite(c.end_sec)) continue;
    if (timeSec >= c.start_sec && timeSec <= c.end_sec) {
      matchedIdx = i;
    }
  }

  if (matchedIdx < 0) {
    return null;
  }

  const cue = cues[matchedIdx];
  if (!cue.words || cue.words.length === 0) {
    return { cue, cueIndex: matchedIdx, activeWordIndex: -1 };
  }

  const starts: number[] = [Math.max(0, cue.start_sec)];
  for (let i = 1; i < cue.words.length; i++) {
    const prev = starts[i - 1];
    const raw = Number.isFinite(cue.words[i].start_sec) ? cue.words[i].start_sec : prev;
    starts.push(Math.min(cue.end_sec, Math.max(prev, raw)));
  }

  let activeWordIndex = 0;
  for (let i = 0; i < starts.length; i++) {
    const nextStart = i + 1 < starts.length ? starts[i + 1] : cue.end_sec + 1e-6;
    if (timeSec >= starts[i] && timeSec < nextStart) {
      activeWordIndex = i;
      break;
    }
    if (timeSec >= starts[i]) {
      activeWordIndex = i;
    }
  }

  return { cue, cueIndex: matchedIdx, activeWordIndex };
}

export function isCueInsideTrim(
  cue: SubtitleCue,
  relStart: number,
  relEnd: number,
): boolean {
  if (!Number.isFinite(cue.start_sec) || !Number.isFinite(cue.end_sec)) {
    return false;
  }
  return cue.end_sec > relStart + 0.05 && cue.start_sec < relEnd - 0.05;
}

export function computeVerticalGuideStyleAtCenter(
  sourceWidth: number,
  sourceHeight: number,
  centerXNorm: number = 0.5,
): { left: string; width: string } | null {
  if (
    !Number.isFinite(sourceWidth) ||
    !Number.isFinite(sourceHeight) ||
    sourceWidth <= 0 ||
    sourceHeight <= 0
  ) {
    return null;
  }
  const sourceAspect = sourceWidth / sourceHeight;
  const targetAspect = 9 / 16;
  if (sourceAspect <= targetAspect + 0.05) {
    return null;
  }
  const widthFrac = Math.min(1, targetAspect / sourceAspect);
  const safeCenter = clampNumber(centerXNorm, widthFrac * 0.5, 1 - widthFrac * 0.5, 0.5);
  const leftFrac = clampNumber(safeCenter - widthFrac * 0.5, 0, 1 - widthFrac, (1 - widthFrac) * 0.5);
  return {
    left: `${(leftFrac * 100).toFixed(2)}%`,
    width: `${(widthFrac * 100).toFixed(2)}%`,
  };
}

export function computeCenterVerticalGuideStyle(
  sourceWidth: number,
  sourceHeight: number,
): { left: string; width: string } | null {
  return computeVerticalGuideStyleAtCenter(sourceWidth, sourceHeight, 0.5);
}

/**
 * Computes the CSS `object-position` horizontal percentage (`0..100`) for `object-fit: cover`
 * so the visible crop window matches FFmpeg's `crop=w:h:x:y` centered on `centerXNorm`.
 */
export function computeCoverObjectPositionPercent(
  centerXNorm: number,
  sourceWidth: number,
  sourceHeight: number,
  targetAspect: number = 9 / 16,
): number {
  if (
    !Number.isFinite(sourceWidth) ||
    !Number.isFinite(sourceHeight) ||
    sourceWidth <= 0 ||
    sourceHeight <= 0 ||
    !Number.isFinite(targetAspect) ||
    targetAspect <= 0
  ) {
    return 50;
  }
  const cropWidthNorm = Math.min(1, (sourceHeight * targetAspect) / sourceWidth);
  const slack = 1 - cropWidthNorm;
  if (slack <= 1e-6) {
    return 50;
  }
  const safeCenter = clampNumber(centerXNorm, 0, 1, 0.5);
  const x0 = clampNumber(safeCenter - cropWidthNorm * 0.5, 0, slack, slack * 0.5);
  return (x0 / slack) * 100;
}

/**
 * Mirrors Rust `compute_pip_content_center_x` so bottom 2/3 Split-Screen content shifts away
 * from left/right PiP overlays identically in Studio preview and FFmpeg renders.
 */
export function computePipContentCenterX(
  facecam: NormalizedRect,
  sourceWidth: number,
  sourceHeight: number,
): number {
  if (
    !Number.isFinite(sourceWidth) ||
    !Number.isFinite(sourceHeight) ||
    sourceWidth <= 0 ||
    sourceHeight <= 0
  ) {
    return 0.5;
  }
  const gpWidthNorm = Math.min(1, (sourceHeight * (1080 / 1280)) / sourceWidth);
  const halfGp = gpWidthNorm * 0.5;
  if (halfGp >= 0.49) {
    return 0.5;
  }
  const fc = clampNormalizedRect(facecam);
  const fcCx = fc.x + fc.w * 0.5;
  const maxNudge = 0.14;
  if (fcCx < 0.42) {
    const fcRight = Math.min(1, fc.x + fc.w);
    const desired = fcRight + 0.01 + halfGp;
    return clampNumber(desired, 0.5, Math.min(0.5 + maxNudge, 1 - halfGp), 0.5);
  }
  if (fcCx > 0.58) {
    const fcLeft = Math.max(0, fc.x);
    const desired = fcLeft - 0.01 - halfGp;
    return clampNumber(desired, Math.max(0.5 - maxNudge, halfGp), 0.5, 0.5);
  }
  return 0.5;
}

export function findFaceShotAtTime(
  shots: readonly FaceShot[] | null | undefined,
  sliceTimeSec: number,
): FaceShot | null {
  if (!shots || shots.length === 0) {
    return null;
  }
  const t = Number.isFinite(sliceTimeSec) ? Math.max(0, sliceTimeSec) : 0;
  for (const shot of shots) {
    if (t >= shot.start_sec - 1e-4 && t <= shot.end_sec + 1e-4) {
      return shot;
    }
  }
  return t < shots[0].start_sec ? shots[0] : shots[shots.length - 1];
}

export type LiveFramingState =
  | { kind: 'passthrough_vertical'; badgeLabel: string }
  | { kind: 'blur'; badgeLabel: string }
  | { kind: 'face'; centerXNorm: number; badgeLabel: string }
  | {
      kind: 'split_pip';
      facecam: NormalizedRect;
      contentCenterXNorm: number;
      isManualFacecam: boolean;
      badgeLabel: string;
    }
  | {
      kind: 'split_dual';
      upper: NormalizedRect;
      lower: NormalizedRect;
      badgeLabel: string;
    };

/**
 * Resolves the active 9:16 visual framing state at `sliceTimeSec`, mirroring Rust
 * `resolve_plan_from_slice_analysis` 1:1 so Studio Pratinjau 9:16 matches final MP4 renders.
 */
export function resolveLiveFramingAtTime(
  layout: LayoutMode,
  manualFacecam: NormalizedRect | null,
  analysis: SliceFramingAnalysis | null | undefined,
  sliceTimeSec: number,
  sourceWidth: number,
  sourceHeight: number,
): LiveFramingState {
  const safeW = sourceWidth > 0 ? sourceWidth : analysis?.source_width ?? 1920;
  const safeH = sourceHeight > 0 ? sourceHeight : analysis?.source_height ?? 1080;
  const aspect = safeH > 0 ? safeW / safeH : 16 / 9;

  if (layout === 'blur') {
    return { kind: 'blur', badgeLabel: 'Blur Fit' };
  }
  if (layout === 'passthrough_vertical' || aspect <= 0.65) {
    return { kind: 'passthrough_vertical', badgeLabel: 'Vertikal 9:16' };
  }
  if (aspect <= 1.2 && (layout === 'auto' || layout === 'face')) {
    return { kind: 'blur', badgeLabel: 'Auto: Blur (Rasio Kotak)' };
  }

  if (layout === 'split') {
    if (manualFacecam) {
      const clamped = clampNormalizedRect(manualFacecam);
      return {
        kind: 'split_pip',
        facecam: clamped,
        contentCenterXNorm: computePipContentCenterX(clamped, safeW, safeH),
        isManualFacecam: true,
        badgeLabel: 'Split: Facecam Manual',
      };
    }
    if (analysis?.detected_pip_facecam) {
      const clamped = clampNormalizedRect(analysis.detected_pip_facecam);
      return {
        kind: 'split_pip',
        facecam: clamped,
        contentCenterXNorm: Number.isFinite(analysis.pip_content_center_x_norm)
          ? analysis.pip_content_center_x_norm
          : computePipContentCenterX(clamped, safeW, safeH),
        isManualFacecam: false,
        badgeLabel: 'Split: Facecam Pojok (Auto)',
      };
    }
    if (analysis?.detected_dual_speaker) {
      return {
        kind: 'split_dual',
        upper: clampNormalizedRect(analysis.detected_dual_speaker.upper),
        lower: clampNormalizedRect(analysis.detected_dual_speaker.lower),
        badgeLabel: 'Split: Podcast 2-Orang (50:50)',
      };
    }
    if (analysis) {
      const shot = findFaceShotAtTime(analysis.face_tracking_shots, sliceTimeSec);
      if (shot && shot.crop_center_x_norm !== null) {
        return {
          kind: 'face',
          centerXNorm: shot.crop_center_x_norm,
          badgeLabel: 'Split: 1 Pembicara (Auto Face)',
        };
      }
      return { kind: 'blur', badgeLabel: 'Split: Blur (Tanpa Facecam)' };
    }
    return {
      kind: 'split_pip',
      facecam: DEFAULT_FACECAM_RECT,
      contentCenterXNorm: 0.5,
      isManualFacecam: false,
      badgeLabel: 'Split: Menganalisis...',
    };
  }

  if (layout === 'auto') {
    if (analysis?.detected_pip_facecam) {
      const chosen = clampNormalizedRect(manualFacecam ?? analysis.detected_pip_facecam);
      return {
        kind: 'split_pip',
        facecam: chosen,
        contentCenterXNorm: computePipContentCenterX(chosen, safeW, safeH),
        isManualFacecam: manualFacecam !== null,
        badgeLabel: 'Auto: Split Facecam',
      };
    }
    if (analysis) {
      const shot = findFaceShotAtTime(analysis.auto_hybrid_shots, sliceTimeSec);
      if (shot && shot.crop_center_x_norm !== null) {
        return {
          kind: 'face',
          centerXNorm: shot.crop_center_x_norm,
          badgeLabel: 'Auto: Lacak Pembicara',
        };
      }
      return { kind: 'blur', badgeLabel: 'Auto: Blur (Shot Grup/Lebar)' };
    }
    return { kind: 'face', centerXNorm: 0.5, badgeLabel: 'Auto: Menganalisis Wajah...' };
  }

  // Explicit `face`
  if (analysis) {
    const shot = findFaceShotAtTime(analysis.face_tracking_shots, sliceTimeSec);
    if (shot && shot.crop_center_x_norm !== null) {
      return {
        kind: 'face',
        centerXNorm: shot.crop_center_x_norm,
        badgeLabel: 'Face Tracking: Aktif',
      };
    }
    return { kind: 'blur', badgeLabel: 'Face Tracking: Tanpa Wajah' };
  }
  return { kind: 'face', centerXNorm: 0.5, badgeLabel: 'Face Tracking: Menganalisis...' };
}

/**
 * Returns `true` when `job` is a low-priority background prewarm still waiting in the queue,
 * so clicking that candidate in Studio promotes it ahead of other queued prewarms.
 */
export function isQueuedBackgroundPrewarm(job: JobRow | null | undefined): boolean {
  if (!job || job.job_type !== 'prepare' || job.status !== 'queued') {
    return false;
  }
  const msg = job.stage_msg.trim().toLowerCase();
  return msg === 'prewarm' || msg.includes('latar belakang');
}

/**
 * Combines clip title, caption body, and deduplicated `#hashtag` tokens cleanly
 * while respecting TikTok's 2,200-character caption limit.
 */
export function composeTikTokCaption(
  title: string,
  caption: string,
  hashtags: readonly string[],
  maxChars: number = 2200,
): string {
  const limit = Number.isFinite(maxChars) && maxChars > 0 ? Math.floor(maxChars) : 2200;
  const cleanTitle = title.trim();
  const cleanCaption = caption.trim();

  const seenTags = new Set<string>();
  const normalizedTags: string[] = [];
  for (const raw of hashtags) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const tag = trimmed.startsWith('#') ? trimmed : `#${trimmed}`;
    const key = tag.toLowerCase();
    if (seenTags.has(key)) continue;
    seenTags.add(key);
    normalizedTags.push(tag);
  }

  const parts: string[] = [];
  if (cleanTitle && !cleanCaption.toLowerCase().includes(cleanTitle.toLowerCase())) {
    parts.push(cleanTitle);
  }
  if (cleanCaption) {
    parts.push(cleanCaption);
  }

  const tagBlock = normalizedTags.join(' ');
  const body = parts.join('\n');

  if (!body) {
    return tagBlock.slice(0, limit);
  }
  if (!tagBlock) {
    return body.slice(0, limit);
  }
  const combined = `${body}\n\n${tagBlock}`;
  if (combined.length <= limit) {
    return combined;
  }
  // Reserve space for hashtags if possible, truncating the prose body cleanly.
  if (tagBlock.length + 2 < limit) {
    const allowedBody = limit - tagBlock.length - 2;
    const truncatedBody = allowedBody > 3
      ? `${body.slice(0, allowedBody - 1).trimEnd()}…`
      : body.slice(0, allowedBody);
    return `${truncatedBody}\n\n${tagBlock}`;
  }
  return combined.slice(0, limit);
}

/**
 * Picks the most recent `SocialUploadRow` belonging to `candidateId`.
 */
export function pickLatestUploadForCandidate(
  uploads: readonly SocialUploadRow[] | undefined,
  candidateId: string,
): SocialUploadRow | null {
  if (!uploads || uploads.length === 0) {
    return null;
  }
  let best: SocialUploadRow | null = null;
  for (const u of uploads) {
    if (u.candidate_id !== candidateId) continue;
    if (!best) {
      best = u;
      continue;
    }
    const msA = Date.parse(u.created_at);
    const msB = Date.parse(best.created_at);
    if (Number.isFinite(msA) && Number.isFinite(msB) && msA !== msB) {
      if (msA > msB) best = u;
    } else if (u.created_at > best.created_at) {
      best = u;
    }
  }
  return best;
}
