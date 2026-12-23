(() => {
  'use strict';

  /* static capture mode for headless previews: ?static=1 */
  const params = new URLSearchParams(location.search);
  if (params.has('static')) document.documentElement.classList.add('static');

  /* ---------- scale fixed-size stage canvases ---------- */
  const scalers = [
    { stage: document.getElementById('labStage'), canvas: document.getElementById('labCanvas'), w: 720, h: 400 },
  ].filter(s => s.stage && s.canvas);

  function fitStage(s) {
    const rect = s.stage.getBoundingClientRect();
    const k = rect.width / s.w;
    s.canvas.style.transform = `scale(${k})`;
    s.canvas.style.left = `${(rect.width - s.w * k) / 2}px`;
    s.canvas.style.top = `${(rect.height - s.h * k) / 2}px`;
  }
  if ('ResizeObserver' in window) {
    const ro = new ResizeObserver(entries => {
      for (const e of entries) {
        const s = scalers.find(x => x.stage === e.target);
        if (s) fitStage(s);
      }
    });
    scalers.forEach(s => ro.observe(s.stage));
  }
  window.addEventListener('resize', () => scalers.forEach(fitStage));
  scalers.forEach(fitStage);

  /* ---------- nav ---------- */
  const navWrap = document.querySelector('.nav-wrap');
  const menuBtn = document.getElementById('menuBtn');
  const navLinks = document.getElementById('navLinks');
  const onScroll = () => {
    if (navWrap) navWrap.classList.toggle('scrolled', window.scrollY > 24);
  };
  window.addEventListener('scroll', onScroll, { passive: true });
  onScroll();
  if (menuBtn && navLinks) {
    menuBtn.addEventListener('click', () => {
      const open = navLinks.classList.toggle('open');
      menuBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    });
    navLinks.querySelectorAll('a').forEach(a => a.addEventListener('click', () => {
      navLinks.classList.remove('open');
      menuBtn.setAttribute('aria-expanded', 'false');
    }));
    document.addEventListener('click', e => {
      if (!navLinks.contains(e.target) && !menuBtn.contains(e.target)) {
        navLinks.classList.remove('open');
        menuBtn.setAttribute('aria-expanded', 'false');
      }
    });
  }

  /* ---------- reveal on scroll ---------- */
  const reveals = document.querySelectorAll('.reveal');
  if ('IntersectionObserver' in window && !window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
    const io = new IntersectionObserver(entries => {
      entries.forEach(e => {
        if (e.isIntersecting) {
          e.target.classList.add('in');
          io.unobserve(e.target);
        }
      });
    }, { threshold: 0.12, rootMargin: '0px 0px -6% 0px' });
    reveals.forEach(el => io.observe(el));
  } else {
    reveals.forEach(el => el.classList.add('in'));
  }

  /* ---------- pointer spotlight on cards ---------- */
  document.querySelectorAll('.spot').forEach(card => {
    card.addEventListener('pointermove', e => {
      const r = card.getBoundingClientRect();
      card.style.setProperty('--mx', `${((e.clientX - r.left) / r.width * 100).toFixed(1)}%`);
      card.style.setProperty('--my', `${((e.clientY - r.top) / r.height * 100).toFixed(1)}%`);
    });
  });

  /* ---------- glass lab ---------- */
  const lab = document.querySelector('.lab');
  if (lab) {
    const hexToRgb = hex => {
      const h = hex.replace('#', '');
      const n = parseInt(h.length === 3 ? h.split('').map(c => c + c).join('') : h, 16);
      return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
    };
    lab.querySelectorAll('.seg-btn[data-mat]').forEach(btn => {
      btn.addEventListener('click', () => {
        lab.dataset.material = btn.dataset.mat;
        lab.querySelectorAll('.seg-btn[data-mat]').forEach(b => b.classList.toggle('is-active', b === btn));
      });
    });
    lab.querySelectorAll('.seg-btn[data-scene]').forEach(btn => {
      btn.addEventListener('click', () => {
        lab.dataset.scene = btn.dataset.scene;
        lab.querySelectorAll('.seg-btn[data-scene]').forEach(b => b.classList.toggle('is-active', b === btn));
      });
    });
    lab.querySelectorAll('.swatch').forEach(btn => {
      btn.addEventListener('click', () => {
        const a = btn.dataset.accent;
        const b = btn.dataset.accent2 || a;
        lab.style.setProperty('--lab-accent', a);
        lab.style.setProperty('--lab-accent-2', b);
        lab.style.setProperty('--lab-accent-rgb', hexToRgb(a).join(', '));
        lab.querySelectorAll('.swatch').forEach(s => s.classList.toggle('is-active', s === btn));
      });
    });
    // optional deep-link parameters for sharing a material preset
    if (params.has('mat')) {
      const b = lab.querySelector(`.seg-btn[data-mat="${params.get('mat')}"]`);
      if (b) b.click();
    }
    if (params.has('scene')) {
      const b = lab.querySelector(`.seg-btn[data-scene="${params.get('scene')}"]`);
      if (b) b.click();
    }
    if (params.has('accent')) {
      const want = (params.get('accent') || '').toLowerCase();
      const b = Array.from(lab.querySelectorAll('.swatch')).find(s => (s.dataset.accent || '').toLowerCase() === want);
      if (b) b.click();
    }
  }

  /* ---------- gallery lightbox ---------- */
  const lightbox = document.getElementById('lightbox');
  const lbImg = document.getElementById('lbImg');
  const lbCap = document.getElementById('lbCap');
  const lbClose = document.getElementById('lbClose');
  let lastFocus = null;

  function openLightbox(src, cap) {
    if (!lightbox || !lbImg) return;
    lastFocus = document.activeElement;
    lbImg.src = src;
    lbImg.alt = cap || '';
    if (lbCap) lbCap.textContent = cap || '';
    lightbox.hidden = false;
    requestAnimationFrame(() => lightbox.classList.add('open'));
    document.body.style.overflow = 'hidden';
    if (lbClose) lbClose.focus();
  }
  function closeLightbox() {
    if (!lightbox) return;
    lightbox.classList.remove('open');
    document.body.style.overflow = '';
    window.setTimeout(() => {
      lightbox.hidden = true;
      if (lbImg) lbImg.src = '';
    }, 280);
    if (lastFocus && typeof lastFocus.focus === 'function') lastFocus.focus();
  }
  document.querySelectorAll('.g-item').forEach(fig => {
    fig.addEventListener('click', () => openLightbox(fig.dataset.full, fig.dataset.cap));
    fig.setAttribute('tabindex', '0');
    fig.setAttribute('role', 'button');
    fig.setAttribute('aria-label', `放大查看：${fig.dataset.cap || '截图'}`);
    fig.addEventListener('keydown', e => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        openLightbox(fig.dataset.full, fig.dataset.cap);
      }
    });
  });
  if (lbClose) lbClose.addEventListener('click', closeLightbox);
  if (lightbox) lightbox.addEventListener('click', e => {
    if (e.target === lightbox) closeLightbox();
  });
  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      if (lightbox && !lightbox.hidden) closeLightbox();
      if (navLinks) navLinks.classList.remove('open');
    }
  });

  /* ---------- copy build commands ---------- */
  const copyBtn = document.getElementById('copyBuild');
  const buildCmd = document.getElementById('buildCmd');
  if (copyBtn && buildCmd) {
    copyBtn.addEventListener('click', async () => {
      const text = buildCmd.textContent;
      let ok = false;
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(text);
          ok = true;
        }
      } catch (_) {}
      if (!ok) {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        try { ok = document.execCommand('copy'); } catch (_) {}
        ta.remove();
      }
      const old = copyBtn.textContent;
      copyBtn.textContent = ok ? '已复制 ✓' : '请手动复制';
      window.setTimeout(() => { copyBtn.textContent = old; }, 1600);
    });
  }

  /* ---------- subtle stage tweak: clock minute hand ---------- */
  const min = document.querySelector('.clock-min');
  if (min) {
    const now = new Date();
    const deg = (now.getMinutes() + now.getSeconds() / 60) * 6;
    min.style.animation = 'none';
    min.style.transform = `rotate(${deg}deg)`;
    min.style.transformOrigin = '50px 50px';
  }
})();
