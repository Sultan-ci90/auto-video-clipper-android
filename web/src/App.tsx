import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertCircle,
  CheckCircle2,
  Clapperboard,
  Info,
  Radio,
  Settings,
  X,
} from 'lucide-react';
import {
  ApiClientError,
  createProject,
  deleteProject,
  deleteTikTokAccount,
  getDoctor,
  getProjectDetail,
  getSettings,
  listProjects,
  listTikTokAccounts,
  prepareCandidate,
  publishCandidateToTikTok,
  renderCandidate,
  startTikTokOAuth,
  submitFeedback,
  subscribeEvents,
  updateCandidate,
  updateSettings,
  uploadCookies,
} from './api';
import { CandidateList } from './components/CandidateList';
import { IngestBar } from './components/IngestBar';
import { SettingsModal } from './components/SettingsModal';
import { StudioEditor } from './components/StudioEditor';
import { TikTokNavbarMenu } from './components/TikTokNavbarMenu';
import { isAndroidApp } from './lib/androidBridge';
import type {
  CandidateRow,
  DoctorResponse,
  LayoutMode,
  ProgressEvent,
  ProjectDetailResponse,
  ProjectRow,
  SettingsMap,
  SocialAccountPublic,
  SocialUploadRow,
  TikTokOAuthEvent,
  TikTokPublishPayload,
  UpdateCandidatePayload,
} from './types';

interface ToastItem {
  id: number;
  type: 'success' | 'error' | 'info';
  message: string;
}

function errorMessage(err: unknown): string {
  if (err instanceof ApiClientError) return err.message;
  if (err instanceof Error) return err.message;
  return 'Terjadi kesalahan jaringan atau server.';
}

function encoderShortLabel(encoder: DoctorResponse['encoder']): string {
  switch (encoder) {
    case 'qsv':
      return 'QSV';
    case 'nvenc':
      return 'NVENC';
    case 'libx264':
      return 'x264';
  }
}

export function App() {
  const [doctor, setDoctor] = useState<DoctorResponse | null>(null);
  const [settings, setSettings] = useState<SettingsMap | null>(null);
  const [projects, setProjects] = useState<ProjectRow[]>([]);
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(null);
  const [projectDetail, setProjectDetail] = useState<ProjectDetailResponse | null>(null);
  const [selectedCandidateId, setSelectedCandidateId] = useState<string | null>(null);
  const [loadingProject, setLoadingProject] = useState(false);

  const [liveEvents, setLiveEvents] = useState<Record<string, ProgressEvent>>({});
  const [tiktokAccounts, setTiktokAccounts] = useState<SocialAccountPublic[]>([]);
  const [tiktokConfigured, setTiktokConfigured] = useState(false);
  const [connectingTikTok, setConnectingTikTok] = useState(false);
  const [sseConnected, setSseConnected] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  const toastSeqRef = useRef(1);
  const selectedProjectRef = useRef<string | null>(null);
  const loginInFlightRef = useRef(false);
  const lastOAuthNoticeRef = useRef<{ key: string; at: number } | null>(null);
  selectedProjectRef.current = selectedProjectId;

  const pushToast = useCallback(
    (type: ToastItem['type'], message: string) => {
      const id = toastSeqRef.current++;
      setToasts((prev) => [...prev.slice(-3), { id, type, message }]);
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, 4500);
    },
    [],
  );

  const loadProjectDetail = useCallback(
    async (projectId: string, preserveCandidateSelection: boolean = true) => {
      setLoadingProject(true);
      try {
        const detail = await getProjectDetail(projectId);
        // Ignore stale fetch if user already switched project
        if (selectedProjectRef.current !== projectId) return;
        setProjectDetail(detail);
        setSelectedCandidateId((prevCandId) => {
          if (
            preserveCandidateSelection &&
            prevCandId &&
            detail.candidates.some((c) => c.id === prevCandId)
          ) {
            return prevCandId;
          }
          return detail.candidates[0]?.id ?? null;
        });
      } catch (err) {
        pushToast('error', errorMessage(err));
      } finally {
        setLoadingProject(false);
      }
    },
    [pushToast],
  );

  const refreshProjectsList = useCallback(async () => {
    const list = await listProjects();
    setProjects(list);
    return list;
  }, []);

  const refreshTikTokAccounts = useCallback(async () => {
    try {
      const res = await listTikTokAccounts();
      setTiktokConfigured(res.configured);
      setTiktokAccounts(res.accounts);
    } catch {
      // Keep UI usable even if TikTok endpoint is unreachable
    }
  }, []);

  const handleOAuthOutcome = useCallback(
    (payload: TikTokOAuthEvent) => {
      loginInFlightRef.current = false;
      setConnectingTikTok(false);

      const dedupeKey = payload.ok
        ? `ok:${payload.account?.id ?? payload.account?.display_name ?? 'tiktok'}`
        : `err:${payload.error ?? 'failed'}`;
      const now = Date.now();
      const prev = lastOAuthNoticeRef.current;
      if (prev && prev.key === dedupeKey && now - prev.at < 3000) {
        return;
      }
      lastOAuthNoticeRef.current = { key: dedupeKey, at: now };

      if (payload.ok) {
        void refreshTikTokAccounts();
        pushToast(
          'success',
          `Akun TikTok "${payload.account?.display_name ?? 'TikTok'}" berhasil terhubung!`,
        );
      } else {
        pushToast('error', payload.error || 'Koneksi akun TikTok dibatalkan atau gagal.');
      }
    },
    [pushToast, refreshTikTokAccounts],
  );

  // Initial load: doctor, settings, projects, TikTok accounts
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [doc, cfg, projList, ttRes] = await Promise.all([
          getDoctor(false),
          getSettings(),
          listProjects(),
          listTikTokAccounts().catch(() => ({
            configured: false,
            accounts: [] as SocialAccountPublic[],
          })),
        ]);
        if (cancelled) return;
        setDoctor(doc);
        setSettings(cfg);
        setTiktokConfigured(ttRes.configured);
        setTiktokAccounts(ttRes.accounts);
        setProjects(projList);
        if (projList.length > 0) {
          const firstId = projList[0].id;
          selectedProjectRef.current = firstId;
          setSelectedProjectId(firstId);
          await loadProjectDetail(firstId, false);
        }
      } catch (err) {
        if (!cancelled) {
          pushToast('error', `Gagal memuat data awal: ${errorMessage(err)}`);
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [loadProjectDetail, pushToast]);

  // SSE subscription
  useEffect(() => {
    const unsubscribe = subscribeEvents(
      (ev) => {
        setSseConnected(true);
        setLiveEvents((prev) => ({ ...prev, [ev.job_id]: ev }));

        if (ev.status === 'done' || ev.status === 'failed') {
          void refreshProjectsList().catch(() => {});
          if (selectedProjectRef.current === ev.project_id) {
            void loadProjectDetail(ev.project_id, true);
          }

          if (ev.status === 'done') {
            if (ev.job_type === 'discover') {
              pushToast('success', 'Analisis video & pemilihan kandidat selesai!');
            } else if (ev.job_type === 'prepare') {
              pushToast('success', 'Preview slice & subtitle siap diedit!');
            } else if (ev.job_type === 'render') {
              pushToast('success', 'Render MP4 9:16 selesai!');
            }
          } else {
            pushToast(
              'error',
              ev.error_msg
                ? `${ev.job_type} gagal: ${ev.error_msg}`
                : `${ev.job_type} gagal dijalankan.`,
            );
          }
        }
      },
      () => {
        setSseConnected(false);
      },
      () => {
        setSseConnected(true);
      },
      (oauthEvent) => {
        handleOAuthOutcome(oauthEvent);
      },
    );

    return unsubscribe;
  }, [handleOAuthOutcome, loadProjectDetail, pushToast, refreshProjectsList]);

  // Gentle safety reconciliation while active jobs exist in the selected project
  const hasActiveJobsInProject = Boolean(
    projectDetail?.jobs.some((j) => {
      const live = liveEvents[j.id];
      const status = live ? live.status : j.status;
      return status === 'queued' || status === 'running';
    }),
  );

  useEffect(() => {
    if (!selectedProjectId || !hasActiveJobsInProject) return;
    const timer = window.setInterval(() => {
      void refreshProjectsList().catch(() => {});
      void loadProjectDetail(selectedProjectId, true);
    }, 4000);
    return () => window.clearInterval(timer);
  }, [hasActiveJobsInProject, loadProjectDetail, refreshProjectsList, selectedProjectId]);

  async function handleSelectProject(projectId: string) {
    selectedProjectRef.current = projectId;
    setSelectedProjectId(projectId);
    setSelectedCandidateId(null);
    await loadProjectDetail(projectId, false);
  }

  async function handleSubmitProject(payload: {
    url: string;
    category: string;
    default_layout: LayoutMode;
    translate_lang: string | null;
    auto_render_top_n: number;
  }) {
    try {
      const res = await createProject(payload);
      setLiveEvents((prev) => ({
        ...prev,
        [res.job.id]: {
          job_id: res.job.id,
          project_id: res.project.id,
          candidate_id: null,
          job_type: res.job.job_type,
          status: res.job.status,
          progress_pct: res.job.progress_pct,
          stage_msg: res.job.stage_msg,
          error_msg: res.job.error_msg,
        },
      }));
      await refreshProjectsList();
      selectedProjectRef.current = res.project.id;
      setSelectedProjectId(res.project.id);
      setSelectedCandidateId(null);
      await loadProjectDetail(res.project.id, false);
      pushToast('info', 'Project dibuat dan masuk antrean analisis...');
    } catch (err) {
      pushToast('error', errorMessage(err));
    }
  }

  async function handleDeleteProject(projectId: string) {
    try {
      await deleteProject(projectId);
      const updated = await refreshProjectsList();
      if (selectedProjectId === projectId) {
        if (updated.length > 0) {
          const nextId = updated[0].id;
          selectedProjectRef.current = nextId;
          setSelectedProjectId(nextId);
          await loadProjectDetail(nextId, false);
        } else {
          selectedProjectRef.current = null;
          setSelectedProjectId(null);
          setProjectDetail(null);
          setSelectedCandidateId(null);
        }
      }
      pushToast('info', 'Project dan file terkait berhasil dihapus.');
    } catch (err) {
      pushToast('error', errorMessage(err));
    }
  }

  async function handleFeedback(candidateId: string, action: 'approve' | 'reject') {
    try {
      const res = await submitFeedback(candidateId, action, false);
      setProjectDetail((prev) => {
        if (!prev) return prev;
        return {
          ...prev,
          channel_weights: res.channel_weights,
          candidates: prev.candidates.map((c) =>
            c.id === candidateId ? res.candidate : c,
          ),
        };
      });
      pushToast(
        'success',
        action === 'approve'
          ? 'Kandidat disetujui! Bobot selera channel diperbarui.'
          : 'Kandidat ditolak! Bobot selera channel disesuaikan.',
      );
    } catch (err) {
      pushToast('error', errorMessage(err));
    }
  }

  async function handlePrepareCandidate(
    candidateId: string,
    forceRegenerateCues: boolean,
    preferWhisper: boolean = false,
  ) {
    try {
      const res = await prepareCandidate(candidateId, forceRegenerateCues, preferWhisper);
      setLiveEvents((prev) => ({
        ...prev,
        [res.job.id]: {
          job_id: res.job.id,
          project_id: res.job.project_id,
          candidate_id: res.job.candidate_id,
          job_type: res.job.job_type,
          status: res.job.status,
          progress_pct: res.job.progress_pct,
          stage_msg: res.job.stage_msg,
          error_msg: res.job.error_msg,
        },
      }));
      if (selectedProjectId) {
        await loadProjectDetail(selectedProjectId, true);
      }
    } catch (err) {
      pushToast('error', errorMessage(err));
      throw err;
    }
  }

  async function handleSaveCandidate(
    candidateId: string,
    patch: UpdateCandidatePayload,
  ): Promise<CandidateRow> {
    try {
      const updated = await updateCandidate(candidateId, patch);
      if (selectedProjectId) {
        await loadProjectDetail(selectedProjectId, true);
      }
      pushToast('success', 'Perubahan Studio berhasil disimpan.');
      return updated;
    } catch (err) {
      pushToast('error', errorMessage(err));
      throw err;
    }
  }

  async function handleRenderCandidate(candidateId: string) {
    try {
      const job = await renderCandidate(candidateId);
      setLiveEvents((prev) => ({
        ...prev,
        [job.id]: {
          job_id: job.id,
          project_id: job.project_id,
          candidate_id: job.candidate_id,
          job_type: job.job_type,
          status: job.status,
          progress_pct: job.progress_pct,
          stage_msg: job.stage_msg,
          error_msg: job.error_msg,
        },
      }));
      if (selectedProjectId) {
        await loadProjectDetail(selectedProjectId, true);
      }
      pushToast('info', 'Job render MP4 9:16 dimulai...');
    } catch (err) {
      pushToast('error', errorMessage(err));
    }
  }

  async function handleRefreshDoctor() {
    try {
      const doc = await getDoctor(true);
      setDoctor(doc);
      pushToast('info', 'Status System Doctor diperbarui.');
    } catch (err) {
      pushToast('error', errorMessage(err));
    }
  }

  async function handleSaveSettings(patch: Partial<SettingsMap>): Promise<SettingsMap> {
    try {
      const next = await updateSettings(patch);
      setSettings(next);
      pushToast('success', 'Pengaturan berhasil disimpan.');
      return next;
    } catch (err) {
      pushToast('error', errorMessage(err));
      throw err;
    }
  }

  async function handleUploadCookies(content: string) {
    try {
      const res = await uploadCookies(content);
      setSettings((prev) =>
        prev
          ? {
              ...prev,
              cookie_mode: res.cookie_mode,
              cookies_file_path: res.cookies_file_path,
            }
          : prev,
      );
      pushToast('success', 'File cookies.txt berhasil disimpan di server.');
    } catch (err) {
      pushToast('error', errorMessage(err));
      throw err;
    }
  }

  // Listen for OAuth completion broadcasts from the TikTok callback tab/popup.
  useEffect(() => {
    function handleOAuthMessage(data: unknown) {
      if (!data || typeof data !== 'object') return;
      const msg = data as {
        type?: string;
        ok?: boolean;
        account?: SocialAccountPublic;
        error?: string;
      };
      if (msg.type !== 'tiktok_oauth_complete') return;
      handleOAuthOutcome({
        ok: Boolean(msg.ok),
        account: msg.account ?? null,
        error: msg.error ?? null,
      });
    }

    let channel: BroadcastChannel | null = null;
    if (typeof BroadcastChannel !== 'undefined') {
      channel = new BroadcastChannel('clipper_tiktok_oauth');
      channel.onmessage = (ev) => handleOAuthMessage(ev.data);
    }

    function onWindowMessage(ev: MessageEvent) {
      handleOAuthMessage(ev.data);
    }
    function onWindowFocus() {
      if (loginInFlightRef.current) {
        void refreshTikTokAccounts();
      }
    }
    window.addEventListener('message', onWindowMessage);
    window.addEventListener('focus', onWindowFocus);

    return () => {
      channel?.close();
      window.removeEventListener('message', onWindowMessage);
      window.removeEventListener('focus', onWindowFocus);
    };
  }, [handleOAuthOutcome, refreshTikTokAccounts]);

  async function handleConnectTikTok() {
    if (connectingTikTok) return;
    setConnectingTikTok(true);
    loginInFlightRef.current = true;

    // Open blank popup synchronously inside the click gesture so browsers don't block it.
    const popup = window.open(
      'about:blank',
      'clipper_tiktok_oauth',
      'width=540,height=760,menubar=no,toolbar=no,status=no',
    );

    try {
      const res = await startTikTokOAuth();
      if (popup && !popup.closed) {
        popup.location.href = res.authorize_url;
        pushToast('info', 'Selesaikan login TikTok di jendela yang baru dibuka...');
      } else {
        const opened = window.open(res.authorize_url, '_blank', 'noopener,noreferrer');
        if (!opened) {
          pushToast(
            'info',
            'Popup diblokir browser. Izinkan popup untuk membuka halaman login TikTok.',
          );
          loginInFlightRef.current = false;
        } else {
          pushToast('info', 'Selesaikan login TikTok di tab yang baru dibuka...');
        }
      }
    } catch (err) {
      if (popup && !popup.closed) {
        popup.close();
      }
      loginInFlightRef.current = false;
      pushToast('error', errorMessage(err));
    } finally {
      setConnectingTikTok(false);
    }
  }

  async function handleDisconnectTikTok(accountId: string) {
    try {
      await deleteTikTokAccount(accountId);
      setTiktokAccounts((prev) => prev.filter((a) => a.id !== accountId));
      pushToast('info', 'Akun TikTok berhasil diputuskan.');
    } catch (err) {
      pushToast('error', errorMessage(err));
    }
  }

  const handleUploadRowUpdated = useCallback((updated: SocialUploadRow) => {
    setProjectDetail((prev) => {
      if (!prev) return prev;
      const existing = prev.social_uploads ?? [];
      const idx = existing.findIndex((u) => u.id === updated.id);
      const next =
        idx >= 0
          ? existing.map((u, i) => (i === idx ? updated : u))
          : [updated, ...existing];
      return { ...prev, social_uploads: next };
    });
  }, []);

  async function handlePublishTikTok(candidateId: string, payload: TikTokPublishPayload) {
    try {
      const res = await publishCandidateToTikTok(candidateId, payload);
      handleUploadRowUpdated(res.upload);
      if (res.render_job) {
        setLiveEvents((prev) => ({
          ...prev,
          [res.render_job!.id]: {
            job_id: res.render_job!.id,
            project_id: res.render_job!.project_id,
            candidate_id: res.render_job!.candidate_id,
            job_type: res.render_job!.job_type,
            status: res.render_job!.status,
            progress_pct: res.render_job!.progress_pct,
            stage_msg: res.render_job!.stage_msg,
            error_msg: res.render_job!.error_msg,
          },
        }));
        pushToast('info', 'Render MP4 9:16 dimulai, lalu akan otomatis diunggah ke TikTok...');
      } else {
        pushToast(
          'info',
          payload.mode === 'inbox'
            ? 'Caption disalin! Mengunggah MP4 ke Inbox TikTok...'
            : 'Mengunggah & mem-publish MP4 ke TikTok...',
        );
      }
      if (selectedProjectId) {
        await loadProjectDetail(selectedProjectId, true);
      }
    } catch (err) {
      pushToast('error', errorMessage(err));
      throw err;
    }
  }

  const selectedCandidate =
    projectDetail?.candidates.find((c) => c.id === selectedCandidateId) ?? null;

  const candidateJobs =
    projectDetail?.jobs.filter((j) => j.candidate_id === selectedCandidateId) ?? [];

  const candidateUploads =
    (projectDetail?.social_uploads ?? []).filter(
      (u) => u.candidate_id === selectedCandidateId,
    );

  const isAndroid = isAndroidApp() || doctor?.platform === 'android';

  const doctorHealthy = Boolean(
    doctor &&
      doctor.ffmpeg_ok &&
      doctor.ffprobe_ok &&
      doctor.ytdlp_ok &&
      doctor.yunet_ok &&
      doctor.ort_dll_ok,
  );

  return (
    <div className="min-h-screen bg-zinc-950 text-zinc-100">
      {/* Top Navbar */}
      <header className="sticky top-0 z-30 border-b border-zinc-800/80 bg-zinc-950/90 backdrop-blur-md">
        <div className="mx-auto flex max-w-[1600px] flex-wrap items-center justify-between gap-3 px-4 py-3 sm:px-6">
          <div className="flex items-center gap-3">
            <div className="flex h-9 w-9 items-center justify-center rounded-xl bg-gradient-to-br from-amber-400 to-amber-600 text-zinc-950 shadow-lg shadow-amber-500/20">
              <Clapperboard className="h-5 w-5" />
            </div>
            <div>
              <h1 className="text-sm font-bold tracking-tight text-zinc-100 sm:text-base">
                Auto Video Clipper Studio
              </h1>
              <p className="text-[11px] text-zinc-400">
                Shorts · TikTok · Reels 9:16 AI Workstation
              </p>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <span
              className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium ${
                sseConnected
                  ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
                  : 'border-zinc-700 bg-zinc-900 text-zinc-400'
              }`}
            >
              <Radio className={`h-3 w-3 ${sseConnected ? 'animate-pulse' : ''}`} />
              {sseConnected ? 'SSE Live' : 'SSE Reconnecting'}
            </span>

            <button
              type="button"
              onClick={() => setSettingsOpen(true)}
              className={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[11px] font-semibold transition ${
                doctor === null
                  ? 'border-zinc-700 bg-zinc-900 text-zinc-300'
                  : doctorHealthy
                    ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-300 hover:bg-emerald-500/25'
                    : 'border-amber-500/40 bg-amber-500/15 text-amber-300 hover:bg-amber-500/25'
              }`}
            >
              <Activity className="h-3.5 w-3.5" />
              {doctor === null
                ? 'Doctor: Checking...'
                : doctorHealthy
                  ? `Doctor: Ready · ${encoderShortLabel(doctor.encoder)}`
                  : `Doctor: Periksa Setup · ${encoderShortLabel(doctor.encoder)}`}
            </button>

            {!isAndroid && (
              <TikTokNavbarMenu
                accounts={tiktokAccounts}
                configured={tiktokConfigured}
                connecting={connectingTikTok}
                onConnect={handleConnectTikTok}
                onDisconnect={handleDisconnectTikTok}
              />
            )}

            <button
              type="button"
              onClick={() => setSettingsOpen(true)}
              className="inline-flex min-h-[40px] items-center gap-1.5 rounded-xl border border-zinc-700/80 bg-zinc-900 px-3 py-1.5 text-xs font-semibold text-zinc-200 transition hover:border-amber-500/60 hover:text-amber-300"
            >
              <Settings className="h-3.5 w-3.5" />
              Pengaturan
            </button>
          </div>
        </div>
      </header>

      {/* Main Studio Workspace */}
      <main className="mx-auto max-w-[1600px] space-y-5 px-4 py-5 sm:px-6">
        <IngestBar
          defaultTranslateLang={settings?.default_translate_lang ?? ''}
          activeJobs={projectDetail?.jobs ?? []}
          liveEvents={liveEvents}
          onSubmitProject={handleSubmitProject}
        />

        <div className="grid gap-5 lg:grid-cols-12 lg:items-start">
          <div className="lg:col-span-5 xl:col-span-4">
            <CandidateList
              projects={projects}
              selectedProjectId={selectedProjectId}
              projectDetail={projectDetail}
              selectedCandidateId={selectedCandidateId}
              loadingProject={loadingProject}
              onSelectProject={handleSelectProject}
              onDeleteProject={handleDeleteProject}
              onSelectCandidate={setSelectedCandidateId}
              onFeedback={handleFeedback}
              onQuickRender={handleRenderCandidate}
              isAndroid={isAndroid}
              onNotify={pushToast}
            />
          </div>

          <div className="lg:col-span-7 xl:col-span-8">
            <StudioEditor
              candidate={selectedCandidate}
              clips={projectDetail?.clips ?? []}
              candidateJobs={candidateJobs}
              candidateUploads={candidateUploads}
              tiktokAccounts={tiktokAccounts}
              tiktokConfigured={tiktokConfigured}
              connectingTikTok={connectingTikTok}
              liveEvents={liveEvents}
              onPrepare={handlePrepareCandidate}
              onSave={handleSaveCandidate}
              onRender={handleRenderCandidate}
              onPublishTikTok={handlePublishTikTok}
              onUploadUpdated={handleUploadRowUpdated}
              onConnectTikTok={handleConnectTikTok}
              isAndroid={isAndroid}
              onNotify={pushToast}
            />
          </div>
        </div>
      </main>

      <SettingsModal
        open={settingsOpen}
        doctor={doctor}
        settings={settings}
        tiktokAccounts={tiktokAccounts}
        tiktokConfigured={tiktokConfigured}
        connectingTikTok={connectingTikTok}
        onClose={() => setSettingsOpen(false)}
        onRefreshDoctor={handleRefreshDoctor}
        onSaveSettings={handleSaveSettings}
        onUploadCookies={handleUploadCookies}
        onConnectTikTok={handleConnectTikTok}
        onDisconnectTikTok={handleDisconnectTikTok}
        isAndroid={isAndroid}
        onNotify={pushToast}
      />

      {/* Toast Stack */}
      {toasts.length > 0 && (
        <div
          aria-live="polite"
          className="fixed bottom-4 right-4 z-50 flex max-w-sm flex-col gap-2"
        >
          {toasts.map((t) => (
            <div
              key={t.id}
              className={`flex items-start gap-2.5 rounded-xl border px-3.5 py-2.5 text-xs shadow-xl backdrop-blur ${
                t.type === 'success'
                  ? 'border-emerald-500/40 bg-zinc-900/95 text-emerald-200'
                  : t.type === 'error'
                    ? 'border-rose-500/40 bg-zinc-900/95 text-rose-200'
                    : 'border-amber-500/40 bg-zinc-900/95 text-amber-200'
              }`}
            >
              {t.type === 'success' ? (
                <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0 text-emerald-400" />
              ) : t.type === 'error' ? (
                <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-rose-400" />
              ) : (
                <Info className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
              )}
              <span className="flex-1 leading-relaxed">{t.message}</span>
              <button
                type="button"
                onClick={() => setToasts((prev) => prev.filter((item) => item.id !== t.id))}
                className="text-zinc-400 hover:text-zinc-100"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export default App;
