// Talking to Kinora through the native messaging host "com.kinora.bridge" (kinora.exe).
// Protocol v1: {v, id, type, ...} -> {v, id, ok, ...} | {v, id, ok:false, error, message}.

export const HOST = 'com.kinora.bridge';
let seq = 0;

/** Send one request to Kinora. Always resolves (errors come back as {ok:false}). */
export function callKinora(msg) {
  const id = `${Date.now().toString(36)}-${(++seq).toString(36)}`;
  return new Promise((resolve) => {
    try {
      chrome.runtime.sendNativeMessage(HOST, { v: 1, id, ...msg }, (resp) => {
        const err = chrome.runtime.lastError;
        if (err) {
          resolve({ ok: false, error: 'not_connected', message: err.message || '' });
        } else if (!resp || typeof resp !== 'object') {
          resolve({ ok: false, error: 'failed', message: 'no answer' });
        } else {
          resolve(resp);
        }
      });
    } catch (e) {
      resolve({ ok: false, error: 'not_connected', message: String(e) });
    }
  });
}

/** Connection state for the popup: 'connected' | 'stopped' (host ok, Kinora not running) | 'missing'. */
export async function kinoraStatus() {
  const r = await callKinora({ type: 'ping' });
  if (r.ok && r.running) return { state: 'connected', version: r.version || '', ai: !!r.ai };
  if (r.ok) return { state: 'stopped', version: r.host_version || '' };
  return { state: 'missing', message: r.message || '' };
}

/** Localized text for an error answer. */
export function errorText(r) {
  const t = (k) => chrome.i18n.getMessage(k);
  switch (r && r.error) {
    case 'not_connected':
      return t('errNotConnected');
    case 'not_running':
      return t('errNotRunning');
    case 'not_configured':
      return t('errAiNotConfigured');
    case 'not_available':
      return t('errNotAvailable');
    case 'too_large':
      return t('errTooLarge');
    default:
      return t('errFailed') + (r && r.message ? ` (${String(r.message).slice(0, 300)})` : '');
  }
}
