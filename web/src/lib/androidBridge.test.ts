import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  checkAppUpdate,
  isAndroidApp,
  pickCookiesFile,
  saveClipToGallery,
  shareClip,
  updateYtDlp,
} from './androidBridge';

describe('androidBridge', () => {
  const originalWindow = (globalThis as { window?: unknown }).window;

  beforeEach(() => {
    const fakeWindow = {
      setTimeout: globalThis.setTimeout.bind(globalThis),
      clearTimeout: globalThis.clearTimeout.bind(globalThis),
      open: vi.fn(),
    };
    Object.defineProperty(globalThis, 'window', {
      value: fakeWindow,
      configurable: true,
      writable: true,
    });
  });

  afterEach(() => {
    if (originalWindow === undefined) {
      delete (globalThis as { window?: unknown }).window;
    } else {
      Object.defineProperty(globalThis, 'window', {
        value: originalWindow,
        configurable: true,
        writable: true,
      });
    }
    vi.restoreAllMocks();
  });

  it('returns false and graceful errors when running outside Android WebView', async () => {
    expect(isAndroidApp()).toBe(false);
    const saved = await saveClipToGallery('clip-1', 'clip.mp4');
    expect(saved.ok).toBe(false);
    expect(saved.error).toContain('Android');

    const shared = await shareClip('clip-1', 'caption');
    expect(shared.ok).toBe(false);

    const cookies = await pickCookiesFile();
    expect(cookies.ok).toBe(false);

    const upd = await updateYtDlp();
    expect(upd.ok).toBe(false);

    const appUpd = await checkAppUpdate();
    expect(appUpd.ok).toBe(false);
  });

  it('resolves async bridge calls via window.__androidBridgeResolve', async () => {
    window.AndroidBridge = {
      isAndroid: () => true,
      saveClipToGallery: (reqId, clipId, filename) => {
        queueMicrotask(() => {
          window.__androidBridgeResolve?.(
            reqId,
            JSON.stringify({ ok: true, message: `Saved ${clipId}:${filename}` }),
          );
        });
      },
      shareClip: (reqId, clipId, caption) => {
        queueMicrotask(() => {
          window.__androidBridgeResolve?.(
            reqId,
            JSON.stringify({ ok: true, message: `Shared ${clipId} (${caption})` }),
          );
        });
      },
      pickCookiesFile: (reqId) => {
        queueMicrotask(() => {
          window.__androidBridgeResolve?.(
            reqId,
            JSON.stringify({
              ok: true,
              filename: 'cookies.txt',
              content: '# Netscape HTTP Cookie File',
            }),
          );
        });
      },
      updateYtDlp: (reqId) => {
        queueMicrotask(() => {
          window.__androidBridgeResolve?.(
            reqId,
            JSON.stringify({ ok: true, status: 'ALREADY_UP_TO_DATE' }),
          );
        });
      },
      checkAppUpdate: (reqId) => {
        queueMicrotask(() => {
          window.__androidBridgeResolve?.(
            reqId,
            JSON.stringify({
              ok: true,
              hasUpdate: false,
              message: 'Aplikasi sudah versi terbaru.',
            }),
          );
        });
      },
    };

    expect(isAndroidApp()).toBe(true);
    expect(await saveClipToGallery('c1', 'out.mp4')).toEqual({
      ok: true,
      message: 'Saved c1:out.mp4',
    });
    expect(await shareClip('c1', 'hi')).toEqual({
      ok: true,
      message: 'Shared c1 (hi)',
    });
    expect(await pickCookiesFile()).toEqual({
      ok: true,
      filename: 'cookies.txt',
      content: '# Netscape HTTP Cookie File',
    });
    expect(await updateYtDlp()).toEqual({
      ok: true,
      status: 'ALREADY_UP_TO_DATE',
    });
    expect(await checkAppUpdate()).toEqual({
      ok: true,
      hasUpdate: false,
      message: 'Aplikasi sudah versi terbaru.',
    });
  });
});
