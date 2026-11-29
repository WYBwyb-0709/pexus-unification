// 运行时性能采样：把设计基线 §1.3.4 的动效预算做成可实测的数字。
// 只做测量与上报，不参与动效计算；可被 benchmark 套件读取。
(function (global) {
  'use strict';

  const SAMPLE_MS = 30_000;
  // longtask 条目浏览器下限就是 50ms；用 16ms 计数毫无意义，统一按 50ms 计。
  const LONG_TASK_MS = 50;
  // 掉帧阈值对齐预算 fps_min=55：1000/55≈18.18ms，而非 20ms（50fps）。
  const FRAME_BUDGET_MS = 1000 / 55;

  const Perf = {
    wasmInstantiateMs: 0,
    frames: [],
    frameDrops: 0,
    longTasks: 0,
    taskObserver: null,
    raf: null,
    startedAt: 0,
    lastFrame: 0,
    elapsedMs: 0, // 实际有效采样时长（切后台暂停，不计入）
    paused: false,

    markWasmInstantiate(ms) {
      this.wasmInstantiateMs = ms;
    },

    stopObserver() {
      if (this.taskObserver) {
        this.taskObserver.disconnect();
        this.taskObserver = null;
      }
    },

    observeTasks() {
      if (this.taskObserver) return;
      try {
        this.taskObserver = new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) {
            if (entry.duration > LONG_TASK_MS) this.longTasks += 1;
          }
        });
        this.taskObserver.observe({ entryTypes: ['longtask'] });
      } catch (_) {
        // 浏览器不支持 longtask 观察时降级为不计。
        this.taskObserver = null;
      }
    },

    start() {
      // 二次采样：先停上一轮，再清空所有累积计数，杜绝跨轮累加误判。
      if (this.raf !== null) cancelAnimationFrame(this.raf);
      this.raf = null;
      this.stopObserver();
      this.frames = [];
      this.frameDrops = 0;
      this.longTasks = 0;
      this.wasmInstantiateMs = 0;
      this.elapsedMs = 0;
      this.paused = false;
      this.startedAt = performance.now();
      this.lastFrame = this.startedAt;
      this.observeTasks();
      this.raf = requestAnimationFrame(tick);
    },

    pause() {
      if (!this.startedAt) return;
      if (this.raf !== null) cancelAnimationFrame(this.raf);
      this.raf = null;
      this.stopObserver();
      this.paused = true;
    },

    resume() {
      // 恢复时重置计时基准，避免后台停顿产生巨型 delta 被当成掉帧。
      if (!this.startedAt || !this.paused || this.elapsedMs >= SAMPLE_MS) return;
      this.paused = false;
      this.lastFrame = performance.now();
      this.observeTasks();
      this.raf = requestAnimationFrame(tick);
    },

    report() {
      const frames = this.frames.slice().sort((a, b) => a - b);
      const p95 = frames.length ? frames[Math.min(frames.length - 1, Math.floor(frames.length * 0.95))] : 0;
      const avg = frames.length ? frames.reduce((a, b) => a + b, 0) / frames.length : 0;
      const fps = avg > 0 ? 1000 / avg : 0;
      const dropRate = frames.length ? this.frameDrops / frames.length : 0;
      return {
        sample_ms: SAMPLE_MS, // 目标采样时长（保留原字段语义，向后兼容）
        actual_sample_ms: Number(this.elapsedMs.toFixed(1)), // 实际有效采样时长
        complete: this.elapsedMs >= SAMPLE_MS, // 采样时长达标才算完整报告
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
          frame_budget_ms: Number(FRAME_BUDGET_MS.toFixed(2)),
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

  // 抽成模块级 arrow，规避 requestAnimationFrame 回调的 this 丢失。
  const tick = (now) => {
    const delta = now - Perf.lastFrame;
    Perf.lastFrame = now;
    Perf.frames.push(delta);
    Perf.elapsedMs += delta;
    if (delta > FRAME_BUDGET_MS) Perf.frameDrops += 1;
    if (Perf.elapsedMs >= SAMPLE_MS) {
      Perf.raf = null;
      Perf.stopObserver();
    } else {
      Perf.raf = requestAnimationFrame(tick);
    }
  };

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) Perf.pause();
    else Perf.resume();
  });

  global.PexusPerf = Perf;
})(window);
