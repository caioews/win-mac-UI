/* DesktopHut bridge — one settings layer for DesktopHut, Wallpaper Engine and Lively.
   Loads first. Reads window.DH_CFG (properties from project.json, English labels, credits). */
(function () {
  'use strict';
  const C = window.DH_CFG || { id: 'wp', props: {} };
  const KEY = 'dh.port.' + C.id;
  const P = C.props;
  const names = Object.keys(P).sort((a, b) => (P[a].order || 0) - (P[b].order || 0));
  let store = {};
  try { store = JSON.parse(localStorage.getItem(KEY) || '{}') || {}; } catch (e) { store = {}; }
  const val = {};
  names.forEach((k) => { val[k] = k in store ? store[k] : P[k].value; });
  const XD = { dhclock: true, dhclocksize: 55, dhclockpos: 'topleft', dhclock24: true };
  const X = Object.assign({}, XD, store.__x || {});
  const save = () => { try { localStorage.setItem(KEY, JSON.stringify(Object.assign({}, val, { __x: X }))); } catch (e) {} };

  // ---- which host are we in?
  let host = null;
  const weNative = typeof window.wallpaperRegisterAudioListener === 'function' || /wallpaper ?engine/i.test(navigator.userAgent);
  if (weNative) host = 'we';
  if (/lively/i.test(navigator.userAgent)) host = 'lively';

  // ---- audio: DesktopHut's window.dh.onAudio feeds wallpapers written for Wallpaper Engine
  if (!weNative) {
    const cbs = [];
    window.wallpaperRegisterAudioListener = (f) => { cbs.push(f); };
    const hook = () => {
      if (window.dh && typeof window.dh.onAudio === 'function') {
        window.dh.onAudio((a) => { const arr = new Array(128); for (let i = 0; i < 128; i++) arr[i] = +a[i] || 0; cbs.forEach((f) => { try { f(arr); } catch (e) {} }); });
        return true;
      }
      return false;
    };
    if (!hook()) addEventListener('load', hook);
  }

  // ---- every property object the page installs is wrapped, so our own keys (clock) are caught in every host
  let listener = window.wallpaperPropertyListener;
  const wrap = (L) => {
    if (!L || L.__dh || typeof L.applyUserProperties !== 'function') return L;
    const orig = L.applyUserProperties;
    L.applyUserProperties = function (p) {
      let touched = false;
      for (const k in XD) if (p && p[k]) { X[k] = p[k].value; touched = true; }
      for (const k in p || {}) if (k in val) val[k] = p[k].value;
      if (touched) clockApply();
      refresh();
      return orig.call(this, p);
    };
    L.__dh = true;
    return L;
  };
  try {
    Object.defineProperty(window, 'wallpaperPropertyListener', {
      configurable: true,
      get() { return listener; },
      set(v) { listener = wrap(v); },
    });
  } catch (e) {}
  const toWE = (o) => { const r = {}; for (const k in o) r[k] = { value: o[k] }; return r; };
  const push = (o) => {
    const L = window.wallpaperPropertyListener;
    if (L && L.applyUserProperties) try { L.applyUserProperties(toWE(o)); } catch (e) { console.error(e); }
  };

  // ---- Lively: names match project.json; dropdowns arrive as an index, colours as #hex
  window.livelyPropertyListener = function (name, v) {
    if (host !== 'lively') { host = 'lively'; hideUI(); }
    if (name in XD) {
      if (name === 'dhclockpos') v = ['topleft', 'topright', 'center', 'bottomleft'][+v] || 'topleft';
      X[name] = v; clockApply(); return;
    }
    const p = P[name]; if (!p) return;
    let w = v;
    if (p.type === 'combo') w = (p.options[+v] || p.options[0]).value;
    else if (p.type === 'color') { const h = String(v).replace('#', ''); w = [0, 2, 4].map((i) => (parseInt(h.substr(i, 2), 16) / 255).toFixed(4)).join(' '); }
    else if (p.type === 'bool') w = v === true || v === 'true';
    val[name] = w; push({ [name]: w });
  };

  // ================= UI =================
  const css = document.createElement('style');
  css.textContent = `#dhgear{position:fixed;right:24px;bottom:24px;width:52px;height:52px;border-radius:50%;border:1px solid var(--line);background:var(--glass);backdrop-filter:blur(20px) saturate(1.6);-webkit-backdrop-filter:blur(20px) saturate(1.6);color:var(--ink);display:grid;place-items:center;cursor:pointer;z-index:9;transition:opacity .6s,transform .4s;box-shadow:inset 0 1px 0 rgba(255,255,255,.25),0 10px 30px rgba(0,0,0,.35)}
#dhgear:hover{transform:rotate(45deg)}
#dhgear:focus-visible,#dhpanel :focus-visible{outline:2px solid var(--acc);outline-offset:2px}
#dhgear.idle{opacity:0;pointer-events:none;visibility:hidden;transition:opacity .6s,visibility 0s .6s}
#dhpanel{position:fixed;top:20px;right:20px;bottom:20px;width:360px;max-width:calc(100vw - 40px);z-index:10;display:flex;flex-direction:column;border-radius:28px;background:rgba(14,18,32,.42);border:1px solid var(--line);backdrop-filter:blur(40px) saturate(1.8);-webkit-backdrop-filter:blur(40px) saturate(1.8);box-shadow:inset 0 1px 0 rgba(255,255,255,.22),inset 0 -1px 0 rgba(255,255,255,.05),0 30px 80px rgba(0,0,0,.5);transform:translateX(calc(100% + 40px));opacity:0;transition:transform .6s cubic-bezier(.2,.9,.2,1),opacity .4s}
#dhpanel:not(.open){visibility:hidden;transition:transform .6s cubic-bezier(.2,.9,.2,1),opacity .4s,visibility 0s .6s}
#dhpanel.open{transform:none;opacity:1}
#dhpanel header{display:flex;align-items:center;justify-content:space-between;padding:20px 22px 10px}
#dhpanel h2{margin:0;font-size:22px;font-weight:500;letter-spacing:-.01em}
#dhpanel header button{width:36px;height:36px;border-radius:50%;border:0;background:rgba(255,255,255,.08);color:var(--ink);font-size:20px;cursor:pointer}
#dhpanel .body{overflow-y:auto;padding:4px 22px 22px;scrollbar-width:thin;scrollbar-color:rgba(255,255,255,.2) transparent}
#dhpanel .sec{margin-top:18px}
#dhpanel .sec h3{margin:0 0 8px;font-size:13px;font-weight:500;color:var(--dim)}
#dhpanel .row{display:flex;align-items:center;justify-content:space-between;gap:12px;min-height:44px;padding:4px 0;border-bottom:1px solid rgba(255,255,255,.06)}
#dhpanel .row label{font-size:15px;font-weight:300}
#dhpanel .row output{font-size:13px;color:var(--dim);width:3.2em;text-align:right}
#dhpanel .seg{display:flex;flex-wrap:wrap;gap:4px;padding:3px;border-radius:14px;background:rgba(0,0,0,.25)}
#dhpanel .seg button{border:0;padding:7px 10px;border-radius:11px;background:transparent;color:var(--dim);font:inherit;font-size:13px;cursor:pointer}
#dhpanel .seg button.on{background:rgba(255,255,255,.16);color:var(--ink);box-shadow:inset 0 1px 0 rgba(255,255,255,.2)}
#dhpanel .row.stack{flex-direction:column;align-items:stretch}
#dhpanel .sw{position:relative;width:50px;height:30px;flex:none;appearance:none;-webkit-appearance:none;border-radius:999px;background:rgba(255,255,255,.14);cursor:pointer;transition:background .25s;margin:0}
#dhpanel .sw::after{content:"";position:absolute;top:3px;left:3px;width:24px;height:24px;border-radius:50%;background:#fff;box-shadow:0 2px 6px rgba(0,0,0,.35);transition:transform .25s}
#dhpanel .sw:checked{background:var(--acc)}
#dhpanel .sw:checked::after{transform:translateX(20px)}
#dhpanel .rng{display:flex;align-items:center;gap:8px;width:52%}
#dhpanel input[type=range]{width:100%;appearance:none;-webkit-appearance:none;height:28px;background:transparent;cursor:pointer;margin:0}
#dhpanel input[type=range]::-webkit-slider-runnable-track{height:4px;border-radius:4px;background:rgba(255,255,255,.18)}
#dhpanel input[type=range]::-webkit-slider-thumb{-webkit-appearance:none;width:20px;height:20px;margin-top:-8px;border-radius:50%;background:#fff;box-shadow:0 2px 8px rgba(0,0,0,.4)}
#dhpanel input[type=range]::-moz-range-track{height:4px;border-radius:4px;background:rgba(255,255,255,.18)}
#dhpanel input[type=range]::-moz-range-thumb{width:20px;height:20px;border:0;border-radius:50%;background:#fff}
#dhpanel .themes{display:grid;grid-template-columns:repeat(5,minmax(0,1fr));gap:8px;padding:4px 0 10px}
#dhpanel .themes button{aspect-ratio:1;border-radius:16px;border:2px solid transparent;cursor:pointer;position:relative}
#dhpanel .themes button.on{border-color:#fff}
#dhpanel .themes button span{position:absolute;inset:auto 0 -20px;font-size:11px;color:var(--dim);white-space:nowrap;text-align:center}
#dhpanel .themes{margin-bottom:26px}
#dhpanel.open~#dhgear,body:has(#dhpanel.open) #dhgear{opacity:0;pointer-events:none}
#dhpanel .foot{display:flex;gap:8px;margin-top:22px}
#dhpanel .foot button{flex:1;min-height:44px;border-radius:14px;border:1px solid var(--line);background:rgba(255,255,255,.06);color:var(--ink);font:inherit;cursor:pointer}
#dhpanel .note{font-size:12px;color:var(--dim);margin-top:14px}
#dhpanel .credits{margin-top:22px;padding-top:16px;border-top:1px solid var(--line)}
#dhpanel .credits h3{margin:0 0 10px;font-size:13px;font-weight:500;color:var(--dim)}
#dhpanel .credits a{display:grid;grid-template-columns:1fr auto;align-items:center;min-height:56px;padding:10px 16px;border-radius:16px;background:linear-gradient(135deg,rgba(255,255,255,.12),rgba(255,255,255,.04));border:1px solid var(--line);color:var(--ink);text-decoration:none;box-shadow:inset 0 1px 0 rgba(255,255,255,.2);transition:background .2s}
#dhpanel .credits a:hover{background:rgba(255,255,255,.16)}
#dhpanel .credits a b{font-weight:600;font-size:16px}
#dhpanel .credits a span{grid-row:2;font-size:12px;color:var(--dim)}
#dhpanel .credits a i{grid-row:1/3;grid-column:2;font-style:normal;color:var(--acc);font-size:18px}
#dhpanel .credits p{margin:10px 0 0;font-size:12px;color:var(--dim)}
@font-face{font-family:Outfit;font-weight:300;src:url(fonts/outfit-latin-300-normal.woff2) format('woff2')}
@font-face{font-family:Outfit;font-weight:500;src:url(fonts/outfit-latin-500-normal.woff2) format('woff2')}
@font-face{font-family:Outfit;font-weight:600;src:url(fonts/outfit-latin-600-normal.woff2) format('woff2')}
:root{--glass:rgba(255,255,255,.07);--line:rgba(255,255,255,.14);--ink:#f2f5ff;--dim:rgba(235,240,255,.6);--acc:${C.accent || '#8fc4ff'}}
html,body,canvas,body *{cursor:default!important}
#dhgear,#dhpanel{font:15px/1.4 Outfit,"Segoe UI",system-ui,sans-serif;color:var(--ink);user-select:none;-webkit-user-select:none}
#dhgear{z-index:2147483600}#dhpanel{z-index:2147483601}
#dhgear,#dhpanel *{box-sizing:border-box}
#dhpanel select{width:52%;min-height:34px;border-radius:12px;border:1px solid var(--line);background:rgba(0,0,0,.35);color:var(--ink);font:inherit;font-size:13px;padding:0 10px}
#dhpanel input[type=color]{width:46px;height:30px;border:1px solid var(--line);border-radius:10px;background:none;padding:2px}
#dhpanel .row.hide{display:none}
#dhclock{position:fixed;z-index:2147483000;pointer-events:none;font-family:Outfit,"Segoe UI",system-ui,sans-serif;line-height:.92;transition:opacity .6s}
#dhclock .t{font-weight:600;letter-spacing:-.02em;color:transparent;background:linear-gradient(180deg,rgba(255,255,255,.97) 0%,rgba(255,255,255,.78) 48%,rgba(225,232,255,.5) 100%);-webkit-background-clip:text;background-clip:text;-webkit-text-stroke:1px rgba(255,255,255,.55);filter:drop-shadow(0 .06em .12em rgba(0,0,0,.35)) drop-shadow(0 0 .02em rgba(255,255,255,.35))}
#dhclock .d{font-weight:500;letter-spacing:.01em;color:rgba(255,255,255,.88);text-shadow:0 1px 8px rgba(0,0,0,.45);margin:0 0 .35em .08em}
#dhclock.topleft{left:4.2vw;top:6vh}#dhclock.topright{right:4.2vw;top:6vh;text-align:right}
#dhclock.center{left:50%;top:9vh;transform:translateX(-50%);text-align:center}#dhclock.bottomleft{left:4.2vw;bottom:7vh}
#dhclock.off{opacity:0}`;
  const GEAR = '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6"><circle cx="12" cy="12" r="3.2"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/></svg>';
  let clockEl, gear, panel, pbody, rows = {};
  const pad = (n) => String(n).padStart(2, '0');
  const tick = () => {
    if (!clockEl) return;
    const d = new Date(); let h = d.getHours();
    if (!(X.dhclock24 === true || X.dhclock24 === 'true')) h = h % 12 || 12;
    clockEl.querySelector('.t').textContent = pad(h) + ':' + pad(d.getMinutes());
    clockEl.querySelector('.d').textContent = d.toLocaleDateString(undefined, { weekday: 'long', month: 'long', day: 'numeric' });
  };
  function clockApply() {
    if (!clockEl) return;
    const on = X.dhclock === true || X.dhclock === 'true';
    const pos = ['topleft', 'topright', 'center', 'bottomleft'].includes(X.dhclockpos) ? X.dhclockpos : 'topleft';
    clockEl.className = pos + (on ? '' : ' off');
    const s = Math.max(30, Math.min(100, +X.dhclocksize || 55)) / 100;
    clockEl.querySelector('.t').style.fontSize = (s * 22) + 'vh';
    clockEl.querySelector('.d').style.fontSize = Math.max(1.4, s * 2.6) + 'vh';
    tick();
  }
  function hideUI() { if (gear) gear.style.display = 'none'; if (panel) panel.classList.remove('open'); }

  const cond = (c) => {
    if (!c) return true;
    try { const ctx = {}; names.forEach((k) => { ctx[k] = { value: val[k] }; }); return !!new Function(...names, 'return (' + c + ');')(...names.map((k) => ctx[k])); } catch (e) { return true; }
  };
  function refresh() {
    for (const k in rows) {
      const r = rows[k]; if (!r) continue;
      r.el.classList.toggle('hide', !cond(P[k].condition));
      r.set && r.set(val[k]);
    }
  }
  const change = (k, v) => { val[k] = v; save(); push({ [k]: v }); refresh(); };
  const xchange = (k, v) => { X[k] = v; save(); clockApply(); };

  function row(label, ctrl, stack) { const d = document.createElement('div'); d.className = 'row' + (stack ? ' stack' : ''); const l = document.createElement('label'); l.textContent = label; d.append(l, ctrl); return d; }
  function slider(min, max, step, v, on) {
    const w = document.createElement('div'); w.className = 'rng';
    const i = document.createElement('input'); i.type = 'range'; i.min = min; i.max = max; i.step = step; i.value = v;
    const o = document.createElement('output'); o.textContent = v;
    i.oninput = () => { o.textContent = i.value; on(+i.value); };
    w.append(i, o); w.set = (x) => { i.value = x; o.textContent = x; }; return w;
  }
  function toggle(v, on) { const i = document.createElement('input'); i.type = 'checkbox'; i.className = 'sw'; i.checked = v === true || v === 'true'; i.onchange = () => on(i.checked); i.set = (x) => { i.checked = x === true || x === 'true'; }; return i; }
  function choice(opts, v, on) {
    if (opts.length <= 4 && opts.every((o) => String(o.label).length < 14)) {
      const s = document.createElement('div'); s.className = 'seg';
      const bs = opts.map((o) => { const b = document.createElement('button'); b.textContent = o.label; b.onclick = () => { on(o.value); s.set(o.value); }; s.append(b); return b; });
      s.set = (x) => bs.forEach((b, i) => b.classList.toggle('on', String(opts[i].value) === String(x))); s.set(v); return s;
    }
    const sel = document.createElement('select');
    opts.forEach((o) => { const op = document.createElement('option'); op.value = o.value; op.textContent = o.label; sel.append(op); });
    sel.value = v; sel.onchange = () => on(sel.value); sel.set = (x) => { sel.value = x; }; return sel;
  }
  function color(v, on) {
    const toHex = (s) => '#' + String(s).split(' ').map((x) => Math.round(Math.max(0, Math.min(1, +x)) * 255).toString(16).padStart(2, '0')).join('');
    const i = document.createElement('input'); i.type = 'color'; i.value = toHex(v);
    i.oninput = () => { const h = i.value.slice(1); on([0, 2, 4].map((k) => (parseInt(h.substr(k, 2), 16) / 255).toFixed(4)).join(' ')); };
    i.set = (x) => { i.value = toHex(x); }; return i;
  }

  function build() {
    document.head.append(css);
    clockEl = document.createElement('div'); clockEl.id = 'dhclock'; clockEl.innerHTML = '<div class="d"></div><div class="t"></div>';
    document.body.append(clockEl); clockApply(); setInterval(tick, 1000);
    if (host === 'we' || host === 'lively') return;                                     // those hosts have their own settings windows

    gear = document.createElement('button'); gear.id = 'dhgear'; gear.title = 'Settings (S)'; gear.setAttribute('aria-label', 'Wallpaper settings'); gear.innerHTML = GEAR;
    panel = document.createElement('aside'); panel.id = 'dhpanel'; panel.setAttribute('aria-label', 'Settings');
    panel.innerHTML = '<header><h2>' + (C.title || 'Wallpaper') + '</h2><button aria-label="Close settings">×</button></header><div class="body"></div>';
    pbody = panel.querySelector('.body');
    document.body.append(panel, gear);
    const open = (o) => panel.classList.toggle('open', o);
    gear.onclick = () => open(true);
    panel.querySelector('header button').onclick = () => open(false);
    addEventListener('keydown', (e) => { if (e.key === 's' || e.key === 'S') open(!panel.classList.contains('open')); if (e.key === 'Escape') open(false); });
    let idle; const wake = () => { gear.classList.remove('idle'); clearTimeout(idle); idle = setTimeout(() => gear.classList.add('idle'), 3500); };
    addEventListener('pointermove', wake); wake();
    ['pointerdown', 'pointermove', 'pointerup', 'wheel', 'click', 'mousedown', 'mouseup', 'mousemove'].forEach((ev) => panel.addEventListener(ev, (e) => e.stopPropagation()));

    let sec = null;
    const section = (title) => { sec = document.createElement('div'); sec.className = 'sec'; sec.innerHTML = '<h3>' + title + '</h3>'; pbody.append(sec); };
    (C.groups || [{ title: 'Effects', keys: names }]).forEach((g) => {
      section(g.title);
      g.keys.forEach((k) => {
        const p = P[k]; if (!p) return; let c;
        if (p.type === 'slider') c = slider(p.min, p.max, p.step || (p.max - p.min > 10 ? 1 : 0.01), val[k], (v) => change(k, v));
        else if (p.type === 'bool') c = toggle(val[k], (v) => change(k, v));
        else if (p.type === 'combo') c = choice(p.options, val[k], (v) => change(k, v));
        else if (p.type === 'color') c = color(val[k], (v) => change(k, v));
        else return;
        const r = row(p.text, c, p.type === 'combo' && c.className === 'seg' && p.options.length > 3);
        sec.append(r); rows[k] = { el: r, set: c.set };
      });
    });
    section('Clock');
    sec.append(row('Show clock', toggle(X.dhclock, (v) => xchange('dhclock', v))));
    sec.append(row('Clock size', slider(30, 100, 1, X.dhclocksize, (v) => xchange('dhclocksize', v))));
    sec.append(row('Position', choice([{ label: 'Top left', value: 'topleft' }, { label: 'Top right', value: 'topright' }, { label: 'Centre', value: 'center' }, { label: 'Bottom left', value: 'bottomleft' }], X.dhclockpos, (v) => xchange('dhclockpos', v)), true));
    sec.append(row('24-hour', toggle(X.dhclock24, (v) => xchange('dhclock24', v))));
    const foot = document.createElement('div'); foot.className = 'foot';
    const rs = document.createElement('button'); rs.textContent = 'Reset to defaults';
    rs.onclick = () => { names.forEach((k) => { val[k] = P[k].value; }); Object.assign(X, XD); save(); push(Object.assign({}, val)); clockApply(); refresh(); };
    foot.append(rs); pbody.append(foot);
    const cr = document.createElement('div'); cr.className = 'credits';
    cr.innerHTML = '<h3>Credits</h3><a href="https://desktophut.com" target="_blank" rel="noopener"><b>DesktopHut.com</b><span>More live wallpapers</span><i>↗</i></a>' + (C.credit ? '<p>' + C.credit + '</p>' : '');
    pbody.append(cr);
    refresh();
  }

  const start = () => {
    build();
    if (host !== 'we') { push(Object.assign({}, val)); setTimeout(() => { if (host !== 'we' && host !== 'lively') push(Object.assign({}, val)); }, 600); }
  };
  if (document.readyState === 'complete') start(); else addEventListener('load', start);
})();
