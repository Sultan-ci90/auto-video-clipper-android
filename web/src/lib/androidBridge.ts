export interface BridgeActionResult {
  ok: boolean;
  message?: string;
  error?: string;
}

export interface BridgeCookiesResult {
  ok: boolean;
  content?: string;
  filename?: string;
  error?: string;
}

export interface BridgeYtDlpUpdateResult {
  ok: boolean;
  status?: string;
  version?: string;
  error?: string;
}

export interface BridgeAppUpdateResult {
  ok: boolean;
  hasUpdate?: boolean;
  message?: string;
  error?: string;
}

interface NativeAndroidBridge {
  isAndroid?: () => boolean;
  saveClipToGallery?: (reqId: string, clipId: string, filename: string) => void;
  shareClip?: (reqId: string, clipId: string, caption: string) => void;
  pickCookiesFile?: (reqId: string) => void;
  updateYtDlp?: (reqId: string) => void;
  checkAppUpdate?: (reqId: string) => void;
  openExternalUrl?: (url: string) => void;
}

type PendingResolver = (rawJson: string) => void;

declare global {
  interface Window {
    AndroidBridge?: NativeAndroidBridge;
    __androidBridgeResolve?: (reqId: string, rawJson: string) => void;
  }
}

const pendingRequests = new Map<string, PendingResolver>();
let requestCounter = 0;

function ensureResolverHook(): void {
  if (typeof window === 'undefined') {
    return;
  }
  if (!window.__androidBridgeResolve) {
    window.__androidBridgeResolve = (reqId: string, rawJson: string) => {
      const resolver = pendingRequests.get(reqId);
      if (!resolver) {
        return;
      }
      pendingRequests.delete(reqId);
      resolver(rawJson);
    };
  }
}

function nextReqId(): string {
  requestCounter += 1;
  return `req_${Date.now()}_${requestCounter}`;
}

function invokeAsync<T extends { ok: boolean; error?: string }>(
  invoke: (bridge: NativeAndroidBridge, reqId: string) => void,
  timeoutMs = 120_000,
): Promise<T> {
  if (typeof window === 'undefined' || !window.AndroidBridge) {
    return Promise.resolve({
      ok: false,
      error: 'Fitur ini hanya tersedia di aplikasi Android.',
    } as T);
  }

  ensureResolverHook();
  const bridge = window.AndroidBridge;
  const reqId = nextReqId();

  return new Promise<T>((resolve) => {
    const timer = window.setTimeout(() => {
      if (pendingRequests.delete(reqId)) {
        resolve({ ok: false, error: 'Permintaan ke Android melebihi batas waktu.' } as T);
      }
    }, timeoutMs);

    pendingRequests.set(reqId, (rawJson: string) => {
      window.clearTimeout(timer);
      try {
        resolve(JSON.parse(rawJson) as T);
      } catch {
        resolve({ ok: false, error: rawJson || 'Respons bridge Android tidak valid.' } as T);
      }
    });

    try {
      invoke(bridge, reqId);
    } catch (err) {
      window.clearTimeout(timer);
      pendingRequests.delete(reqId);
      const message = err instanceof Error ? err.message : String(err);
      resolve({ ok: false, error: message } as T);
    }
  });
}

export function isAndroidApp(): boolean {
  if (typeof window === 'undefined' || !window.AndroidBridge) {
    return false;
  }
  if (typeof window.AndroidBridge.isAndroid === 'function') {
    try {
      return Boolean(window.AndroidBridge.isAndroid());
    } catch {
      return true;
    }
  }
  return true;
}

export function saveClipToGallery(clipId: string, filename: string): Promise<BridgeActionResult> {
  return invokeAsync<BridgeActionResult>((bridge, reqId) => {
    if (typeof bridge.saveClipToGallery !== 'function') {
      throw new Error('saveClipToGallery tidak tersedia pada bridge Android.');
    }
    bridge.saveClipToGallery(reqId, clipId, filename);
  });
}

export function shareClip(clipId: string, caption: string): Promise<BridgeActionResult> {
  return invokeAsync<BridgeActionResult>((bridge, reqId) => {
    if (typeof bridge.shareClip !== 'function') {
      throw new Error('shareClip tidak tersedia pada bridge Android.');
    }
    bridge.shareClip(reqId, clipId, caption);
  });
}

export function pickCookiesFile(): Promise<BridgeCookiesResult> {
  return invokeAsync<BridgeCookiesResult>((bridge, reqId) => {
    if (typeof bridge.pickCookiesFile !== 'function') {
      throw new Error('pickCookiesFile tidak tersedia pada bridge Android.');
    }
    bridge.pickCookiesFile(reqId);
  });
}

export function updateYtDlp(): Promise<BridgeYtDlpUpdateResult> {
  return invokeAsync<BridgeYtDlpUpdateResult>(
    (bridge, reqId) => {
      if (typeof bridge.updateYtDlp !== 'function') {
        throw new Error('updateYtDlp tidak tersedia pada bridge Android.');
      }
      bridge.updateYtDlp(reqId);
    },
    180_000,
  );
}

export function checkAppUpdate(): Promise<BridgeAppUpdateResult> {
  return invokeAsync<BridgeAppUpdateResult>(
    (bridge, reqId) => {
      if (typeof bridge.checkAppUpdate !== 'function') {
        throw new Error('checkAppUpdate tidak tersedia pada bridge Android.');
      }
      bridge.checkAppUpdate(reqId);
    },
    60_000,
  );
}

export function openExternalUrl(url: string): void {
  if (typeof window !== 'undefined' && typeof window.AndroidBridge?.openExternalUrl === 'function') {
    window.AndroidBridge.openExternalUrl(url);
    return;
  }
  if (typeof window !== 'undefined') {
    window.open(url, '_blank', 'noopener,noreferrer');
  }
}
