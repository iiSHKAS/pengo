// Capture overlay for Wayland desktops that offer layer shell (KDE, Sway, Hyprland, ...).
// One page per output: a frozen frame, window picking, region selection and the same drawing
// tools as the GNOME overlay. Annotation coordinates are CSS pixels; `ratio` converts them to
// pixels of the frozen frame, so what is drawn here is exactly what gets saved.
import { invoke, listen } from './api.js';
import { t, setLanguage } from './i18n.js';
import { icon } from './icons.js';
import { renderAnnotations, renderShapes, canvasToPng, normRect, EFFECTS } from './annotate.js';

const $ = id => document.getElementById(id);

const TOOLS = ['select', 'rect', 'ellipse', 'line', 'arrow', 'pen', 'highlight', 'text', 'step', 'blur', 'pixelate', 'erase'];
const PALETTE = [
  [0.95, 0.23, 0.21], [1, 0.55, 0], [1, 0.84, 0.04], [0.2, 0.78, 0.35], [0, 0.74, 0.83],
  [0.2, 0.5, 1], [0.58, 0.35, 0.96], [0.96, 0.3, 0.66], [1, 1, 1], [0.1, 0.1, 0.12],
];
const WIDTHS = [2, 4, 6, 10];
const TEXT_SIZES = [['S', 18], ['M', 28], ['L', 44], ['XL', 72]];
const rgb = c => `rgb(${Math.round(c[0] * 255)}, ${Math.round(c[1] * 255)}, ${Math.round(c[2] * 255)})`;
const same = (a, b) => a.every((v, i) => Math.abs(v - b[i]) < 0.001);

const o = { color: PALETTE[0], width: 4, size: 28, bold: false, bg: 'none', strength: 1 };
let st, frozen, index = 0, ratio = 1;
let baseCtx;
let tool = 'select';
let anns = [];
let cur = null;                 // annotation being dragged
let press = null;               // select tool: {x, y, moved} in CSS px
let hover = null;               // window under the pointer (select tool)
let rect = null;                // region being dragged, image px
let entry = null;               // open text box {x, y}
let closing = false;
let drag = null;                // drawing in progress: {start, raw, anchor, axis, segEnd}
let shiftHeld = false;          // tracked from key events too: pointer events don't always carry it
let lastP = null;

const tf = () => ({ ox: 0, oy: 0, scale: ratio });
const toCss = v => v / ratio;
const point = e => [e.clientX, e.clientY];
const onBar = e => $('bar').contains(e.target);

// ---------------------------------------------------------------- start up

// The page stays loaded (hidden) between captures: Rust tells it when a new frozen frame is
// ready, it fetches the raw pixels, draws them and asks to be shown.
let token = 0;
let started = false;
let langSet = false;

async function begin() {
  if (started) return;
  started = true;
  try {
    // The pixels travel in parallel with the description; the language is read only once.
    const [next, raw] = await Promise.all([invoke('layer_state'), invoke('layer_frame')]);
    if (next.token === token) return;               // this capture is already on screen
    token = next.token;
    st = next;
    index = st.index;
    if (!langSet) {
      langSet = true;
      try { setLanguage((await invoke('get_settings')).language); } catch { setLanguage('auto'); }
    }
    const pixels = new Uint8ClampedArray(raw);
    frozen = document.createElement('canvas');
    frozen.width = st.width; frozen.height = st.height;
    frozen.getContext('2d').putImageData(new ImageData(pixels, st.width, st.height), 0, 0);
    $('base').width = st.width;
    $('base').height = st.height;
    baseCtx = $('base').getContext('2d', { willReadFrequently: true });
    // A fresh capture: forget everything about the previous one.
    clearLive(); anns = []; cur = null; drag = null; press = null; hover = null; rect = null; entry = null;
    closing = false; tool = 'select';
    $('txt').hidden = true;
    invoke('layer_typing', { active: false }).catch(() => {});
    document.body.classList.remove('drawing', 'typing');
    fit();
    redrawBase();
    buildBar();
    $('hint').textContent = t('ov.hint');
    $('hint').style.opacity = '1';
    clearTimeout(hintTimer);
    hintTimer = setTimeout(() => ($('hint').style.opacity = '0'), 4500);
    layout(null);
    // Everything is drawn: let Rust map the layer surface (it stays hidden until now).
    await invoke('layer_ready');
    window.focus();
  } finally {
    started = false;
  }
}
let hintTimer = 0;

function fit() {
  // A hidden window may report no size yet: fall back to the output's logical size.
  ratio = st.width / (innerWidth > 50 ? innerWidth : st.lw);
}

addEventListener('resize', () => {
  if (!st) return;
  fit();
  redrawBase();
  layout(rect || (hover ? { ...hover, win: hover } : null));
});

function redrawBase() {
  baseCtx.drawImage(frozen, 0, 0);
  renderAnnotations(baseCtx, anns, tf());
}

// The stroke in progress is a vector element, not canvas pixels: moving it repaints nothing but
// the shape itself, where a canvas had to copy a large bitmap to the screen on every frame (a
// thin diagonal line already cost 30 ms per frame). The finished shape is rasterised once into
// the base canvas by the same renderer that makes the saved image.
const NS = 'http://www.w3.org/2000/svg';
let liveEl = null;     // the SVG element(s) of the stroke being drawn
let liveHead = null;   // arrow head

function svgEl(name, attrs) {
  const e = document.createElementNS(NS, name);
  for (const k in attrs) e.setAttribute(k, attrs[k]);
  return e;
}

function liveStart(a) {
  const root = $('live');
  const stroke = rgb(a.color);
  const common = { fill: 'none', stroke, 'stroke-width': a.width ?? 4, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' };
  switch (a.type) {
    case 'rect': liveEl = svgEl('rect', common); break;
    case 'ellipse': liveEl = svgEl('rect', common); break;   // a rect with radii = half its size is an ellipse, and paints faster than <ellipse>
    case 'line': liveEl = svgEl('line', common); break;
    case 'arrow':
      liveEl = svgEl('line', common);
      liveHead = svgEl('polygon', { fill: stroke, stroke, 'stroke-width': 1.2, 'stroke-linejoin': 'round' });
      break;
    case 'pen': liveEl = svgEl('path', common); break;
    case 'highlight':
      liveEl = svgEl('path', { ...common, 'stroke-width': (a.width ?? 4) * 4, 'stroke-linecap': 'butt', opacity: 0.85, style: 'mix-blend-mode: multiply' });
      break;
    default:   // blur / pixelate / erase: show the area until the effect is computed
      liveEl = svgEl('rect', { fill: 'rgba(255,255,255,.08)', stroke: '#fff', 'stroke-width': 2, 'stroke-dasharray': '8 6' });
  }
  // Speed over smoothness while the shape is still being dragged; the saved result is anti-aliased.
  for (const e of [liveEl, liveHead]) e?.setAttribute('shape-rendering', 'optimizeSpeed');
  root.replaceChildren(...[liveEl, liveHead].filter(Boolean));
}

function redrawLive() {
  if (!cur || !liveEl) return;
  const pts = cur.pts, p0 = pts[0], p1 = pts[pts.length - 1];
  const set = (e, o) => { for (const k in o) e.setAttribute(k, o[k]); };
  switch (cur.type) {
    case 'rect': case 'blur': case 'pixelate': case 'erase': {
      const r = normRect(p0, p1);
      set(liveEl, { x: r.x, y: r.y, width: r.w, height: r.h });
      break;
    }
    case 'ellipse': {
      const r = normRect(p0, p1);
      set(liveEl, { x: r.x, y: r.y, width: r.w, height: r.h, rx: r.w / 2, ry: r.h / 2 });
      break;
    }
    case 'line': set(liveEl, { x1: p0[0], y1: p0[1], x2: p1[0], y2: p1[1] }); break;
    case 'arrow': {
      const dx = p1[0] - p0[0], dy = p1[1] - p0[1], dist = Math.hypot(dx, dy);
      let end = p1;
      if (dist > 1) {
        // Same head geometry as annotate.js.
        const ux = dx / dist, uy = dy / dist;
        const L = Math.min(13 + (cur.width ?? 4) * 3.4, dist * .8), hw = L * .46;
        const nx = -uy, ny = ux, bx = p1[0] - ux * L, by = p1[1] - uy * L;
        end = [bx + ux * L * .26, by + uy * L * .26];
        const head = [p1, [bx + nx * hw, by + ny * hw], end, [bx - nx * hw, by - ny * hw]];
        liveHead.setAttribute('points', head.map(p => p.join(',')).join(' '));
      }
      set(liveEl, { x1: p0[0], y1: p0[1], x2: end[0], y2: end[1] });
      break;
    }
    default: {   // pen / highlight
      let d = `M${p0[0]} ${p0[1]}`;
      if (pts.length === 1) d += ` L${p0[0] + .1} ${p0[1]}`;
      for (let i = 1; i < pts.length; i++) d += ` L${pts[i][0]} ${pts[i][1]}`;
      liveEl.setAttribute('d', d);
    }
  }
}

function clearLive() {
  $('live').replaceChildren();
  liveEl = liveHead = null;
}

/** Puts a finished annotation on the picture. Only an effect needs everything redrawn (it
 *  samples the frozen pixels); a shape is simply drawn on top. */
function commit(a) {
  anns.push(a);
  if (EFFECTS.includes(a.type)) redrawBase(); else renderShapes(baseCtx, [a], tf());
  const undo = $('bar').querySelector('[data-act=undo]');
  if (undo) undo.disabled = false;
}

// Pointer events can arrive far faster than the screen refreshes: update state at once, paint
// at most once per frame.
let frame = 0, pendingLayout, pendingLive = false;
function schedulePaint() {
  if (frame) return;
  frame = requestAnimationFrame(() => {
    frame = 0;
    if (pendingLayout !== undefined) { layout(pendingLayout); pendingLayout = undefined; }
    if (pendingLive) { pendingLive = false; redrawLive(); }
  });
}

// ---------------------------------------------------------------- dimming + selection frame

function layout(r) {
  const W = innerWidth, H = innerHeight;
  const set = (id, x, y, w, h) =>
    Object.assign($(id).style, { left: `${x}px`, top: `${y}px`, width: `${Math.max(0, w)}px`, height: `${Math.max(0, h)}px` });
  const sel = $('sel');
  if (!r) {
    set('d-t', 0, 0, 0, 0); set('d-b', 0, 0, 0, 0); set('d-l', 0, 0, 0, 0); set('d-r', 0, 0, 0, 0);
    sel.hidden = true;
    return;
  }
  const x = toCss(r.x), y = toCss(r.y), w = toCss(r.w), h = toCss(r.h);
  set('d-t', 0, 0, W, y);
  set('d-b', 0, y + h, W, H - y - h);
  set('d-l', 0, y, x, h);
  set('d-r', x + w, y, W - x - w, h);
  sel.hidden = false;
  sel.classList.toggle('bottom', y < 30);
  Object.assign(sel.style, { left: `${x}px`, top: `${y}px`, width: `${w}px`, height: `${h}px` });
  $('tag').textContent = `${r.win ? (r.win.app || r.win.title) + '  ' : ''}${Math.round(r.w)} × ${Math.round(r.h)}`;
}

const winAt = (px, py) => st.windows.find(w => px >= w.x && px < w.x + w.w && py >= w.y && py < w.y + w.h) || null;

// ---------------------------------------------------------------- toolbar

function swatch(c) {
  return `<button class="sw ${same(c, o.color) ? 'on' : ''}" data-color="${c.join(',')}" style="--c:${rgb(c)}" title="${rgb(c)}"></button>`;
}

function seg(key, items, value) {
  return items.map(([v, label]) => `<button class="seg ${v === value ? 'on' : ''}" data-opt="${key}" data-val="${v}">${label}</button>`).join('');
}

function buildBar() {
  const rows = [];
  rows.push(`<div class="row">
    ${TOOLS.map(id => `<button class="${id === tool ? 'on' : ''}" data-tool="${id}" title="${t('ed.tool.' + id)}">${icon(id, 19)}</button>`).join('')}
    <span class="sep"></span>
    <button data-act="undo" title="${t('ed.undo')} (Ctrl+Z)" ${anns.length ? '' : 'disabled'}>${icon('undo', 18)}</button>
    <button data-act="cancel" title="${t('ov.cancel')} (Esc)">${icon('close', 18)}</button>
  </div>`);
  const opts = [];
  if (!['select', 'blur', 'pixelate', 'erase'].includes(tool)) {
    opts.push(`<span class="lbl">${t('ed.color')}</span>${PALETTE.map(swatch).join('')}`);
    if (tool === 'text') {
      opts.push(`<span class="sep"></span>${seg('size', TEXT_SIZES.map(([l, v]) => [v, l]), o.size)}`);
      opts.push(`<button class="seg ${o.bold ? 'on' : ''}" data-opt="bold" data-val="${o.bold ? 0 : 1}" title="${t('ed.bold')}">${icon('bold', 15)}</button>`);
      opts.push(seg('bg', [['none', t('ed.bg.none')], ['dark', t('ed.bg.dark')], ['light', t('ed.bg.light')]], o.bg));
    } else if (tool !== 'step') {
      opts.push(`<span class="sep"></span>${seg('width', WIDTHS.map(w => [w, w]), o.width)}`);
    }
  }
  if (['blur', 'pixelate', 'erase'].includes(tool) && tool !== 'erase') {
    opts.push(`<span class="lbl">${t('ed.strength')}</span>${seg('strength', [[0, t('ed.low')], [1, t('ed.medium')], [2, t('ed.high')]], o.strength)}`);
  }
  const shiftHint = { rect: 'ed.shift.square', ellipse: 'ed.shift.square', line: 'ed.shift.line', arrow: 'ed.shift.line', pen: 'ed.shift.line', highlight: 'ed.shift.line' }[tool];
  if (shiftHint) opts.push(`<span class="sep"></span><span class="lbl">${icon('keyboard', 14)} ${t(shiftHint)}</span>`);
  if (opts.length) rows.push(`<div class="row">${opts.join('')}</div>`);
  $('bar').innerHTML = rows.join('');
}

$('bar').addEventListener('click', e => {
  const b = e.target.closest('button');
  if (!b) return;
  if (b.dataset.tool) setTool(b.dataset.tool);
  else if (b.dataset.color) { o.color = b.dataset.color.split(',').map(Number); commitText(true); buildBar(); }
  else if (b.dataset.opt) {
    const v = b.dataset.val;
    if (b.dataset.opt === 'bold') o.bold = v === '1';
    else if (b.dataset.opt === 'bg') o.bg = v;
    else o[b.dataset.opt] = Number(v);
    styleEntry();
    buildBar();
  } else if (b.dataset.act === 'undo') undo();
  else if (b.dataset.act === 'cancel') cancel();
});

function setTool(id) {
  commitText(true);
  tool = id;
  document.body.classList.toggle('drawing', id !== 'select');
  document.body.classList.toggle('typing', id === 'text');
  if (id !== 'select') { hover = null; layout(null); }
  buildBar();
}

function undo() {
  commitText(true);
  if (!anns.length) return;
  anns.pop();
  redrawBase();
  buildBar();
}

// ---------------------------------------------------------------- text entry

function styleEntry() {
  if (!entry) return;
  Object.assign($('txt').style, {
    fontSize: `${o.size}px`, fontWeight: o.bold ? 700 : 400, color: rgb(o.color),
  });
}

function beginText(x, y) {
  const box = $('txt');
  entry = { x, y };
  invoke('layer_typing', { active: true }).catch(() => {});
  box.value = '';
  box.hidden = false;
  Object.assign(box.style, { left: `${x - 6}px`, top: `${y - 4}px` });
  styleEntry();
  autosize();
  box.focus();
}

function autosize() {
  const box = $('txt');
  box.rows = Math.max(1, box.value.split('\n').length);
  box.style.height = 'auto';
  box.style.height = `${box.scrollHeight}px`;
}

$('txt').addEventListener('input', autosize);
$('txt').addEventListener('keydown', e => {
  e.stopPropagation();
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); commitText(true); }
  else if (e.key === 'Escape') { e.preventDefault(); commitText(false); }
});

function commitText(keep) {
  if (!entry) return;
  const box = $('txt');
  const text = box.value.replace(/\s+$/, '');
  if (keep && text) {
    commit({ type: 'text', pts: [[entry.x, entry.y]], color: o.color, size: o.size, bold: o.bold, bg: o.bg, text });
  }
  entry = null;
  invoke('layer_typing', { active: false }).catch(() => {});
  box.hidden = true;
  box.value = '';
}

// ---------------------------------------------------------------- pointer

addEventListener('mousemove', e => {
  if (!st || onBar(e)) return;
  const [cx, cy] = point(e);
  if (tool === 'select') {
    const px = cx * ratio, py = cy * ratio;
    if (press) {
      const x0 = Math.min(press.x, px), y0 = Math.min(press.y, py);
      rect = { x: x0, y: y0, w: Math.abs(px - press.x), h: Math.abs(py - press.y) };
      press.moved = press.moved || rect.w > 4 || rect.h > 4;
      if (press.moved) { pendingLayout = rect; schedulePaint(); }
    } else {
      const next = winAt(px, py);
      if (next !== hover) {
        hover = next;
        pendingLayout = hover ? { x: hover.x, y: hover.y, w: hover.w, h: hover.h, win: hover } : null;
        schedulePaint();
      }
    }
    return;
  }
  if (!cur) return;
  lastP = [cx, cy];
  if (e.shiftKey) shiftHeld = true;
  applyMove(lastP);
});

/** Shift on rectangle / ellipse: a perfect square / circle. */
function constrain(a, p) {
  const dx = p[0] - a[0], dy = p[1] - a[1];
  const m = Math.max(Math.abs(dx), Math.abs(dy));
  return [a[0] + Math.sign(dx || 1) * m, a[1] + Math.sign(dy || 1) * m];
}

/** Shift on lines / pen / marker: lock to horizontal or vertical, whichever way the mouse is
 *  travelling. The axis follows the dominant displacement with hysteresis, so jitter near the
 *  start can't flip it and only a clearly different direction switches it. */
function axisLock(d, anchor, p) {
  const dx = p[0] - anchor[0], dy = p[1] - anchor[1];
  const ax = Math.abs(dx), ay = Math.abs(dy);
  if (Math.max(ax, ay) >= 3) {
    if (!d.axis) d.axis = ax >= ay ? 'h' : 'v';
    else if (d.axis === 'h' && ay > ax * 1.6) d.axis = 'v';
    else if (d.axis === 'v' && ax > ay * 1.6) d.axis = 'h';
  }
  if (d.axis === 'h') return [p[0], anchor[1]];
  if (d.axis === 'v') return [anchor[0], p[1]];
  return [anchor[0], anchor[1]];
}

/** Updates the stroke in progress for pointer position `p` (also re-run when Shift toggles). */
function applyMove(p) {
  if (!cur || !drag) return;
  const d = drag;
  if (cur.type === 'pen' || cur.type === 'highlight') {
    const raw = d.raw ??= [d.start];
    if (shiftHeld) {
      // A straight segment from where Shift went down; the freehand part stays untouched.
      d.anchor ??= raw[raw.length - 1];
      d.segEnd = axisLock(d, d.anchor, p);
      cur.pts = [...raw, d.segEnd];
    } else {
      if (d.segEnd) { raw.push(d.segEnd); d.segEnd = d.anchor = d.axis = null; }   // go on freehand from the end of the line
      const last = raw[raw.length - 1];
      if (Math.hypot(p[0] - last[0], p[1] - last[1]) > 1.5) raw.push(p);
      cur.pts = raw.slice();
    }
  } else if (cur.type === 'line' || cur.type === 'arrow') {
    cur.pts[1] = shiftHeld ? axisLock(d, d.start, p) : p;
  } else {
    cur.pts[1] = shiftHeld ? constrain(d.start, p) : p;
  }
  pendingLive = true;
  schedulePaint();
}

function onShiftKey(e) {
  if (e.key !== 'Shift') return;
  const down = e.type === 'keydown';
  if (shiftHeld === down) return;
  shiftHeld = down;
  if (drag) { drag.axis = null; if (down) drag.anchor = null; }
  if (drag && lastP) applyMove(lastP);   // takes effect at once, even without moving the mouse
}
// Rust hands these keys over directly: WebKit drops the first key after the window is shown again.
window.__pengoKey = (type, key, ctrl) => {
  if (!st) return;
  if (key === 'Shift') { onShiftKey({ key: 'Shift', type: type === 'down' ? 'keydown' : 'keyup' }); return; }
  if (type !== 'down') return;
  if (key === 'Escape') cancel();
  else if (key === 'z' && ctrl) undo();
  else if (tool === 'select' && (key === ' ' || key === 'Enter')) finish({ x: 0, y: 0, w: st.width, h: st.height }, 'Screen');
};

addEventListener('keydown', onShiftKey, true);
addEventListener('keyup', onShiftKey, true);
addEventListener('blur', () => { shiftHeld = false; });

addEventListener('mousedown', e => {
  if (e.button !== 0 || !st || onBar(e)) return;
  if (entry && e.target !== $('txt')) commitText(true);
  const [cx, cy] = point(e);
  if (tool === 'select') {
    press = { x: cx * ratio, y: cy * ratio, moved: false };
    rect = null;
  } else if (tool === 'text') {
    beginText(cx, cy);
    e.preventDefault();
  } else if (tool === 'step') {
    const n = anns.filter(a => a.type === 'step').length + 1;
    commit({ type: 'step', color: o.color, width: o.width, pts: [[cx, cy]], n, r: 11 + o.width * 1.5 });
  } else {
    const pts = tool === 'pen' || tool === 'highlight' ? [[cx, cy]] : [[cx, cy], [cx, cy]];
    cur = { type: tool, color: o.color, width: o.width, strength: o.strength, pts };
    drag = { start: [cx, cy] };
    liveStart(cur);
    lastP = [cx, cy];
    if (e.shiftKey) shiftHeld = true;
    redrawLive();
  }
});

addEventListener('mouseup', e => {
  if (e.button !== 0 || !st) return;
  if (tool === 'select') {
    if (!press) return;
    const p = press;
    press = null;
    if (p.moved && rect && rect.w >= 4 && rect.h >= 4) finish(rect, 'Region');
    else if (hover) finish(hover, hover.app || 'Window');
    return;
  }
  if (!cur) return;
  const a = cur;
  cur = null;
  drag = null;
  const p0 = a.pts[0], p1 = a.pts[a.pts.length - 1];
  const stroke = a.type === 'pen' || a.type === 'highlight';
  if (stroke || Math.hypot(p1[0] - p0[0], p1[1] - p0[1]) >= 4) {
    commit(a);
  }
  clearLive();
});

addEventListener('contextmenu', e => { e.preventDefault(); cancel(); });

addEventListener('keydown', e => {
  if (e.key === 'Escape') cancel();
  else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); undo(); }
  else if (tool === 'select' && (e.key === ' ' || e.key === 'Enter')) {
    e.preventDefault();
    finish({ x: 0, y: 0, w: st.width, h: st.height }, 'Screen');
  }
});

// ---------------------------------------------------------------- finish

async function finish(r, label) {
  if (closing) return;
  closing = true;
  const x = Math.round(r.x), y = Math.round(r.y), w = Math.round(r.w), h = Math.round(r.h);
  try {
    if (!anns.length) {
      await invoke('layer_done', { pick: { output: index, x, y, w, h, label } });
      return;
    }
    // Drawings: the page already holds the exact pixels, send the cropped result.
    const c = document.createElement('canvas');
    c.width = Math.max(1, w); c.height = Math.max(1, h);
    c.getContext('2d').drawImage($('base'), x, y, w, h, 0, 0, w, h);
    await invoke('layer_finish', await canvasToPng(c), { headers: { 'x-label': encodeURIComponent(label) } });
  } catch (e) {
    closing = false;
    invoke('js_log', { message: `overlay: ${e}` });
  }
}

function cancel() {
  if (entry) { commitText(false); return; }
  if (closing) return;
  closing = true;
  invoke('layer_done', { pick: null }).catch(() => { closing = false; });
}

// The window list arrives a little after the frame: update only that.
listen('layer-windows', async () => {
  try {
    const next = await invoke('layer_state');
    if (st && next.token === st.token) st.windows = next.windows;
  } catch {}
});
listen('layer-begin', () => begin().catch(e => invoke('js_log', { message: `overlay: ${e}` })));
// A page built in the middle of a capture (the monitors changed) has missed the event.
begin().catch(() => {});
addEventListener('error', e => invoke('js_log', { message: `overlay: ${e.message}` }));
