// Screenshots with chrome.tabs.captureVisibleTab (needs activeTab, granted by the popup /
// context menu click). Full page = scroll, capture each screen, stitch on an OffscreenCanvas.

import { pageMetrics, captureScroll, captureRestore } from './inject.js';

/** captureVisibleTab is limited to 2 calls per second. */
const CAPTURE_GAP_MS = 550;
/** Canvas limits (Chrome: 32767 px per side). */
const MAX_SIDE = 30000;
const MAX_FRAMES = 80;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function run(tabId, func, args = []) {
  const [r] = await chrome.scripting.executeScript({ target: { tabId }, func, args });
  return r ? r.result : undefined;
}

async function dataUrlToBitmap(dataUrl) {
  const blob = await (await fetch(dataUrl)).blob();
  return createImageBitmap(blob);
}

/** Blob -> data: URL (service workers have no FileReader.readAsDataURL guarantees; do it by hand). */
export async function blobToDataUrl(blob) {
  const buf = new Uint8Array(await blob.arrayBuffer());
  let bin = '';
  const CH = 0x8000;
  for (let i = 0; i < buf.length; i += CH) bin += String.fromCharCode.apply(null, buf.subarray(i, i + CH));
  return `data:${blob.type || 'application/octet-stream'};base64,${btoa(bin)}`;
}

/** The visible part of the tab as a PNG data: URL. */
export async function captureVisible(tab) {
  return chrome.tabs.captureVisibleTab(tab.windowId, { format: 'png' });
}

/** The whole page as a PNG (JPEG when the PNG would be too large) data: URL. */
export async function captureFullPage(tab) {
  const m = await run(tab.id, pageMetrics);
  if (!m) throw new Error('cannot read the page');
  let canvas = null;
  let ctx = null;
  let scale = m.dpr;
  let lastCapture = 0;
  const cssH = Math.max(m.vh, Math.min(m.fullH, Math.floor(MAX_SIDE / m.dpr)));
  try {
    for (let i = 0, y = 0; i < MAX_FRAMES; i++) {
      const target = Math.min(y, Math.max(0, cssH - m.vh));
      const realY = await run(tab.id, captureScroll, [target, i > 0]);
      // Let lazy content / scroll-linked effects settle, and respect the capture rate limit.
      const wait = Math.max(i === 0 ? 120 : 300, CAPTURE_GAP_MS - (Date.now() - lastCapture));
      await sleep(wait);
      const shot = await chrome.tabs.captureVisibleTab(tab.windowId, { format: 'png' });
      lastCapture = Date.now();
      const bmp = await dataUrlToBitmap(shot);
      if (!canvas) {
        scale = bmp.width / m.vw;
        canvas = new OffscreenCanvas(bmp.width, Math.min(MAX_SIDE, Math.round(cssH * scale)));
        ctx = canvas.getContext('2d');
      }
      ctx.drawImage(bmp, 0, Math.round((realY || 0) * scale));
      bmp.close();
      if (target + m.vh >= cssH || realY < target - 2) break; // bottom reached
      y = target + m.vh;
    }
  } finally {
    await run(tab.id, captureRestore, [m.x, m.y]).catch(() => {});
  }
  let blob = await canvas.convertToBlob({ type: 'image/png' });
  if (blob.size > 40 * 1024 * 1024) blob = await canvas.convertToBlob({ type: 'image/jpeg', quality: 0.88 });
  return blobToDataUrl(blob);
}
