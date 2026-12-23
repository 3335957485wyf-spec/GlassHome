(() => {
  'use strict';
  const params = new URLSearchParams(location.search);

  /* ============ HERO 3D PARALLAX ============ */
  const scene = document.getElementById('scene3d');
  const inner = document.getElementById('sceneInner');
  if (scene && inner) {
    let tx = 0, ty = 0, cx = 0, cy = 0;
    let hovering = false;
    scene.addEventListener('pointermove', e => {
      const r = scene.getBoundingClientRect();
      tx = ((e.clientX - r.left) / r.width - 0.5) * 2;
      ty = ((e.clientY - r.top) / r.height - 0.5) * 2;
      hovering = true;
    });
    scene.addEventListener('pointerleave', () => {
      hovering = false;
      tx = 0; ty = 0;
    });
    const tick = t => {
      if (!hovering) {
        // gentle idle float
        tx = Math.sin(t * 0.00035) * 0.35;
        ty = Math.cos(t * 0.00028) * 0.28;
      }
      cx += (tx - cx) * 0.075;
      cy += (ty - cy) * 0.075;
      inner.style.setProperty('--ry', (-11 + cx * 12).toFixed(2) + 'deg');
      inner.style.setProperty('--rx', (7 - cy * 9).toFixed(2) + 'deg');
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }

  /* ============ 3D COVERFLOW ============ */
  const cfStage = document.getElementById('cfStage');
  if (cfStage) {
    const slides = Array.from(cfStage.querySelectorAll('.slide'));
    const dotsWrap = document.getElementById('cfDots');
    const capEl = document.getElementById('cfCap');
    const prev = document.getElementById('cfPrev');
    const next = document.getElementById('cfNext');
    let idx = 0;
    if (params.has('slide')) {
      const n = parseInt(params.get('slide'), 10);
      if (Number.isFinite(n)) idx = ((n % slides.length) + slides.length) % slides.length;
    }
    let timer = null;
    const dots = slides.map((_, i) => {
      const d = document.createElement('button');
      d.type = 'button';
      d.setAttribute('aria-label', `第 ${i + 1} 张`);
      d.addEventListener('click', () => { go(i); });
      dotsWrap.appendChild(d);
      return d;
    });

    function layout() {
      const w = cfStage.clientWidth || 1000;
      const offset = Math.min(w * 0.29, 310);
      slides.forEach((s, i) => {
        const off = i - idx;
        const abs = Math.abs(off);
        const x = off * offset;
        const z = -Math.min(abs, 3) * 200;
        const ry = -off * 38;
        const sc = 1 - Math.min(abs, 3) * 0.05;
        s.style.transform = `translate(-50%, -50%) translate3d(${x}px, 0, ${z}px) rotateY(${ry}deg) scale(${sc})`;
        s.style.opacity = abs > 2 ? '0' : (off === 0 ? '1' : '0.58');
        s.style.zIndex = String(30 - abs);
        s.style.filter = off === 0 ? 'none' : `brightness(${Math.max(.45, .76 - abs * .1)}) saturate(.88)`;
        s.style.pointerEvents = abs > 2 ? 'none' : 'auto';
        s.classList.toggle('active', off === 0);
      });
      dots.forEach((d, i) => d.classList.toggle('on', i === idx));
      if (capEl) {
        const fc = slides[idx].querySelector('figcaption');
        capEl.textContent = fc ? fc.textContent : '';
      }
    }
    function go(i) {
      const n = slides.length;
      idx = ((i % n) + n) % n;
      layout();
      restart();
    }
    function restart() {
      window.clearInterval(timer);
      timer = window.setInterval(() => { idx = (idx + 1) % slides.length; layout(); }, 5200);
    }
    slides.forEach((s, i) => {
      s.addEventListener('click', () => {
        if (i === idx) { idx = (idx + 1) % slides.length; layout(); restart(); }
        else { go(i); }
      });
    });
    if (prev) prev.addEventListener('click', () => go(idx - 1));
    if (next) next.addEventListener('click', () => go(idx + 1));
    cfStage.addEventListener('pointerenter', () => window.clearInterval(timer));
    cfStage.addEventListener('pointerleave', restart);
    // swipe support
    let downX = null;
    cfStage.addEventListener('pointerdown', e => { downX = e.clientX; });
    cfStage.addEventListener('pointerup', e => {
      if (downX === null) return;
      const dx = e.clientX - downX;
      downX = null;
      if (Math.abs(dx) > 42) go(idx + (dx < 0 ? 1 : -1));
    });
    window.addEventListener('resize', layout);
    layout();
    restart();
  }

  /* ============ LIVE MATERIAL ============ */
  const matStage = document.getElementById('matStage');
  if (matStage) {
    const hexRgb = hex => {
      const h = hex.replace('#', '');
      const n = parseInt(h, 16);
      return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
    };
    const setActive = (sel, node) => {
      matStage.parentElement.querySelectorAll(sel).forEach(b => b.classList.toggle('on', b === node));
    };
    matStage.parentElement.querySelectorAll('[data-mat]').forEach(btn => {
      if (btn === matStage) return;
      btn.addEventListener('click', () => {
        matStage.dataset.mat = btn.dataset.mat;
        setActive('button[data-mat]', btn);
      });
    });
    matStage.parentElement.querySelectorAll('button[data-accent]').forEach(btn => {
      btn.addEventListener('click', () => {
        const a = btn.dataset.accent;
        const b = btn.dataset.accent2 || a;
        matStage.style.setProperty('--accent', a);
        matStage.style.setProperty('--accent-2', b);
        matStage.style.setProperty('--accent-rgb', hexRgb(a).join(', '));
        setActive('button[data-accent]', btn);
      });
    });
    matStage.parentElement.querySelectorAll('button[data-scene]').forEach(btn => {
      btn.addEventListener('click', () => {
        matStage.dataset.scene = btn.dataset.scene;
        setActive('button[data-scene]', btn);
      });
    });

    // pointer-driven 3D tilt with a calm idle sway
    let targetX = 12, targetY = -16, curX = 12, curY = -16, hover = false;
    const pMove = e => {
      const r = matStage.getBoundingClientRect();
      const nx = ((e.clientX - r.left) / r.width - 0.5) * 2;
      const ny = ((e.clientY - r.top) / r.height - 0.5) * 2;
      targetY = -16 + nx * 16;
      targetX = 12 - ny * 12;
      hover = true;
    };
    matStage.addEventListener('pointermove', pMove);
    matStage.addEventListener('pointerleave', () => {
      hover = false;
      targetX = 12; targetY = -16;
    });
    const tick = t => {
      if (!hover) {
        targetX = 12 + Math.sin(t * 0.0004) * 2.2;
        targetY = -16 + Math.cos(t * 0.00032) * 3.0;
      }
      curX += (targetX - curX) * 0.075;
      curY += (targetY - curY) * 0.075;
      matStage.style.setProperty('--mx', curX.toFixed(2) + 'deg');
      matStage.style.setProperty('--my', curY.toFixed(2) + 'deg');
      requestAnimationFrame(tick);
    };
    // optional deep-link preset: ?mat=aurora&scene=dawn&accent=%23A78BFA
    if (params.has('mat')) {
      const b = matStage.parentElement.querySelector(`button[data-mat="${params.get('mat')}"]`);
      if (b) b.click();
    }
    if (params.has('scene')) {
      const b = matStage.parentElement.querySelector(`button[data-scene="${params.get('scene')}"]`);
      if (b) b.click();
    }
    if (params.has('accent')) {
      const want = (params.get('accent') || '').toLowerCase();
      const b = Array.from(matStage.parentElement.querySelectorAll('button[data-accent]'))
        .find(s => (s.dataset.accent || '').toLowerCase() === want);
      if (b) b.click();
    }
    requestAnimationFrame(tick);
  }
})();
