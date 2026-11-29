// 运行时性能采样：把设计基线 §1.3.4 的动效预算做成可实测的数字。
// 只做测量与上报，不参与动效计算；可被 benchmark 套件读取。
(function (global) {
  'use strict';

  const SAMPLE_MS = 30_000;
  const LONG_TASK_MS = 16;

  const Perf = {
    wasmInstantiateMs: 0,
    frames: [],
    frameDrops: 0,
    longTasks: 0,
    taskObserver: null,
    raf: null,
    startedAt: 0,
    lastFrame: 0,

    markWasmInstantiate(ms) {
      this.wasmInstantiateMs = ms;
    },

    start() {
      if (this.raf !== null) return;
      this.frames = [];
      this.frameDrops = 0;
      this.startedAt = performance.now();
      this.lastFrame = this.startedAt;
      try {
        this.taskObserver = new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) {
            if (entry.duration > LONG_TASK_MS) this.longTasks += 1;
          }
        });
        this.taskObserver.observe({ entryTypes: ['longtask'] });
      } catch (_) {
        // 浏览器不支持 longtask 观察时降级为不计。
      }
      const tick = (now) => {
        const delta = now - this.lastFrame;
        this.lastFrame = now;
        this.frames.push(delta);
        if (delta > 20) this.frameDrops += 1; // 低于 50fps 视为掉帧
        if (now - this.startedAt < SAMPLE_MS) {
          this.raf = requestAnimationFrame(tick);
        } else {
          this.raf = null;
          if (this.taskObserver) this.taskObserver.disconnect();
        }
      };
      this.raf = requestAnimationFrame(tick);
    },

    report() {
      const frames = this.frames.slice().sort((a, b) => a - b);
      const p95 = frames.length ? frames[Math.min(frames.length - 1, Math.floor(frames.length * 0.95))] : 0;
      const avg = frames.length ? frames.reduce((a, b) => a + b, 0) / frames.length : 0;
      const fps = avg > 0 ? 1000 / avg : 0;
      const dropRate = frames.length ? this.frameDrops / frames.length : 0;
      return {
        sample_ms: SAMPLE_MS,
        frames: frames.length,
        fps: Number(fps.toFixed(1)),
        frame_p95_ms: Number(p95.toFixed(2)),
        drop_rate: Number(dropRate.toFixed(4)),
        long_tasks: this.longTasks,
        wasm_instantiate_ms: Number(this.wasmInstantiateMs.toFixed(2)),
        budget: {
          fps_min: 55,
          drop_rate_max: 0.05,
          long_task_ms_max: LONG_TASK_MS,
          wasm_instantiate_ms_max: 30,
        },
        pass: {
          fps: fps >= 55,
          drop_rate: dropRate < 0.05,
          long_tasks: this.longTasks === 0,
          wasm_instantiate: this.wasmInstantiateMs < 30,
        },
      };
    },
  };

  global.PexusPerf = Perf;
})(window);
