// "Save all images": the images found on a page (collected by the popup), with size / type
// filters and selection; saved with chrome.downloads into a folder named after the page, or
// handed to Kinora's download manager.
import { callKinora, errorText } from './lib/bridge.js';

const t = (k, subs) => chrome.i18n.getMessage(k, subs) || k;
const $ = (id) => document.getElementById(id);
document.documentElement.dir = chrome.i18n.getMessage('@@bidi_dir') || 'ltr';
document.documentElement.lang = chrome.i18n.getUILanguage();
for (const el of document.querySelectorAll('[data-i18n]')) el.textContent = t(el.dataset.i18n);

const tabId = Number(new URLSearchParams(location.search).get('tab'));
let page = { title: '', url: '', images: [] };
const items = []; // {url, w, h, type, el, on}

function typeOf(url) {
  if (/^data:image\/(png|jpeg|webp|gif|svg)/i.test(url)) {
    const m = /^data:image\/(\w+)/i.exec(url)[1].toLowerCase();
    return m === 'jpeg' ? 'jpg' : m;
  }
  const path = url.split(/[?#]/)[0].toLowerCase();
  const ext = (path.match(/\.([a-z0-9]{2,5})$/) || [])[1] || '';
  if (ext === 'jpeg' || ext === 'jpg' || ext === 'jfif') return 'jpg';
  if (['png', 'webp', 'gif', 'svg'].includes(ext)) return ext;
  // Common query-based formats (CDNs).
  const fmt = /[?&](?:format|fm|f)=(jpe?g|png|webp|gif)/i.exec(url);
  if (fmt) return fmt[1].toLowerCase().startsWith('jp') ? 'jpg' : fmt[1].toLowerCase();
  return 'other';
}

export function safeName(s) {
  const n = String(s)
    .replace(/[\u0000-\u001f\u007f<>:"/\\|?*~]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/^[.\s]+|[.\s]+$/g, '')
    .slice(0, 80);
  return n || 'Kinora';
}

function fileName(url, i, type) {
  if (url.startsWith('data:')) return `image-${i + 1}.${type === 'other' ? 'png' : type}`;
  let base = '';
  try {
    base = decodeURIComponent(new URL(url).pathname.split('/').pop() || '');
  } catch {}
  base = safeName(base.replace(/\.[^.]*$/, '')) || `image-${i + 1}`;
  const ext = type === 'other' ? (/\.([a-z0-9]{2,5})$/i.exec(url.split(/[?#]/)[0]) || [])[1] || 'jpg' : type;
  return `${base}.${ext}`;
}

function filters() {
  const minW = Number($('minW').value) || 0;
  const minH = Number($('minH').value) || 0;
  const types = new Set([...document.querySelectorAll('[data-type]')].filter((c) => c.checked).map((c) => c.dataset.type));
  return (it) => types.has(it.type) && (it.w === 0 && it.h === 0 ? !it.loaded : it.w >= minW && it.h >= minH);
}

function refresh() {
  const ok = filters();
  let shown = 0;
  let selected = 0;
  for (const it of items) {
    const vis = ok(it);
    it.el.hidden = !vis;
    if (vis) shown++;
    if (vis && it.on) selected++;
  }
  $('count').textContent = t('galCount', [String(shown), String(items.length)]);
  $('save').textContent = t('galSave', [String(selected)]);
  $('kinora').textContent = t('galKinora', [String(selected)]);
  $('save').disabled = $('kinora').disabled = selected === 0;
}

function selectedItems() {
  const ok = filters();
  return items.filter((it) => it.on && ok(it));
}

function render() {
  $('pageTitle').textContent = page.title || page.url;
  document.title = `Kinora — ${page.title || ''}`;
  const grid = $('grid');
  page.images.forEach((im, i) => {
    const it = { url: im.url, w: im.w, h: im.h, type: typeOf(im.url), on: true, loaded: false };
    const tile = document.createElement('div');
    tile.className = 'tile on';
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.checked = true;
    const img = document.createElement('img');
    img.loading = 'lazy';
    img.referrerPolicy = 'no-referrer';
    img.alt = im.alt || '';
    img.src = im.url;
    const meta = document.createElement('div');
    meta.className = 'meta';
    const size = document.createElement('span');
    const kind = document.createElement('span');
    kind.textContent = it.type.toUpperCase();
    size.textContent = it.w ? `${it.w}×${it.h}` : '…';
    img.onload = () => {
      it.w = img.naturalWidth;
      it.h = img.naturalHeight;
      it.loaded = true;
      size.textContent = `${it.w}×${it.h}`;
      refresh();
    };
    img.onerror = () => {
      it.loaded = true;
      refresh();
    };
    const toggle = () => {
      it.on = !it.on;
      box.checked = it.on;
      tile.classList.toggle('on', it.on);
      refresh();
    };
    tile.onclick = (e) => {
      if (e.target !== box) toggle();
    };
    box.onchange = () => {
      it.on = box.checked;
      tile.classList.toggle('on', it.on);
      refresh();
    };
    meta.append(size, kind);
    tile.append(img, box, meta);
    grid.appendChild(tile);
    it.el = tile;
    it.index = i;
    items.push(it);
  });
  refresh();
}

function setAll(on) {
  const ok = filters();
  for (const it of items) {
    if (!ok(it)) continue;
    it.on = on;
    it.el.classList.toggle('on', on);
    it.el.querySelector('input').checked = on;
  }
  refresh();
}

$('all').onclick = () => setAll(true);
$('none').onclick = () => setAll(false);
for (const el of document.querySelectorAll('.bar input')) el.addEventListener('input', refresh);

$('save').onclick = async () => {
  const folder = safeName(page.title || new URL(page.url).hostname);
  const list = selectedItems();
  let n = 0;
  for (const it of list) {
    try {
      await chrome.downloads.download({ url: it.url, filename: `${folder}/${fileName(it.url, it.index, it.type)}`, conflictAction: 'uniquify' });
      n++;
    } catch {}
  }
  $('msg').textContent = t('galSaved', [String(n), folder]);
};

$('kinora').onclick = async () => {
  const list = selectedItems().filter((it) => /^https?:\/\//i.test(it.url));
  let n = 0;
  let last = null;
  for (const it of list) {
    const r = await callKinora({ type: 'download', url: it.url, referrer: /^https?:/i.test(page.url) ? page.url : undefined });
    if (r.ok) n++;
    else {
      last = r;
      if (r.error === 'not_connected' || r.error === 'not_running') break;
    }
  }
  $('msg').textContent = last && n === 0 ? errorText(last) : t('galSentKinora', [String(n)]);
};

(async () => {
  const key = `gallery_${tabId}`;
  const data = (await chrome.storage.session.get(key))[key];
  if (!data) {
    $('msg').textContent = t('imagesNone');
    return;
  }
  page = data;
  render();
})();
