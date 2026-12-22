import { describe, expect, it, vi, afterEach } from 'vitest';
import {
  ApiClientError,
  candidateStreamUrl,
  clipDownloadUrl,
  deleteTikTokAccount,
  getDoctor,
  getTikTokCreatorInfo,
  getTikTokUpload,
  listProjects,
  listTikTokAccounts,
  prepareCandidate,
  publishCandidateToTikTok,
  startTikTokOAuth,
  submitFeedback,
  updateCandidate,
} from './api';

describe('API client helpers & contracts', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('builds stream and clip download URLs safely', () => {
    expect(candidateStreamUrl('cand 1/a')).toBe('/api/candidates/cand%201%2Fa/stream');
    expect(clipDownloadUrl('clip-42')).toBe('/api/clips/clip-42/download');
    expect(clipDownloadUrl('clip-42', true)).toBe('/api/clips/clip-42/download?download=1');
  });

  it('calls doctor endpoint with optional refresh=1 and parses response', async () => {
    const fetchMock = vi.fn().mockImplementation(
      () =>
        Promise.resolve(
          new Response(
            JSON.stringify({
              ffmpeg_ok: true,
              ffprobe_ok: true,
              ytdlp_ok: true,
              yunet_ok: true,
              ort_dll_ok: true,
              whisper_cli_ok: false,
              encoder: 'qsv',
              warnings: [],
              data_dir: 'D:/clipper-data',
              is_windows: true,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          ),
        ),
    );
    vi.stubGlobal('fetch', fetchMock);

    await getDoctor(false);
    expect(fetchMock).toHaveBeenLastCalledWith('/api/system/doctor', undefined);

    const refreshed = await getDoctor(true);
    expect(fetchMock).toHaveBeenLastCalledWith('/api/system/doctor?refresh=1', undefined);
    expect(refreshed.encoder).toBe('qsv');
  });

  it('handles plain-text error responses cleanly without double-reading body', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      new Response('Bad Gateway upstream error', { status: 502 }),
    );
    vi.stubGlobal('fetch', fetchMock);

    await expect(getDoctor(false)).rejects.toEqual(
      expect.objectContaining({
        status: 502,
        message: 'Bad Gateway upstream error',
      }),
    );
  });

  it('unwraps projects, candidate updates, prepare, feedback, and propagates API errors', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ projects: [{ id: 'p1' }] }), { status: 200 }),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ candidate: { id: 'c1' }, job: { id: 'j1' } }), {
          status: 200,
        }),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ candidate: { id: 'c1', cues_locked: true } }), {
          status: 200,
        }),
      )
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            candidate: { id: 'c1', status: 'approved' },
            channel_weights: {
              w_llm: 0.5,
              w_audio: 0.25,
              w_chat: 0.25,
              mean_start_delta: 0,
              mean_end_delta: 0,
              sample_count: 1,
            },
            job: null,
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ error: 'candidate not found' }), { status: 404 }),
      );

    vi.stubGlobal('fetch', fetchMock);

    const projects = await listProjects();
    expect(projects).toHaveLength(1);

    const prepared = await prepareCandidate('c1', true, true);
    expect(prepared.job.id).toBe('j1');
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      '/api/candidates/c1/prepare',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({ force_regenerate_cues: true, prefer_whisper: true }),
      }),
    );

    const updated = await updateCandidate('c1', { suggested_layout: 'split' });
    expect(updated.cues_locked).toBe(true);

    const fb = await submitFeedback('c1', 'approve', false);
    expect(fb.channel_weights.sample_count).toBe(1);

    await expect(listProjects()).rejects.toEqual(
      expect.objectContaining({
        status: 404,
        message: 'candidate not found',
      }),
    );
    expect(new ApiClientError(400, 'bad')).toBeInstanceOf(Error);
  });

  it('calls TikTok OAuth, creator info, publish, upload status, and delete helpers cleanly', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            configured: true,
            accounts: [{ id: 'acc-1', display_name: 'Kreator A' }],
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            authorize_url: 'https://www.tiktok.com/v2/auth/authorize/?client_key=k',
            state: 'st-1',
            redirect_uri: 'http://127.0.0.1:3000/api/tiktok/callback',
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            creator_info: {
              creator_avatar_url: '',
              creator_username: 'kreator',
              creator_nickname: 'Kreator A',
              privacy_level_options: ['SELF_ONLY'],
              comment_disabled: false,
              duet_disabled: false,
              stitch_disabled: false,
              max_video_post_duration_sec: 600,
            },
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            upload: { id: 'up-1', status: 'queued_render' },
            render_job: { id: 'j-render' },
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ upload: { id: 'up-1', status: 'inbox_ready' } }), {
          status: 200,
        }),
      )
      .mockResolvedValueOnce(new Response(null, { status: 204 }));

    vi.stubGlobal('fetch', fetchMock);

    const accountsRes = await listTikTokAccounts();
    expect(accountsRes.configured).toBe(true);
    expect(accountsRes.accounts[0].display_name).toBe('Kreator A');

    const auth = await startTikTokOAuth();
    expect(auth.state).toBe('st-1');
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      '/api/tiktok/auth/start',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({}),
      }),
    );

    const info = await getTikTokCreatorInfo('acc-1');
    expect(info.privacy_level_options).toEqual(['SELF_ONLY']);

    const pub = await publishCandidateToTikTok('cand-1', {
      account_id: 'acc-1',
      mode: 'inbox',
      caption: 'Klip keren #fyp',
      clip_id: null,
      force_render: true,
    });
    expect(pub.upload.id).toBe('up-1');
    expect(pub.render_job?.id).toBe('j-render');

    const status = await getTikTokUpload('up-1');
    expect(status.status).toBe('inbox_ready');

    await deleteTikTokAccount('acc-1');
    expect(fetchMock).toHaveBeenLastCalledWith('/api/tiktok/accounts/acc-1', {
      method: 'DELETE',
    });
  });
});
