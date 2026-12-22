import { describe, expect, it } from 'vitest';
import type {
  ClipRow,
  JobRow,
  JobStatus,
  JobType,
  NormalizedRect,
  SliceFramingAnalysis,
  SocialUploadRow,
  SubtitleCue,
} from '../types';
import {
  DEFAULT_FACECAM_RECT,
  MIN_FACECAM_SIZE,
  addCue,
  applyRectDrag,
  applyRectResize,
  buildLatestClipMap,
  clampNormalizedRect,
  composeTikTokCaption,
  computeCenterVerticalGuideStyle,
  computeCoverObjectPositionPercent,
  computePipContentCenterX,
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
} from './studioMath';

describe('Normalized facecam rectangle math', () => {
  it('exposes expected constants', () => {
    expect(MIN_FACECAM_SIZE).toBe(0.08);
    expect(DEFAULT_FACECAM_RECT).toEqual({ x: 0.02, y: 0.02, w: 0.28, h: 0.28 });
  });

  it('clamps bounds to [0, 1] and enforces minimum size 0.08', () => {
    expect(clampNormalizedRect({ x: -0.2, y: -0.1, w: 0.03, h: 0.02 })).toEqual({
      x: 0,
      y: 0,
      w: 0.08,
      h: 0.08,
    });

    const pushed = clampNormalizedRect({ x: 0.9, y: 0.85, w: 0.3, h: 0.3 });
    expect(pushed.w).toBeCloseTo(0.3, 6);
    expect(pushed.h).toBeCloseTo(0.3, 6);
    expect(pushed.x).toBeCloseTo(0.7, 6);
    expect(pushed.y).toBeCloseTo(0.7, 6);
    expect(pushed.x + pushed.w).toBeLessThanOrEqual(1);
    expect(pushed.y + pushed.h).toBeLessThanOrEqual(1);

    const oversized = clampNormalizedRect({ x: 0.5, y: 0.5, w: 1.5, h: 1.4 });
    expect(oversized).toEqual({ x: 0, y: 0, w: 1, h: 1 });

    const nonFinite = clampNormalizedRect({
      x: Number.NaN,
      y: Number.POSITIVE_INFINITY,
      w: Number.NaN,
      h: -5,
    });
    expect(nonFinite.x).toBe(0);
    expect(nonFinite.y).toBe(0);
    expect(nonFinite.w).toBeGreaterThanOrEqual(0.08);
    expect(nonFinite.h).toBeGreaterThanOrEqual(0.08);
  });

  it('drags without changing dimensions and stops at edges', () => {
    const start: NormalizedRect = { x: 0.7, y: 0.1, w: 0.25, h: 0.3 };

    const moved = applyRectDrag(start, -0.2, 0.15);
    expect(moved.x).toBeCloseTo(0.5, 6);
    expect(moved.y).toBeCloseTo(0.25, 6);
    expect(moved.w).toBeCloseTo(0.25, 6);
    expect(moved.h).toBeCloseTo(0.3, 6);

    const clampedRightBottom = applyRectDrag(start, 0.5, 0.9);
    expect(clampedRightBottom.x).toBeCloseTo(0.75, 6);
    expect(clampedRightBottom.y).toBeCloseTo(0.7, 6);
    expect(clampedRightBottom.w).toBeCloseTo(0.25, 6);
    expect(clampedRightBottom.h).toBeCloseTo(0.3, 6);

    const clampedTopLeft = applyRectDrag(start, -1.5, -1.5);
    expect(clampedTopLeft.x).toBe(0);
    expect(clampedTopLeft.y).toBe(0);
    expect(clampedTopLeft.w).toBeCloseTo(0.25, 6);
    expect(clampedTopLeft.h).toBeCloseTo(0.3, 6);
  });

  it('resizes from all four corners while anchoring opposite corner and honoring bounds', () => {
    const base: NormalizedRect = { x: 0.2, y: 0.2, w: 0.3, h: 0.3 };

    // South-East: anchors top-left (0.2, 0.2)
    const seGrow = applyRectResize(base, 'se', 0.8, 0.9);
    expect(seGrow.x).toBeCloseTo(0.2, 6);
    expect(seGrow.y).toBeCloseTo(0.2, 6);
    expect(seGrow.w).toBeCloseTo(0.8, 6);
    expect(seGrow.h).toBeCloseTo(0.8, 6);

    const seMin = applyRectResize(base, 'se', -0.5, -0.5);
    expect(seMin.x).toBeCloseTo(0.2, 6);
    expect(seMin.y).toBeCloseTo(0.2, 6);
    expect(seMin.w).toBeCloseTo(0.08, 6);
    expect(seMin.h).toBeCloseTo(0.08, 6);

    // North-West: anchors bottom-right (0.5, 0.5)
    const nwClamp = applyRectResize(base, 'nw', -0.5, -0.5);
    expect(nwClamp.x).toBe(0);
    expect(nwClamp.y).toBe(0);
    expect(nwClamp.w).toBeCloseTo(0.5, 6);
    expect(nwClamp.h).toBeCloseTo(0.5, 6);

    const nwMin = applyRectResize(base, 'nw', 0.4, 0.4);
    expect(nwMin.x + nwMin.w).toBeCloseTo(0.5, 6);
    expect(nwMin.y + nwMin.h).toBeCloseTo(0.5, 6);
    expect(nwMin.w).toBeCloseTo(0.08, 6);
    expect(nwMin.h).toBeCloseTo(0.08, 6);

    // North-East: anchors bottom-left (x=0.2, bottom=0.5)
    const ne = applyRectResize(base, 'ne', 0.1, -0.05);
    expect(ne.x).toBeCloseTo(0.2, 6);
    expect(ne.y).toBeCloseTo(0.15, 6);
    expect(ne.w).toBeCloseTo(0.4, 6);
    expect(ne.h).toBeCloseTo(0.35, 6);

    // South-West: anchors top-right (right=0.5, y=0.2)
    const sw = applyRectResize(base, 'sw', -0.1, 0.2);
    expect(sw.x).toBeCloseTo(0.1, 6);
    expect(sw.y).toBeCloseTo(0.2, 6);
    expect(sw.w).toBeCloseTo(0.4, 6);
    expect(sw.h).toBeCloseTo(0.5, 6);
  });

  it('converts normalized rect to percentage CSS style strings', () => {
    const style = rectToPercentStyle({ x: 0.25, y: 0.1, w: 0.5, h: 0.35 });
    expect(style).toEqual({
      left: '25.00%',
      top: '10.00%',
      width: '50.00%',
      height: '35.00%',
    });
  });
});

describe('Subtitle cue editing state transitions', () => {
  const sampleCues: SubtitleCue[] = [
    {
      start_sec: 15.0,
      end_sec: 17.0,
      text: 'halo guys',
      words: [
        { word: 'halo', start_sec: 15.0, end_sec: 15.8 },
        { word: 'guys', start_sec: 16.0, end_sec: 17.0 },
      ],
    },
    {
      start_sec: 17.5,
      end_sec: 19.5,
      text: 'clutch gila',
      words: [
        { word: 'clutch', start_sec: 17.5, end_sec: 18.4 },
        { word: 'gila', start_sec: 18.5, end_sec: 19.5 },
      ],
    },
  ];

  it('updates cue text immutably', () => {
    const next = updateCueText(sampleCues, 1, 'momen gila banget');
    expect(next).not.toBe(sampleCues);
    expect(next[1].text).toBe('momen gila banget');
    expect(sampleCues[1].text).toBe('clutch gila');

    const outOfRange = updateCueText(sampleCues, 99, 'ignored');
    expect(outOfRange).toEqual(sampleCues);
  });

  it('updates cue timing with non-negative bounds and scales word timings', () => {
    const shifted = updateCueTiming(sampleCues, 0, 16.0, 20.0);
    expect(shifted[0].start_sec).toBeCloseTo(16.0, 6);
    expect(shifted[0].end_sec).toBeCloseTo(20.0, 6);
    expect(shifted[0].words[0].start_sec).toBeCloseTo(16.0, 6);
    expect(shifted[0].words[1].end_sec).toBeCloseTo(20.0, 6);
    expect(sampleCues[0].start_sec).toBe(15.0);

    // Enforces start >= 0 and end >= start + 0.05
    const clamped = updateCueTiming(sampleCues, 0, -2.0, -5.0);
    expect(clamped[0].start_sec).toBe(0);
    expect(clamped[0].end_sec).toBeGreaterThanOrEqual(0.05);
  });

  it('adds and deletes cues cleanly', () => {
    const fromEmpty = addCue([]);
    expect(fromEmpty).toHaveLength(1);
    expect(fromEmpty[0].start_sec).toBe(0);
    expect(fromEmpty[0].end_sec).toBeGreaterThan(0);

    const insertedAfterFirst = addCue(sampleCues, 0, { text: 'jeda sebentar' });
    expect(insertedAfterFirst).toHaveLength(3);
    expect(insertedAfterFirst[1].text).toBe('jeda sebentar');
    expect(insertedAfterFirst[1].start_sec).toBeCloseTo(17.0, 6);

    const appended = addCue(sampleCues);
    expect(appended).toHaveLength(3);
    expect(appended[2].start_sec).toBeCloseTo(19.5, 6);

    const deleted = deleteCue(insertedAfterFirst, 1);
    expect(deleted).toHaveLength(2);
    expect(deleted.map((c) => c.text)).toEqual(['halo guys', 'clutch gila']);

    const unchanged = deleteCue(sampleCues, -1);
    expect(unchanged).toEqual(sampleCues);
  });
});

describe('VOD <-> slice timeline coordinate conversions', () => {
  it('converts between VOD seconds and slice seconds with GOP keyframe offset', () => {
    const actualSliceStart = 104.25;
    const vodStart = 120.5;

    const sliceSec = sliceTimeFromVod(vodStart, actualSliceStart);
    expect(sliceSec).toBeCloseTo(16.25, 6);
    expect(vodTimeFromSlice(sliceSec, actualSliceStart)).toBeCloseTo(vodStart, 6);

    expect(sliceTimeFromVod(90.0, actualSliceStart)).toBe(0);
    expect(sliceTimeFromVod(12.0, null)).toBeCloseTo(12.0, 6);
    expect(vodTimeFromSlice(12.0, undefined)).toBeCloseTo(12.0, 6);
    expect(vodTimeFromSlice(-3.0, actualSliceStart)).toBeCloseTo(actualSliceStart, 6);
  });

  it('formats timestamps clearly for studio controls', () => {
    expect(formatTimestamp(0)).toBe('00:00.0');
    expect(formatTimestamp(65.4)).toBe('01:05.4');
    expect(formatTimestamp(3661.2)).toBe('1:01:01.2');
    expect(formatTimestamp(65.4, false)).toBe('01:05');
    expect(formatTimestamp(-4)).toBe('00:00.0');
  });
});

function makeClip(id: string, candidateId: string, createdAt: string): ClipRow {
  return {
    id,
    candidate_id: candidateId,
    project_id: 'proj-1',
    output_mp4_path: `data/clips/${id}.mp4`,
    duration_sec: 30,
    layout_used: 'split',
    file_size_bytes: 1_000_000,
    render_ms: 2500,
    created_at: createdAt,
  };
}

describe('Latest rendered clip selection (newest wins)', () => {
  it('picks newest clip when array is ordered DESC like SQLite list_clips_for_project', () => {
    const newest = makeClip('clip-newest', 'cand-1', '2026-12-06T12:05:00.000000000Z');
    const middle = makeClip('clip-middle', 'cand-1', '2026-12-06T12:03:00.000000000Z');
    const oldest = makeClip('clip-oldest', 'cand-1', '2026-12-06T12:00:00.000000000Z');

    const descOrdered = [newest, middle, oldest];
    expect(pickLatestClipForCandidate(descOrdered, 'cand-1')?.id).toBe('clip-newest');
    expect(pickLatestClipForCandidate(descOrdered, 'cand-missing')).toBeNull();

    const map = buildLatestClipMap(descOrdered);
    expect(map.get('cand-1')?.id).toBe('clip-newest');
  });

  it('picks newest clip regardless of array ordering and handles nanosecond ties', () => {
    const older = makeClip('clip-1', 'cand-1', '2026-12-06T12:00:00.123000000Z');
    const newerSameMs = makeClip('clip-2', 'cand-1', '2026-12-06T12:00:00.123999999Z');
    const otherCandOld = makeClip('clip-3', 'cand-2', '2026-12-06T11:50:00Z');
    const otherCandNew = makeClip('clip-4', 'cand-2', '2026-12-06T12:10:00Z');

    const mixed = [older, otherCandOld, newerSameMs, otherCandNew];
    expect(pickLatestClipForCandidate(mixed, 'cand-1')?.id).toBe('clip-2');
    expect(pickLatestClipForCandidate(mixed, 'cand-2')?.id).toBe('clip-4');

    const map = buildLatestClipMap(mixed);
    expect(map.get('cand-1')?.id).toBe('clip-2');
    expect(map.get('cand-2')?.id).toBe('clip-4');

    // Equal timestamps preserve first entry (SQLite rowid DESC tiebreaker)
    const tieFirst = makeClip('clip-desc-1', 'cand-3', '2026-12-06T12:00:00.000000000Z');
    const tieSecond = makeClip('clip-desc-2', 'cand-3', '2026-12-06T12:00:00.000000000Z');
    expect(pickLatestClipForCandidate([tieFirst, tieSecond], 'cand-3')?.id).toBe('clip-desc-1');
  });
});

function makeJob(
  id: string,
  jobType: JobType,
  candidateId: string | null,
  status: JobStatus,
  createdAt: string,
  errorMsg: string | null = null,
): JobRow {
  return {
    id,
    project_id: 'proj-1',
    candidate_id: candidateId,
    job_type: jobType,
    status,
    progress_pct: status === 'done' || status === 'failed' ? 100 : 25,
    stage_msg: status,
    attempts: 1,
    error_msg: errorMsg,
    created_at: createdAt,
    updated_at: createdAt,
  };
}

describe('Latest job attempt status (clears stale failed banners after retry)', () => {
  it('clears failed banner when subsequent retry succeeds ([failed, done])', () => {
    const jobs = [
      makeJob('j1', 'prepare', 'cand-1', 'failed', '2026-12-06T12:00:00Z', 'missing api key'),
      makeJob('j2', 'prepare', 'cand-1', 'done', '2026-12-06T12:01:00Z', null),
    ];

    const latest = pickLatestJobsByKey(jobs);
    expect(latest).toHaveLength(1);
    expect(latest[0].id).toBe('j2');
    expect(latest[0].status).toBe('done');
    expect(pickLatestFailedJob(jobs)).toBeNull();
  });

  it('shows the latest error message when retry also fails ([failed_1, failed_2])', () => {
    const jobs = [
      makeJob('j1', 'discover', null, 'failed', '2026-12-06T12:00:00Z', 'old error 1'),
      makeJob('j2', 'discover', null, 'failed', '2026-12-06T12:02:00Z', 'new error 2'),
    ];

    const failed = pickLatestFailedJob(jobs);
    expect(failed?.id).toBe('j2');
    expect(failed?.error_msg).toBe('new error 2');
  });

  it('clears failed banner while a retry is running or queued ([failed, running])', () => {
    const runningRetry = [
      makeJob('j1', 'render', 'cand-1', 'failed', '2026-12-06T12:00:00Z', 'ffmpeg failed'),
      makeJob('j2', 'render', 'cand-1', 'running', '2026-12-06T12:03:00Z', null),
    ];
    expect(pickLatestFailedJob(runningRetry)).toBeNull();

    const queuedRetry = [
      makeJob('j1', 'prepare', 'cand-1', 'failed', '2026-12-06T12:00:00Z', 'quota'),
      makeJob('j2', 'prepare', 'cand-1', 'queued', '2026-12-06T12:00:00Z', null),
    ];
    expect(pickLatestFailedJob(queuedRetry)).toBeNull();
  });

  it('tracks job_type + candidate_id independently and merges live SSE overrides', () => {
    const jobs = [
      makeJob('j1', 'prepare', 'cand-1', 'failed', '2026-12-06T12:00:00Z', 'cand-1 err'),
      makeJob('j2', 'prepare', 'cand-1', 'done', '2026-12-06T12:01:00Z', null),
      makeJob('j3', 'render', 'cand-2', 'failed', '2026-12-06T12:02:00Z', 'cand-2 render err'),
    ];
    expect(pickLatestFailedJob(jobs)?.id).toBe('j3');

    const merged = mergeJobsWithLiveEvents(jobs, {
      j3: {
        job_id: 'j3',
        project_id: 'proj-1',
        candidate_id: 'cand-2',
        job_type: 'render',
        status: 'done',
        progress_pct: 100,
        stage_msg: 'Rendered clip',
        error_msg: null,
      },
    });
    expect(pickLatestFailedJob(merged)).toBeNull();
  });
});

describe('60fps karaoke lookup, trim cue bounds, and 9:16 guide geometry', () => {
  it('picks latest overlapping cue and matches gap-free monotonic word windows like ASS', () => {
    const cues: SubtitleCue[] = [
      {
        start_sec: 0.0,
        end_sec: 3.5,
        text: 'Old bloated',
        words: [
          { word: 'Old', start_sec: 0.0, end_sec: 0.4 },
          { word: 'bloated', start_sec: 0.4, end_sec: 3.5 },
        ],
      },
      {
        start_sec: 1.0,
        end_sec: 2.2,
        text: 'New crisp cue',
        words: [
          { word: 'New', start_sec: 1.0, end_sec: 1.3 },
          { word: 'crisp', start_sec: 1.5, end_sec: 1.8 },
          { word: 'cue', start_sec: 1.8, end_sec: 2.2 },
        ],
      },
    ];

    // At t = 1.40s (in the small gap between "New" 1.3 and "crisp" 1.5),
    // must pick the newer cue (#1) and keep word 0 ("New") highlighted gap-free
    const midGap = findActiveCueAndWord(cues, 1.4);
    expect(midGap?.cueIndex).toBe(1);
    expect(midGap?.cue.text).toBe('New crisp cue');
    expect(midGap?.activeWordIndex).toBe(0);

    const onSecondWord = findActiveCueAndWord(cues, 1.55);
    expect(onSecondWord?.cueIndex).toBe(1);
    expect(onSecondWord?.activeWordIndex).toBe(1);

    const onLastWord = findActiveCueAndWord(cues, 2.0);
    expect(onLastWord?.cueIndex).toBe(1);
    expect(onLastWord?.activeWordIndex).toBe(2);

    expect(findActiveCueAndWord(cues, 4.0)).toBeNull();
  });

  it('identifies cues inside vs outside the active trim range', () => {
    const cueBefore: SubtitleCue = { start_sec: 1.0, end_sec: 4.0, text: 'pre', words: [] };
    const cueInside: SubtitleCue = { start_sec: 8.5, end_sec: 10.2, text: 'in', words: [] };
    const cueAfter: SubtitleCue = { start_sec: 44.0, end_sec: 46.0, text: 'post', words: [] };

    expect(isCueInsideTrim(cueBefore, 8.0, 43.0)).toBe(false);
    expect(isCueInsideTrim(cueInside, 8.0, 43.0)).toBe(true);
    expect(isCueInsideTrim(cueAfter, 8.0, 43.0)).toBe(false);
  });

  it('computes centered 9:16 crop guide percentages for landscape sources and null for vertical', () => {
    const guide16x9 = computeCenterVerticalGuideStyle(1920, 1080);
    expect(guide16x9).toEqual({ left: '34.18%', width: '31.64%' });

    expect(computeCenterVerticalGuideStyle(1080, 1920)).toBeNull();
    expect(computeCenterVerticalGuideStyle(0, 0)).toBeNull();
  });

  it('detects queued background prewarm jobs so clicking promotes them ahead of other prewarms', () => {
    const queuedPrewarmDb: JobRow = {
      ...makeJob('jp1', 'prepare', 'cand-3', 'queued', '2026-12-07T00:00:00Z'),
      stage_msg: 'prewarm',
    };
    const queuedPrewarmSse: JobRow = {
      ...makeJob('jp2', 'prepare', 'cand-3', 'queued', '2026-12-07T00:00:00Z'),
      stage_msg: 'Menyiapkan preview otomatis di latar belakang...',
    };
    const queuedInteractive: JobRow = {
      ...makeJob('jp3', 'prepare', 'cand-3', 'queued', '2026-12-07T00:00:00Z'),
      stage_msg: 'Queued for studio preparation',
    };
    const runningPrewarm: JobRow = {
      ...makeJob('jp4', 'prepare', 'cand-3', 'running', '2026-12-07T00:00:00Z'),
      stage_msg: 'prewarm',
    };

    expect(isQueuedBackgroundPrewarm(queuedPrewarmDb)).toBe(true);
    expect(isQueuedBackgroundPrewarm(queuedPrewarmSse)).toBe(true);
    expect(isQueuedBackgroundPrewarm(queuedInteractive)).toBe(false);
    expect(isQueuedBackgroundPrewarm(runningPrewarm)).toBe(false);
    expect(isQueuedBackgroundPrewarm(null)).toBe(false);
  });
});

describe('Live 9:16 framing parity math (cover object-position, PiP shift, Dual Speaker & Auto hybrid)', () => {
  it('computes exact CSS object-position percentage matching FFmpeg 9:16 crop window', () => {
    // On 1920x1080, 9:16 crop width = 81/256 = 0.31640625, half = 0.158203125, slack = 0.68359375
    // Center 0.5 -> 50%, left edge 0.1582 -> 0%, right edge 0.8418 -> 100%
    expect(computeCoverObjectPositionPercent(0.5, 1920, 1080, 9 / 16)).toBeCloseTo(50, 4);
    expect(computeCoverObjectPositionPercent(0.15, 1920, 1080, 9 / 16)).toBeCloseTo(0, 4);
    expect(computeCoverObjectPositionPercent(0.85, 1920, 1080, 9 / 16)).toBeCloseTo(100, 4);

    // Speaker at cx = 0.28 -> x0 = 0.28 - 0.158203125 = 0.121796875 -> 17.817%
    expect(computeCoverObjectPositionPercent(0.28, 1920, 1080, 9 / 16)).toBeCloseTo(17.817, 2);

    const leftGuide = computeVerticalGuideStyleAtCenter(1920, 1080, 0.28);
    expect(leftGuide).toEqual({ left: '12.18%', width: '31.64%' });
  });

  it('shifts bottom 2/3 content away from left or right PiP facecams', () => {
    const leftPip: NormalizedRect = { x: 0.0, y: 0.54, w: 0.28, h: 0.26 };
    expect(computePipContentCenterX(leftPip, 1920, 1080)).toBeGreaterThan(0.5);

    const rightPip: NormalizedRect = { x: 0.72, y: 0.54, w: 0.28, h: 0.26 };
    expect(computePipContentCenterX(rightPip, 1920, 1080)).toBeLessThan(0.5);
  });

  it('resolves Auto hybrid, explicit Face Tracking, PiP Split, and Podcast Dual-Speaker Split accurately', () => {
    const podcastAnalysis: SliceFramingAnalysis = {
      source_width: 1920,
      source_height: 1080,
      slice_duration_sec: 12,
      auto_recommended_layout: 'face',
      detected_pip_facecam: null,
      pip_content_center_x_norm: 0.5,
      detected_dual_speaker: {
        upper: { x: 0.04, y: 0.08, w: 0.42, h: 0.66 },
        lower: { x: 0.54, y: 0.08, w: 0.42, h: 0.66 },
      },
      face_tracking_shots: [
        { start_sec: 0, end_sec: 4, crop_center_x_norm: 0.28 },
        { start_sec: 4, end_sec: 8, crop_center_x_norm: 0.68 },
        { start_sec: 8, end_sec: 12, crop_center_x_norm: 0.35 },
      ],
      auto_hybrid_shots: [
        { start_sec: 0, end_sec: 4, crop_center_x_norm: 0.28 },
        { start_sec: 4, end_sec: 8, crop_center_x_norm: 0.68 },
        { start_sec: 8, end_sec: 12, crop_center_x_norm: null },
      ],
    };

    // Auto tracks left speaker at t=2, right at t=6, and switches to Blur on wide 4-person cut at t=10
    expect(resolveLiveFramingAtTime('auto', null, podcastAnalysis, 2, 1920, 1080)).toMatchObject({
      kind: 'face',
      centerXNorm: 0.28,
    });
    expect(resolveLiveFramingAtTime('auto', null, podcastAnalysis, 6, 1920, 1080)).toMatchObject({
      kind: 'face',
      centerXNorm: 0.68,
    });
    expect(resolveLiveFramingAtTime('auto', null, podcastAnalysis, 10, 1920, 1080)).toMatchObject({
      kind: 'blur',
    });

    // Explicit Face Tracking stays locked on active speaker even at t=10
    expect(resolveLiveFramingAtTime('face', null, podcastAnalysis, 10, 1920, 1080)).toMatchObject({
      kind: 'face',
      centerXNorm: 0.35,
    });

    // Split on 2-person podcast without manual rect -> Podcast 50:50 Dual-Speaker Split
    expect(resolveLiveFramingAtTime('split', null, podcastAnalysis, 2, 1920, 1080)).toMatchObject({
      kind: 'split_dual',
      upper: { x: 0.04, y: 0.08, w: 0.42, h: 0.66 },
      lower: { x: 0.54, y: 0.08, w: 0.42, h: 0.66 },
    });

    // Manual facecam override always takes precedence in Split mode
    const manual: NormalizedRect = { x: 0.7, y: 0.65, w: 0.26, h: 0.28 };
    const manualSplit = resolveLiveFramingAtTime('split', manual, podcastAnalysis, 2, 1920, 1080);
    expect(manualSplit.kind).toBe('split_pip');
    if (manualSplit.kind === 'split_pip') {
      expect(manualSplit.facecam).toEqual(manual);
      expect(manualSplit.contentCenterXNorm).toBeLessThan(0.5);
    }

    // Stream with detected bottom-left PiP -> Auto automatically uses Split PiP
    const pipAnalysis: SliceFramingAnalysis = {
      ...podcastAnalysis,
      auto_recommended_layout: 'split',
      detected_pip_facecam: { x: 0, y: 0.54, w: 0.28, h: 0.26 },
      pip_content_center_x_norm: 0.54,
      detected_dual_speaker: null,
    };
    expect(resolveLiveFramingAtTime('auto', null, pipAnalysis, 2, 1920, 1080)).toMatchObject({
      kind: 'split_pip',
      facecam: { x: 0, y: 0.54, w: 0.28, h: 0.26 },
    });
  });
});

describe('TikTok caption composer and upload selection', () => {
  it('combines title, caption, deduplicated hashtags, and truncates safely within limit', () => {
    expect(
      composeTikTokCaption('Clutch Gila!', 'Tonton sampai akhir', ['#gaming', 'Gaming', 'fyp']),
    ).toBe('Clutch Gila!\nTonton sampai akhir\n\n#gaming #fyp');

    // Does not duplicate title when already inside caption
    expect(composeTikTokCaption('Clutch Gila', 'Momen Clutch Gila di ronde 12', ['#fyp'])).toBe(
      'Momen Clutch Gila di ronde 12\n\n#fyp',
    );

    const longBody = 'a'.repeat(2500);
    const truncated = composeTikTokCaption('Judul', longBody, ['#shorts', '#tiktok'], 2200);
    expect(truncated.length).toBeLessThanOrEqual(2200);
    expect(truncated.endsWith('#shorts #tiktok')).toBe(true);
  });

  it('picks latest upload row for candidate', () => {
    const base: SocialUploadRow = {
      id: 'u1',
      project_id: 'p1',
      candidate_id: 'c1',
      clip_id: null,
      account_id: 'a1',
      platform: 'tiktok',
      mode: 'inbox',
      status: 'uploading',
      caption: 'cap',
      privacy_level: null,
      disable_comment: false,
      disable_duet: false,
      disable_stitch: false,
      publish_id: null,
      progress_pct: 50,
      stage_msg: 'up',
      error_msg: null,
      created_at: '2026-12-20T05:00:00Z',
      updated_at: '2026-12-20T05:00:00Z',
    };
    const newer: SocialUploadRow = {
      ...base,
      id: 'u2',
      status: 'inbox_ready',
      created_at: '2026-12-20T05:05:00Z',
    };
    const other: SocialUploadRow = {
      ...base,
      id: 'u3',
      candidate_id: 'c2',
      created_at: '2026-12-20T05:10:00Z',
    };
    expect(pickLatestUploadForCandidate([base, newer, other], 'c1')?.id).toBe('u2');
    expect(pickLatestUploadForCandidate([base, newer, other], 'missing')).toBeNull();
  });
});
