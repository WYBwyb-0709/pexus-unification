// WASM 桥接：只做实例化与导出调用，不写业务逻辑、不做动效计算。
// 构建期会把预编译并 Brotli 预压缩的 WASM 内联为 base64（见 scripts/build_wasm.sh）。
(function (global) {
  'use strict';

  const EXPORTS = [
    'px_motion_init', 'px_motion_tick', 'px_motion_positions',
    'px_ease', 'px_mode_color', 'px_virtual_window', 'px_positions_ptr', 'px_window_ptr',
  ];

  const PexusWasm = {
    instance: null,
    ready: false,
    memory: null,
    fieldCount: 0,

    async init() {
      if (this.ready) return this;
      try {
        let bytes;
        if (global.__PEXUS_WASM_BASE64__) {
          const bin = atob(global.__PEXUS_WASM_BASE64__);
          bytes = new Uint8Array(bin.length);
          for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        } else {
          const res = await fetch('./wasm/pexus_motion.wasm');
          if (!res.ok) throw new Error('WASM 资源不可用');
          bytes = new Uint8Array(await res.arrayBuffer());
        }
        const started = performance.now();
        const module = await WebAssembly.compile(bytes);
        this.instance = await WebAssembly.instantiate(module, { env: {} });
        if (global.PexusPerf) {
          global.PexusPerf.markWasmInstantiate(performance.now() - started);
        }
        this.memory = this.instance.exports.memory;
        this.ready = true;
      } catch (e) {
        console.warn('[pexus] WASM 不可用，动效降级为静态 CSS:', e);
        this.ready = false;
      }
      return this;
    },

    call(name, args) {
      if (!this.ready) return undefined;
      const fn = this.instance.exports[name];
      return fn ? fn.apply(null, args) : undefined;
    },

    initParticles(count) {
      this.fieldCount = this.call('px_motion_init', [count]) || 0;
      return this.fieldCount;
    },

    tick(dtMs, mode) {
      this.call('px_motion_tick', [dtMs, mode]);
    },

    positions(count) {
      if (!this.ready) return null;
      const ptr = this.call('px_positions_ptr', []);
      const out = new Float32Array(this.memory.buffer, ptr, count * 2);
      const written = this.call('px_motion_positions', [ptr, count * 2]);
      if (!written) return null;
      return out.slice(0, written);
    },

    virtualWindow(total, scroll, itemHeight, viewport) {
      const ptr = this.call('px_window_ptr', []);
      this.call('px_virtual_window', [total, scroll, itemHeight, viewport, ptr]);
      const view = new Uint32Array(this.memory.buffer, ptr, 2);
      return [view[0], view[1]];
    },
  };

  global.PexusWasm = PexusWasm;
})(window);
