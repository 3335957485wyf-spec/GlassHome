/* ============================================================
   Glass Home — Live Desktop official site
   Makes the recreation behave like the real product:
   live clock & lunar date, animated task capsule, dock
   magnification, working control center, and a full
   appearance studio that restyles the glass in real time.
   ============================================================ */
(() => {
  'use strict';

  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));
  const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
  const root = document.documentElement;
  const body = document.body;
  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  const hero = $('#desktop');
  const canvas = $('#deskCanvas');
  const stage = $('#deskStage');
  const ccPanel = $('#ccPanel');
  const ccBtn = $('#ccBtn');
  const ccMoon = $('#ccMoon');
  const rimToggle = $('#rimToggle');

  /* ------------------------------------------------------------
     Look state + presets
     ------------------------------------------------------------ */
  const STYLES = {
    crystal: {
      sat: 175, bright: 1.00, aurora: .14,
      dark:  { a: .16, b: .05, c: .10, base: [6, 24, 20, .11], rim: .52 },
      light: { a: .52, b: .30, c: .42, base: [255, 255, 255, .30], rim: .84 }
    },
    aurora: {
      sat: 205, bright: 1.03, aurora: .62,
      dark:  { a: .18, b: .06, c: .12, base: [5, 22, 26, .16], rim: .76 },
      light: { a: .46, b: .26, c: .38, base: [244, 250, 255, .27], rim: .92 }
    },
    mist: {
      sat: 118, bright: 1.07, aurora: .035,
      dark:  { a: .33, b: .20, c: .26, base: [10, 28, 26, .23], rim: .48 },
      light: { a: .66, b: .46, c: .56, base: [255, 255, 255, .44], rim: .72 }
    }
  };

  const DEFAULT_ACCENT = { a: '#9BE564', b: '#5FCB8A', rgb: [155, 229, 100], name: '青柠' };
  const state = {
    style: 'crystal',
    material: 0,
    blur: 24,
    radius: 32,
    refraction: 100,
    rim: true,
    theme: 'auto',
    accent: { ...DEFAULT_ACCENT }
  };

  function hexToRgb(hex) {
    const h = hex.replace('#', '');
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16)];
  }

  function syncSliders() {
    $$('.sw-sliders input[type=range]').forEach((inp) => {
      const v = Number(inp.value);
      const min = Number(inp.min), max = Number(inp.max);
      inp.style.setProperty('--p', (((v - min) / (max - min)) * 100).toFixed(1) + '%');
      const out = inp.closest('label')?.querySelector('output');
      if (out) out.textContent = (inp.dataset.var === 'blur' || inp.dataset.var === 'radius') ? `${v} px` : `${v}%`;
    });
  }

  function applyLook() {
    const preset = STYLES[state.style] || STYLES.crystal;
    const eff = state.theme === 'light' ? 'light' : 'dark';
    const pal = preset[eff];
    const mat = state.material / 100;
    const refr = state.refraction / 100;

    const matBoost = eff === 'light' ? .20 : .22;
    const baseBoost = eff === 'light' ? .22 : .18;
    const a = Math.min(.92, pal.a + mat * matBoost);
    const b = Math.min(.9, pal.b + mat * matBoost * .82);
    const c = Math.min(.92, pal.c + mat * matBoost * .92);
    const baseA = Math.min(.88, pal.base[3] + mat * baseBoost);

    root.style.setProperty('--glass-a', a.toFixed(3));
    root.style.setProperty('--glass-b', b.toFixed(3));
    root.style.setProperty('--glass-c', c.toFixed(3));
    root.style.setProperty('--glass-base', `rgba(${pal.base[0]}, ${pal.base[1]}, ${pal.base[2]}, ${baseA.toFixed(3)})`);
    root.style.setProperty('--rim-a', state.rim ? pal.rim.toFixed(2) : '0');
    root.style.setProperty('--aurora-op', (eff === 'light' ? preset.aurora * .32 : preset.aurora).toFixed(3));

    const sat = preset.sat * (0.72 + 0.28 * refr);
    root.style.setProperty('--style-sat', sat.toFixed(0) + '%');
    root.style.setProperty('--style-bright', (preset.bright + (refr - 1) * 0.06).toFixed(2));
    root.style.setProperty('--ui-blur', state.blur + 'px');
    root.style.setProperty('--ui-radius', state.radius + 'px');

    root.style.setProperty('--accent', state.accent.a);
    root.style.setProperty('--accent-2', state.accent.b);
    root.style.setProperty('--accent-rgb', state.accent.rgb.join(','));
    root.style.setProperty('--accent-2-rgb', hexToRgb(state.accent.b).join(','));

    body.dataset.glass = state.style;
    body.dataset.theme = state.theme;

    const isLight = eff === 'light';
    ccMoon.classList.toggle('on', isLight);
    ccMoon.setAttribute('aria-label', isLight ? '深色模式' : '浅色模式');
    $$('.style-card').forEach((btn) => btn.classList.toggle('on', btn.dataset.style === state.style));
    $$('.sw-theme-seg button').forEach((btn) => btn.classList.toggle('on', btn.dataset.theme === state.theme));
    $$('.sw-swatches button').forEach((btn) => btn.classList.toggle('on', btn.dataset.accent.toUpperCase() === state.accent.a.toUpperCase()));
    const nameEl = $('#accentName');
    if (nameEl) nameEl.textContent = state.accent.name;
    if (rimToggle) rimToggle.classList.toggle('on', state.rim);
    syncSliders();
  }

  /* ------------------------------------------------------------
     Responsive canvas scaling — exact 1600x1000 logical desktop
     ------------------------------------------------------------ */
  let mobile = false;
  function layout() {
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    mobile = vw <= 900;
    if (mobile) {
      const k = vw / 1600;
      canvas.style.setProperty('--k', k.toFixed(5));
      canvas.style.removeProperty('--ox');
      canvas.style.removeProperty('--oy');
      stage.style.height = (vw * 0.625).toFixed(1) + 'px';
    } else {
      const k = Math.min(vw / 1600, vh / 1000);
      const ox = (vw - 1600 * k) / 2;
      const oy = (vh - 1000 * k) / 2;
      canvas.style.setProperty('--k', k.toFixed(5));
      canvas.style.setProperty('--ox', ox.toFixed(1) + 'px');
      canvas.style.setProperty('--oy', oy.toFixed(1) + 'px');
      stage.style.removeProperty('height');
    }
  }
  window.addEventListener('resize', layout, { passive: true });
  window.addEventListener('orientationchange', layout, { passive: true });

  /* ------------------------------------------------------------
     Clock, date, lunar
     ------------------------------------------------------------ */
  const WEEKDAYS = ['星期日', '星期一', '星期二', '星期三', '星期四', '星期五', '星期六'];
  const WEEK_SHORT = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'];
  const CN_NUM = ['', '一', '二', '三', '四', '五', '六', '七', '八', '九', '十'];
  function cnDay(n) {
    if (n <= 10) return '初' + (n === 10 ? '十' : CN_NUM[n]);
    if (n < 20) return '十' + CN_NUM[n - 10];
    if (n === 20) return '二十';
    if (n < 30) return '二十' + CN_NUM[n - 20];
    return '三十';
  }
  function lunarLabel(d) {
    try {
      const parts = new Intl.DateTimeFormat('zh-CN-u-ca-chinese', { month: 'long', day: 'numeric' }).formatToParts(d);
      const m = (parts.find((p) => p.type === 'month') || {}).value || '';
      const dv = (parts.find((p) => p.type === 'day') || {}).value || '';
      const n = parseInt(dv.replace(/[^\d]/g, ''), 10);
      let month = m;
      if (month.includes('十一')) month = month.replace('十一', '冬');
      else if (month.includes('十二')) month = month.replace('十二', '腊');
      else if (/^一/.test(month)) month = month.replace(/^一/, '正');
      return month + (n ? cnDay(n) : dv);
    } catch (err) {
      return '';
    }
  }
  let lastLunarDay = -1;
  let cachedLunar = '';
  function tickClock() {
    const now = new Date();
    const h = now.getHours(), m = now.getMinutes(), s = now.getSeconds();
    const timeEl = $('#sbTime');
    if (timeEl) timeEl.textContent = `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}`;

    if (now.getDate() !== lastLunarDay) {
      lastLunarDay = now.getDate();
      cachedLunar = lunarLabel(now);
      const short = WEEK_SHORT[now.getDay()];
      const dateEl = $('#sbDate');
      if (dateEl) dateEl.textContent = `${now.getMonth() + 1}月${now.getDate()}日 ${short}${cachedLunar ? ' · ' + cachedLunar : ''}`;
      const calWd = $('#calWd');
      if (calWd) calWd.textContent = WEEKDAYS[now.getDay()];
      const calDay = $('#calDay');
      if (calDay) calDay.textContent = String(now.getDate());
      const calLunar = $('#calLunar');
      if (calLunar && cachedLunar) calLunar.textContent = '农历' + cachedLunar;
      const calMonth = $('#calMonth');
      if (calMonth) calMonth.textContent = `${now.getFullYear()}年${CN_NUM[now.getMonth() + 1] || (now.getMonth() + 1)}月`;
    }

    const hourHand = $('.clock-hour');
    const minHand = $('.clock-min');
    if (hourHand) hourHand.setAttribute('transform', `rotate(${(((h % 12) + m / 60 + s / 3600) * 30).toFixed(2)} 50 50)`);
    if (minHand) minHand.setAttribute('transform', `rotate(${((m + s / 60) * 6).toFixed(2)} 50 50)`);
  }

  /* ------------------------------------------------------------
     Live status-bar task capsule (download -> move -> export)
     ------------------------------------------------------------ */
  function startTasks() {
    const wrap = $('#sbTask');
    const txt = $('#sbTaskText');
    const fill = $('#sbTaskFill');
    if (!wrap || !txt || !fill) return;
    const seq = [
      { prefix: '下载中', suffix: ' · Chrome', start: 45, speed: 0.6, done: '下载完成 · Chrome' },
      { prefix: '正在移动 3 个文件', suffix: '', start: 8, speed: 1.1, done: '已移到回收站 · 3 个文件' },
      { prefix: '导出中', suffix: ' · WorkBuddy AI', start: 30, speed: 0.85, done: '导出完成 · WorkBuddy AI' }
    ];
    let i = 0, p = seq[0].start, phase = 'run';
    let timer = null;

    function render(done) {
      wrap.classList.toggle('done', done);
      if (done) {
        txt.textContent = seq[i].done;
        fill.style.width = '100%';
      } else {
        txt.textContent = `${seq[i].prefix} ${Math.round(p)}%${seq[i].suffix}`;
        fill.style.width = p.toFixed(1) + '%';
      }
    }
    function next() {
      i = (i + 1) % seq.length;
      p = seq[i].start;
      phase = 'run';
      render(false);
      timer = setTimeout(step, 450);
    }
    function step() {
      if (phase !== 'run') return;
      p += seq[i].speed * (0.65 + Math.random() * 0.7);
      if (p >= 100) {
        p = 100;
        render(false);
        phase = 'hold';
        timer = setTimeout(() => {
          render(true);
          phase = 'done';
          timer = setTimeout(next, 2700);
        }, 320);
        return;
      }
      render(false);
      timer = setTimeout(step, 130);
    }
    render(false);
    timer = setTimeout(step, 500);
  }

  function replaceText(el, re, repl) {
    if (!el) return;
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      if (re.test(node.nodeValue)) node.nodeValue = node.nodeValue.replace(re, repl);
    }
  }
  function startCpu() {
    let v = 17;
    setInterval(() => {
      v = clamp(v + Math.round((Math.random() - .5) * 6), 9, 26);
      const cpu = $('#cpuVal');
      if (cpu) cpu.textContent = v + '%';
      replaceText($('.sb-sys'), /CPU \d+%/, `CPU ${v}%`);
      replaceText($('.sb-sys'), /内存 \d+%/, '内存 45%');
    }, 2400);
  }

  /* ------------------------------------------------------------
     Dock magnification + tooltip + running dots
     ------------------------------------------------------------ */
  function initDock() {
    const dock = $('#dock');
    const tip = $('#dockTip');
    if (!dock || !tip) return;
    const items = $$('.dock-item', dock);
    const running = new Set(['QQ', 'Glass Home', 'DeskBox', 'Microsoft Edge', 'WorkBuddy AI', 'ZCode', '微信', '三角洲行动']);
    items.forEach((it) => { if (running.has(it.dataset.name)) it.classList.add('running'); });

    if (window.matchMedia('(hover: none)').matches) return;
    let active = null;
    const reset = () => {
      items.forEach((it) => { it.style.transform = ''; it.style.zIndex = ''; });
      tip.classList.remove('show');
      active = null;
    };
    dock.addEventListener('pointermove', (e) => {
      const dr = dock.getBoundingClientRect();
      const scale = dr.width / dock.offsetWidth || 1;
      let best = null, bd = Infinity;
      items.forEach((it) => {
        const r = it.getBoundingClientRect();
        const cx = (r.left + r.right) / 2;
        const d = Math.abs(e.clientX - cx);
        if (d < bd) { bd = d; best = it; }
      });
      if (!best) return;
      const reach = 118 * scale;
      items.forEach((it) => {
        const r = it.getBoundingClientRect();
        const cx = (r.left + r.right) / 2;
        const t = clamp(1 - Math.abs(e.clientX - cx) / reach, 0, 1);
        const lift = t * t * (3 - 2 * t);
        it.style.transform = `translateY(${(-7 * lift).toFixed(2)}px) scale(${(1 + .32 * lift).toFixed(3)})`;
        it.style.zIndex = String(Math.round(10 + lift * 20));
      });
      if (active !== best) {
        active = best;
        tip.textContent = best.dataset.name || '';
        const br = best.getBoundingClientRect();
        const cxCanvas = ((br.left + br.right) / 2 - dr.left) / scale;
        tip.style.left = cxCanvas.toFixed(1) + 'px';
      }
      tip.classList.add('show');
    });
    dock.addEventListener('pointerleave', reset);
  }

  /* ------------------------------------------------------------
     Control center
     ------------------------------------------------------------ */
  let ccOpen = false;
  function setCC(open) {
    ccOpen = open;
    ccPanel.classList.toggle('open', open);
    ccPanel.setAttribute('aria-hidden', String(!open));
    hero.classList.toggle('cc-open', open);
    ccBtn.classList.toggle('active', open);
  }
  function initCC() {
    ccBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      setCC(!ccOpen);
    });
    document.addEventListener('pointerdown', (e) => {
      if (!ccOpen) return;
      if (ccPanel.contains(e.target) || ccBtn.contains(e.target)) return;
      setCC(false);
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && ccOpen) setCC(false);
    });

    $$('.cc-panel [data-toggle]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const on = btn.classList.toggle('on');
        const small = btn.querySelector('small');
        const label = btn.querySelector('b')?.textContent?.trim();
        if (!small) return;
        if (label === '台前调度') small.textContent = on ? '已打开' : '已关闭';
        else if (label === '隐藏桌面图标') small.textContent = on ? '已隐藏' : '已显示';
        else if (label === '投屏') small.textContent = on ? '已连接' : '无线显示器';
        else if (label === 'Wi-Fi') small.textContent = on ? '已连接' : '打开系统设置';
        else if (label === '蓝牙') small.textContent = on ? '已开启' : '打开系统设置';
      });
    });

    ccMoon.addEventListener('click', () => {
      state.theme = state.theme === 'light' ? 'dark' : 'light';
      applyLook();
    });

    const bindRange = (rangeId, valId) => {
      const r = $(rangeId), v = $(valId);
      if (!r || !v) return;
      const upd = () => {
        const pct = ((r.value - r.min) / (r.max - r.min)) * 100;
        r.style.setProperty('--p', pct.toFixed(1) + '%');
        v.textContent = r.value + '%';
        if (rangeId === '#brightRange') {
          hero.style.setProperty('--screen-bright', (0.42 + 0.58 * (Number(r.value) / 100)).toFixed(2));
        }
      };
      r.addEventListener('input', upd);
      upd();
    };
    bindRange('#brightRange', '#brightVal');
    bindRange('#volRange', '#volVal');

    // music mini player
    const music = $('.w-music');
    if (music) {
      const playBtn = $('.music-ctrl button[aria-label="播放"]');
      const title = $('.music-top b');
      const sub = $('.music-top small');
      const bar = $('.music-progress i');
      let playing = false;
      if (playBtn) {
        playBtn.addEventListener('click', () => {
          playing = !playing;
          if (playing) {
            title.textContent = 'Lumen · Glass Sessions';
            sub.textContent = 'Glass Home · 本地媒体';
            playBtn.setAttribute('aria-label', '暂停');
            playBtn.innerHTML = '<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M7 5h4v14H7zM13 5h4v14h-4z"/></svg>';
            bar.style.transition = 'width 180s linear';
            requestAnimationFrame(() => { bar.style.width = '100%'; });
          } else {
            title.textContent = '未在播放';
            sub.textContent = 'Spotify · 本地媒体';
            playBtn.setAttribute('aria-label', '播放');
            playBtn.innerHTML = '<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M8 5v14l11-7z"/></svg>';
            bar.style.transition = 'width .4s ease';
            bar.style.width = '38%';
          }
        });
      }
    }
  }

  /* ------------------------------------------------------------
     Appearance studio
     ------------------------------------------------------------ */
  function initAppearance() {
    const win = $('#settingsWindow');
    const apStage = $('#apStage');

    $$('.style-card').forEach((btn) => {
      btn.addEventListener('click', () => {
        if (!STYLES[btn.dataset.style]) return;
        state.style = btn.dataset.style;
        applyLook();
      });
    });

    $$('.sw-tabs button').forEach((btn) => {
      btn.addEventListener('click', () => {
        $$('.sw-tabs button').forEach((b) => b.classList.toggle('on', b === btn));
      });
    });

    $$('.sw-sliders input[type=range]').forEach((inp) => {
      inp.addEventListener('input', () => {
        const key = inp.dataset.var;
        if (key === 'material' || key === 'blur' || key === 'radius' || key === 'refraction') {
          state[key] = Number(inp.value);
          applyLook();
        }
      });
    });

    $$('.sw-theme-seg button').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.theme = btn.dataset.theme;
        applyLook();
      });
    });

    $$('.sw-swatches button').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.accent = {
          a: btn.dataset.accent,
          b: btn.dataset.accent2,
          rgb: hexToRgb(btn.dataset.accent),
          name: btn.dataset.name
        };
        applyLook();
      });
    });

    if (rimToggle) {
      rimToggle.addEventListener('click', () => {
        state.rim = !state.rim;
        applyLook();
      });
    }

    const reset = $('#resetLook');
    if (reset) {
      reset.addEventListener('click', () => {
        state.style = 'crystal';
        state.material = 0;
        state.blur = 24;
        state.radius = 32;
        state.refraction = 100;
        state.rim = true;
        state.theme = 'auto';
        state.accent = { ...DEFAULT_ACCENT };
        const vals = { material: 0, blur: 24, radius: 32, refraction: 100 };
        $$('.sw-sliders input[type=range]').forEach((inp) => {
          if (inp.dataset.var in vals) inp.value = String(vals[inp.dataset.var]);
        });
        $$('.sw-tabs button').forEach((b, i) => b.classList.toggle('on', i === 0));
        applyLook();
      });
    }

    // pointer-enabled 3D tilt on the settings window (idle until hovered)
    if (!reduced && win && apStage) {
      let tRx = 4, tRy = -7, rx = 4, ry = -7, raf = null;
      const loop = () => {
        const dx = tRy - ry, dy = tRx - rx;
        ry += dx * 0.09;
        rx += dy * 0.09;
        win.style.setProperty('--ry', ry.toFixed(2) + 'deg');
        win.style.setProperty('--rx', rx.toFixed(2) + 'deg');
        raf = (Math.abs(dx) + Math.abs(dy) > 0.01) ? requestAnimationFrame(loop) : null;
      };
      const kick = () => { if (!raf) raf = requestAnimationFrame(loop); };
      window.addEventListener('pointermove', (e) => {
        if (e.pointerType === 'touch' || mobile) return;
        const r = apStage.getBoundingClientRect();
        const inside = e.clientX > r.left - 120 && e.clientX < r.right + 120 && e.clientY > r.top - 90 && e.clientY < r.bottom + 90;
        if (inside) {
          const nx = clamp((e.clientX - (r.left + r.width / 2)) / (r.width / 2), -1.2, 1.2);
          const ny = clamp((e.clientY - (r.top + r.height / 2)) / (r.height / 2), -1.2, 1.2);
          tRy = -7 + nx * 11;
          tRx = 4 - ny * 8;
        } else {
          tRy = -7; tRx = 4;
        }
        kick();
      }, { passive: true });
      document.addEventListener('mouseleave', () => { tRy = -7; tRx = 4; kick(); });
      kick();
    }
  }

  /* ------------------------------------------------------------
     Hero parallax (background only — keeps glass crisp)
     ------------------------------------------------------------ */
  function initParallax() {
    if (reduced) return;
    let bx = 0, by = 0, tBx = 0, tBy = 0, raf = null;
    const loop = () => {
      const dx = tBx - bx, dy = tBy - by;
      bx += dx * 0.08; by += dy * 0.08;
      hero.style.setProperty('--bx', bx.toFixed(2) + 'px');
      hero.style.setProperty('--by', by.toFixed(2) + 'px');
      raf = (Math.abs(dx) + Math.abs(dy) > 0.02) ? requestAnimationFrame(loop) : null;
    };
    const kick = () => { if (!raf) raf = requestAnimationFrame(loop); };
    window.addEventListener('pointermove', (e) => {
      if (mobile || e.pointerType === 'touch') return;
      const r = hero.getBoundingClientRect();
      if (e.clientY < r.top || e.clientY > r.bottom) { tBx = 0; tBy = 0; kick(); return; }
      tBx = clamp((e.clientX / window.innerWidth - .5) * 2, -1, 1) * 12;
      tBy = clamp((e.clientY / window.innerHeight - .5) * 2, -1, 1) * 8;
      kick();
    }, { passive: true });
    hero.addEventListener('pointerleave', () => { tBx = 0; tBy = 0; kick(); });
  }

  /* ------------------------------------------------------------
     Dot navigation + scroll hint
     ------------------------------------------------------------ */
  function initNav() {
    const dots = $$('.dot-nav button');
    dots.forEach((btn) => {
      btn.addEventListener('click', () => {
        const sec = document.getElementById(btn.dataset.go);
        if (sec) sec.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'start' });
      });
    });
    const hint = $('#scrollHint');
    if (hint) {
      hint.addEventListener('click', () => {
        const sec = $('#appearance');
        if (sec) sec.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'start' });
      });
    }
    if ('IntersectionObserver' in window) {
      const io = new IntersectionObserver((entries) => {
        entries.forEach((en) => {
          if (!en.isIntersecting) return;
          const id = en.target.id;
          dots.forEach((d) => d.classList.toggle('on', d.dataset.go === id));
        });
      }, { threshold: 0.45 });
      ['desktop', 'appearance', 'download'].forEach((id) => {
        const el = document.getElementById(id);
        if (el) io.observe(el);
      });
    }
  }

  /* ------------------------------------------------------------
     Boot
     ------------------------------------------------------------ */
  // Optional preview parameters (handy for sharing a specific look):
  // ?style=aurora&theme=light&accent=5CC8FF&cc=1&view=appearance
  const qs = new URLSearchParams(location.search);
  if (qs.has('style') && STYLES[qs.get('style')]) state.style = qs.get('style');
  if (qs.has('theme') && ['auto', 'light', 'dark'].includes(qs.get('theme'))) state.theme = qs.get('theme');
  if (qs.has('accent')) {
    const hex = '#' + qs.get('accent').replace('#', '');
    if (/^#[0-9a-fA-F]{6}$/.test(hex)) {
      state.accent = { a: hex, b: qs.get('accent2') ? '#' + qs.get('accent2').replace('#', '') : hex, rgb: hexToRgb(hex), name: qs.get('name') || '自定义' };
    }
  }

  layout();
  applyLook();
  tickClock();
  setInterval(tickClock, 1000);
  startTasks();
  startCpu();
  initDock();
  initCC();
  initAppearance();
  initParallax();
  initNav();
  if (qs.get('cc') === '1') setCC(true);
  const previewView = qs.get('view');
  if (previewView === 'appearance' || previewView === 'download') {
    ['desktop', 'appearance', 'download'].forEach((id) => {
      if (id === previewView) return;
      const el = document.getElementById(id);
      if (!el) return;
      if (previewView === 'appearance' && id === 'download') return;
      el.style.display = 'none';
    });
  }
  window.addEventListener('load', layout);
  if (document.fonts && document.fonts.ready) document.fonts.ready.then(layout).catch(() => {});
})();
