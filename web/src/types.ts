export type LayoutMode = 'auto' | 'face' | 'split' | 'blur' | 'passthrough_vertical';

export type ProjectStatus =
  | 'queued'
  | 'discovering'
  | 'awaiting_review'
  | 'rendering'
  | 'done'
  | 'failed';

export type CandidateStatus =
  | 'pending'
  | 'approved'
  | 'rejected'
  | 'rendering'
  | 'rendered';

export type JobType = 'discover' | 'prepare' | 'render';

export type JobStatus = 'queued' | 'running' | 'done' | 'failed';

export type EncoderBackend = 'qsv' | 'nvenc' | 'libx264';

export type CookieMode = 'none' | 'cookies_file' | 'firefox';

export type PreferredEncoder = 'auto' | EncoderBackend;

export interface NormalizedRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface FaceShot {
  start_sec: number;
  end_sec: number;
  crop_center_x_norm: number | null;
}

export interface DualSpeakerRects {
  upper: NormalizedRect;
  lower: NormalizedRect;
}

export interface SliceFramingAnalysis {
  source_width: number;
  source_height: number;
  slice_duration_sec: number;
  auto_recommended_layout: LayoutMode;
  detected_pip_facecam: NormalizedRect | null;
  pip_content_center_x_norm: number;
  detected_dual_speaker: DualSpeakerRects | null;
  face_tracking_shots: FaceShot[];
  auto_hybrid_shots: FaceShot[];
}

export interface WordTiming {
  word: string;
  start_sec: number;
  end_sec: number;
}

export interface SubtitleCue {
  start_sec: number;
  end_sec: number;
  text: string;
  words: WordTiming[];
}

export interface ChannelWeights {
  w_llm: number;
  w_audio: number;
  w_chat: number;
  mean_start_delta: number;
  mean_end_delta: number;
  sample_count: number;
}

export interface ProjectRow {
  id: string;
  source_url: string;
  platform: string;
  channel_id: string | null;
  channel_name: string;
  title: string;
  duration_sec: number;
  category: string;
  status: ProjectStatus;
  auto_render_top_n: number;
  translate_lang: string | null;
  default_layout: LayoutMode;
  source_video_path: string | null;
  audio_path: string | null;
  transcript_json: string | null;
  error_msg: string | null;
  created_at: string;
}

export interface CandidateRow {
  id: string;
  project_id: string;
  rank: number;
  start_sec: number;
  end_sec: number;
  final_score: number;
  llm_score: number;
  audio_score: number;
  chat_score: number | null;
  reason: string;
  hook_banner: string;
  social_title: string;
  social_caption: string;
  hashtags: string[];
  suggested_layout: LayoutMode;
  facecam_rect: NormalizedRect | null;
  framing_analysis?: SliceFramingAnalysis | null;
  subtitle_cues: SubtitleCue[] | null;
  cues_locked: boolean;
  status: CandidateStatus;
  slice_video_path: string | null;
  actual_slice_start_sec: number | null;
  created_at: string;
}

export interface ClipRow {
  id: string;
  candidate_id: string;
  project_id: string;
  output_mp4_path: string;
  duration_sec: number;
  layout_used: LayoutMode;
  file_size_bytes: number;
  render_ms: number;
  created_at: string;
}

export interface JobRow {
  id: string;
  project_id: string;
  candidate_id: string | null;
  job_type: JobType;
  status: JobStatus;
  progress_pct: number;
  stage_msg: string;
  attempts: number;
  error_msg: string | null;
  created_at: string;
  updated_at: string;
}

export interface DoctorResponse {
  ffmpeg_ok: boolean;
  ffprobe_ok: boolean;
  ytdlp_ok: boolean;
  yunet_ok: boolean;
  ort_dll_ok: boolean;
  whisper_cli_ok: boolean;
  encoder: EncoderBackend;
  platform?: 'android' | 'desktop' | string;
  libass_ok?: boolean;
  warnings: string[];
  data_dir: string;
  is_windows: boolean;
}

export interface SettingsMap {
  gemini_api_key: string;
  groq_api_key: string;
  custom_openai_url: string;
  custom_openai_key: string;
  custom_llm_model: string;
  whisper_cli_path: string;
  whisper_model_path: string;
  watermark_text: string;
  show_source_credit: string;
  cookie_mode: CookieMode | string;
  cookies_file_path: string;
  preferred_encoder: PreferredEncoder | string;
  default_translate_lang: string;
  [key: string]: string | undefined;
}

export interface ProgressEvent {
  job_id: string;
  project_id: string;
  candidate_id: string | null;
  job_type: JobType;
  status: JobStatus;
  progress_pct: number;
  stage_msg: string;
  error_msg: string | null;
}

export interface CreateProjectPayload {
  url: string;
  auto_render_top_n?: number;
  translate_lang?: string | null;
  default_layout?: LayoutMode;
  category?: string;
}

export interface CreateProjectResponse {
  project: ProjectRow;
  job: JobRow;
}

export interface ProjectDetailResponse {
  project: ProjectRow;
  candidates: CandidateRow[];
  clips: ClipRow[];
  channel_weights: ChannelWeights;
  jobs: JobRow[];
  social_uploads?: SocialUploadRow[];
}

export interface PrepareCandidateResponse {
  candidate: CandidateRow;
  job: JobRow;
}

export interface UpdateCandidatePayload {
  start_sec?: number;
  end_sec?: number;
  hook_banner?: string;
  social_title?: string;
  social_caption?: string;
  hashtags?: string[];
  suggested_layout?: LayoutMode;
  facecam_rect?: NormalizedRect;
  clear_facecam_rect?: boolean;
  subtitle_cues?: SubtitleCue[];
}

export interface FeedbackResponse {
  candidate: CandidateRow;
  channel_weights: ChannelWeights;
  job: JobRow | null;
}

export interface CookiesUploadResponse {
  cookie_mode: string;
  cookies_file_path: string;
}

export type TikTokPublishMode = 'inbox' | 'direct';

export interface TikTokAccountsResponse {
  configured: boolean;
  accounts: SocialAccountPublic[];
}

export interface TikTokOAuthEvent {
  ok: boolean;
  account?: SocialAccountPublic | null;
  error?: string | null;
}

export type SocialUploadStatus =
  | 'queued_render'
  | 'initializing'
  | 'uploading'
  | 'processing'
  | 'inbox_ready'
  | 'published'
  | 'failed';

export interface SocialAccountPublic {
  id: string;
  platform: string;
  open_id: string;
  display_name: string;
  avatar_url: string;
  expires_at: string;
  refresh_expires_at: string;
  scopes: string;
  created_at: string;
  updated_at: string;
}

export interface TikTokCreatorInfo {
  creator_avatar_url: string;
  creator_username: string;
  creator_nickname: string;
  privacy_level_options: string[];
  comment_disabled: boolean;
  duet_disabled: boolean;
  stitch_disabled: boolean;
  max_video_post_duration_sec: number;
}

export interface SocialUploadRow {
  id: string;
  project_id: string;
  candidate_id: string;
  clip_id: string | null;
  account_id: string;
  platform: string;
  mode: TikTokPublishMode;
  status: SocialUploadStatus;
  caption: string;
  privacy_level: string | null;
  disable_comment: boolean;
  disable_duet: boolean;
  disable_stitch: boolean;
  publish_id: string | null;
  progress_pct: number;
  stage_msg: string;
  error_msg: string | null;
  created_at: string;
  updated_at: string;
}

export interface TikTokAuthStartResponse {
  authorize_url: string;
  state: string;
  redirect_uri: string;
}

export interface TikTokPublishPayload {
  account_id: string;
  mode: TikTokPublishMode;
  caption: string;
  privacy_level?: string | null;
  disable_comment?: boolean;
  disable_duet?: boolean;
  disable_stitch?: boolean;
  clip_id?: string | null;
  force_render?: boolean;
}

export interface TikTokPublishResponse {
  upload: SocialUploadRow;
  render_job: JobRow | null;
}
