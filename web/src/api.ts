import type {
  CandidateRow,
  CookiesUploadResponse,
  CreateProjectPayload,
  CreateProjectResponse,
  DoctorResponse,
  FeedbackResponse,
  JobRow,
  PrepareCandidateResponse,
  ProgressEvent,
  ProjectDetailResponse,
  ProjectRow,
  SettingsMap,
  SocialUploadRow,
  TikTokAccountsResponse,
  TikTokAuthStartResponse,
  TikTokCreatorInfo,
  TikTokOAuthEvent,
  TikTokPublishPayload,
  TikTokPublishResponse,
  UpdateCandidatePayload,
} from './types';

export * from './types';

export class ApiClientError extends Error {
  status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiClientError';
    this.status = status;
  }
}

async function requestJson<T>(input: string, init?: RequestInit): Promise<T> {
  const response = await fetch(input, init);
  if (!response.ok) {
    let message = `HTTP ${response.status}`;
    const rawText = await response.text().catch(() => '');
    if (rawText.trim().length > 0) {
      try {
        const data = JSON.parse(rawText) as { error?: unknown };
        if (typeof data?.error === 'string' && data.error.trim().length > 0) {
          message = data.error;
        } else {
          message = rawText.trim();
        }
      } catch {
        message = rawText.trim();
      }
    }
    throw new ApiClientError(response.status, message);
  }

  if (response.status === 204) {
    return undefined as T;
  }

  return (await response.json()) as T;
}

export async function getDoctor(refresh: boolean = false): Promise<DoctorResponse> {
  const url = refresh ? '/api/system/doctor?refresh=1' : '/api/system/doctor';
  return requestJson<DoctorResponse>(url);
}

export async function getSettings(): Promise<SettingsMap> {
  return requestJson<SettingsMap>('/api/settings');
}

export async function updateSettings(patch: Partial<SettingsMap>): Promise<SettingsMap> {
  return requestJson<SettingsMap>('/api/settings', {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(patch),
  });
}

export async function uploadCookies(content: string): Promise<CookiesUploadResponse> {
  return requestJson<CookiesUploadResponse>('/api/settings/cookies', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ content }),
  });
}

export async function listProjects(): Promise<ProjectRow[]> {
  const res = await requestJson<{ projects: ProjectRow[] }>('/api/projects');
  return res.projects;
}

export async function createProject(
  payload: CreateProjectPayload,
): Promise<CreateProjectResponse> {
  return requestJson<CreateProjectResponse>('/api/projects', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(payload),
  });
}

export async function getProjectDetail(projectId: string): Promise<ProjectDetailResponse> {
  return requestJson<ProjectDetailResponse>(
    `/api/projects/${encodeURIComponent(projectId)}`,
  );
}

export async function deleteProject(projectId: string): Promise<void> {
  await requestJson<void>(`/api/projects/${encodeURIComponent(projectId)}`, {
    method: 'DELETE',
  });
}

export async function prepareCandidate(
  candidateId: string,
  forceRegenerateCues: boolean = false,
  preferWhisper: boolean = false,
): Promise<PrepareCandidateResponse> {
  return requestJson<PrepareCandidateResponse>(
    `/api/candidates/${encodeURIComponent(candidateId)}/prepare`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        force_regenerate_cues: forceRegenerateCues,
        prefer_whisper: preferWhisper,
      }),
    },
  );
}

export async function updateCandidate(
  candidateId: string,
  patch: UpdateCandidatePayload,
): Promise<CandidateRow> {
  const res = await requestJson<{ candidate: CandidateRow }>(
    `/api/candidates/${encodeURIComponent(candidateId)}`,
    {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    },
  );
  return res.candidate;
}

export async function submitFeedback(
  candidateId: string,
  action: 'approve' | 'reject',
  renderNow: boolean = false,
): Promise<FeedbackResponse> {
  return requestJson<FeedbackResponse>(
    `/api/candidates/${encodeURIComponent(candidateId)}/feedback`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ action, render_now: renderNow }),
    },
  );
}

export async function renderCandidate(candidateId: string): Promise<JobRow> {
  const res = await requestJson<{ job: JobRow }>(
    `/api/candidates/${encodeURIComponent(candidateId)}/render`,
    {
      method: 'POST',
    },
  );
  return res.job;
}

export async function listTikTokAccounts(): Promise<TikTokAccountsResponse> {
  const res = await requestJson<TikTokAccountsResponse>('/api/tiktok/accounts');
  return {
    configured: Boolean(res.configured),
    accounts: res.accounts ?? [],
  };
}

export async function startTikTokOAuth(): Promise<TikTokAuthStartResponse> {
  return requestJson<TikTokAuthStartResponse>('/api/tiktok/auth/start', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({}),
  });
}

export async function deleteTikTokAccount(accountId: string): Promise<void> {
  await requestJson<void>(`/api/tiktok/accounts/${encodeURIComponent(accountId)}`, {
    method: 'DELETE',
  });
}

export async function getTikTokCreatorInfo(
  accountId: string,
): Promise<TikTokCreatorInfo> {
  const res = await requestJson<{ creator_info: TikTokCreatorInfo }>(
    `/api/tiktok/accounts/${encodeURIComponent(accountId)}/creator-info`,
  );
  return res.creator_info;
}

export async function publishCandidateToTikTok(
  candidateId: string,
  payload: TikTokPublishPayload,
): Promise<TikTokPublishResponse> {
  return requestJson<TikTokPublishResponse>(
    `/api/candidates/${encodeURIComponent(candidateId)}/tiktok/publish`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    },
  );
}

export async function getTikTokUpload(uploadId: string): Promise<SocialUploadRow> {
  const res = await requestJson<{ upload: SocialUploadRow }>(
    `/api/tiktok/uploads/${encodeURIComponent(uploadId)}`,
  );
  return res.upload;
}

export function candidateStreamUrl(candidateId: string): string {
  return `/api/candidates/${encodeURIComponent(candidateId)}/stream`;
}

export function clipDownloadUrl(clipId: string, download: boolean = false): string {
  const base = `/api/clips/${encodeURIComponent(clipId)}/download`;
  return download ? `${base}?download=1` : base;
}

export function subscribeEvents(
  onEvent: (event: ProgressEvent) => void,
  onError?: (err: Event) => void,
  onOpen?: () => void,
  onTikTokOAuth?: (event: TikTokOAuthEvent) => void,
): () => void {
  const source = new EventSource('/api/events');

  source.onopen = () => {
    onOpen?.();
  };

  source.onmessage = (message) => {
    try {
      const parsed = JSON.parse(message.data) as ProgressEvent;
      if (parsed && typeof parsed.job_id === 'string') {
        onEvent(parsed);
      }
    } catch {
      // Ignore non-JSON keep-alive or malformed SSE frames.
    }
  };

  source.addEventListener('tiktok_oauth', (message) => {
    try {
      const parsed = JSON.parse((message as MessageEvent<string>).data) as TikTokOAuthEvent;
      if (parsed && typeof parsed.ok === 'boolean') {
        onTikTokOAuth?.(parsed);
      }
    } catch {
      // Ignore malformed OAuth SSE frames.
    }
  });

  source.onerror = (err) => {
    onError?.(err);
  };

  return () => {
    source.close();
  };
}
