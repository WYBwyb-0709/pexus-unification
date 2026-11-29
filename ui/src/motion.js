// Canvas 只做绘制；WASM 只做计算；JS 只调度 rAF。
(function (global) {
  'use strict';

  const MODE_INDEX = { standard: 0, ptc: 1, creative: 2, benchmark: 3 };

  class MotionRuntime {
    constructor() {
      this.canvas = document.getElementById('horizon-canvas');
      this.chart = document.getElementById('ledger-chart');
      this.mode = 0;
      this.last = 0;
      this.raf = null;
      this.reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      this.enabled = false;
    }

    async start() {
      await global.PexusWasm.init();
      if (!global.PexusWasm.ready || this.reduced) {
        // reduced motion：Canvas 动效降级为静态图。
        this.drawStatic();
        return;
      }
      global.PexusWasm.initParticles(120);
      this.enabled = true;
      this.last = performance.now();
      this.loop(this.last);
    }

    setMode(modeName) {
      this.mode = MODE_INDEX[modeName] ?? 0;
      if (this.reduced || !this.enabled) this.drawStatic();
    }

    loop(now) {
      const dt = Math.min(now - this.last, 32);
      this.last = now;
      global.PexusWasm.tick(dt, this.mode);
      this.drawParticles();
      this.raf = requestAnimationFrame((t) => this.loop(t));
    }

    drawParticles() {
      const canvas = this.canvas;
      if (!canvas) return;
      const ratio = window.devicePixelRatio || 1;
      const w = canvas.clientWidth, h = canvas.clientHeight;
      if (canvas.width !== Math.round(w * ratio) || canvas.height !== Math.round(h * ratio)) {
        canvas.width = Math.round(w * ratio);
        canvas.height = Math.round(h * ratio);
      }
      const ctx = canvas.getContext('2d');
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      if (this.mode !== 2) return; // 仅创造模式叠加粒子
      const count = global.PexusWasm.fieldCount;
      const positions = global.PexusWasm.positions(count);
      if (!positions) return;
      ctx.fillStyle = 'rgba(182, 156, 255, 0.85)';
      for (let i = 0; i < positions.length; i += 2) {
        const x = positions[i] * canvas.width;
        const y = ((positions[i + 1] + performance.now() / 12000) % 1) * canvas.height;
        ctx.fillRect(x, y, 1.5 * ratio, 1.5 * ratio);
      }
    }

    drawStatic() {
      const canvas = this.canvas;
      if (!canvas) return;
      const ctx = canvas.getContext('2d');
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      ctx.fillStyle = 'rgba(182, 156, 255, 0.35)';
      for (let i = 0; i < 24; i++) {
        ctx.fillRect((i * 37) % canvas.width, 1, 2, 2);
      }
    }

    drawChart(values) {
      const canvas = this.chart;
      if (!canvas) return;
      this._chartValues = values;
      const ctx = canvas.getContext('2d');
      const ratio = window.devicePixelRatio || 1;
      const w = canvas.width = Math.max(1, canvas.clientWidth) * ratio;
      const h = canvas.height = 120 * ratio;
      ctx.clearRect(0, 0, w, h);
      if (!values || !values.length) return;
      const max = Math.max(...values, 1);
      // 颜色从 CSS 变量读取，深浅主题自适应。
      const accent = getComputedStyle(document.documentElement)
        .getPropertyValue('--px-accent-2').trim() || '#B69CFF';
      ctx.strokeStyle = accent;
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      values.forEach((v, i) => {
        const x = (i / Math.max(values.length - 1, 1)) * w;
        const y = h - (v / max) * (h - 12) - 6;
        if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
      });
      ctx.stroke();
    }

    redrawChart() {
      this.drawChart(this._chartValues || []);
      if (this.reduced || !this.enabled) this.drawStatic();
    }
  }

  global.PexusMotion = new MotionRuntime();
})(window);
