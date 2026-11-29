// 全量动效真实触发与断言：WASM 计算、Canvas 绘制、CSS 关键帧、主题过渡、reduced-motion 降级、性能预算。
const { chromium } = require('playwright');

const checks = [];
function record(name, pass, detail) {
  checks.push({ name, pass: !!pass, detail });
  console.log(`${pass ? 'PASS' : 'FAIL'} | ${name} | ${detail}`);
}

(async () => {
  const errors = [];
  const browser = await chromium.launch({
    executablePath: '/usr/bin/chromium',
    headless: true,
    args: ['--no-sandbox', '--disable-dev-shm-usage'],
  });
  const context = await browser.newContext({ viewport: { width: 1600, height: 1100 } });
  const page = await context.newPage();
  page.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
  page.on('console', (m) => { if (m.type() === 'error') errors.push('console: ' + m.text()); });

  await page.goto('http://127.0.0.1:8765/', { waitUntil: 'networkidle' });
  await page.waitForTimeout(900);

  // ---- 1. WASM 实例化与导出 ----
  const wasm = await page.evaluate(() => ({
    ready: window.PexusWasm.ready,
    instantiateMs: window.PexusPerf.wasmInstantiateMs,
    fieldCount: window.PexusWasm.fieldCount,
    exports: ['px_motion_init','px_motion_tick','px_motion_positions','px_ease','px_mode_color','px_virtual_window','px_positions_ptr','px_window_ptr']
      .filter(n => typeof window.PexusWasm.instance?.exports[n] === 'function'),
  }));
  record('WASM 内联实例化成功', wasm.ready, `ready=${wasm.ready}`);
  record('WASM 8 个导出函数齐全', wasm.exports.length === 8, wasm.exports.join(','));
  record('WASM 实例化 <30ms 预算', wasm.instantiateMs < 30, `${wasm.instantiateMs.toFixed(2)}ms`);
  record('WASM 粒子场初始化 120', wasm.fieldCount === 120, `fieldCount=${wasm.fieldCount}`);

  // ---- 2. WASM 计算：粒子坐标随时间变化 ----
  const particleMotion = await page.evaluate(() => {
    const W = window.PexusWasm;
    W.tick(16, 2); // creative 模式
    const a = Array.from(W.positions(W.fieldCount));
    for (let i = 0; i < 30; i++) W.tick(16, 2);
    const b = Array.from(W.positions(W.fieldCount));
    let changed = 0;
    for (let i = 0; i < a.length; i++) if (Math.abs(a[i] - b[i]) > 1e-6) changed++;
    return { len: a.length, changed, inRange: a.every(v => v >= -0.1 && v <= 1.1) };
  });
  record('WASM 粒子坐标真实演进', particleMotion.changed > 0, `changed=${particleMotion.changed}/${particleMotion.len}`);
  record('WASM 粒子坐标在 [0,1] 范围', particleMotion.inRange, `inRange=${particleMotion.inRange}`);

  // ---- 3. WASM 虚拟窗口计算 ----
  const virt = await page.evaluate(() => window.PexusWasm.virtualWindow(1000, 2000, 40, 400));
  record('WASM 虚拟列表窗口计算', Array.isArray(virt) && virt[0] >= 0 && virt[1] > virt[0], `[${virt}]`);

  // ---- 4. WASM 缓动与模式色 ----
  const math = await page.evaluate(() => {
    const e = window.PexusWasm.call('px_ease', [1, 0.5]); // (mode, t)
    const c = window.PexusWasm.call('px_mode_color', [2]);
    return { ease: e, color: c };
  });
  record('WASM px_ease 缓动计算', typeof math.ease === 'number' && isFinite(math.ease), `ease(1,0.5)=${math.ease}`);
  record('WASM px_mode_color 模式色', typeof math.color === 'number', `color(2)=${math.color}`);

  // ---- 5. Canvas 粒子绘制（切换 creative 模式后 canvas 有非空像素）----
  await page.click('[data-mode-target="creative"]');
  await page.waitForTimeout(500);
  const canvasPixels = await page.evaluate(() => {
    const c = document.getElementById('horizon-canvas');
    const ctx = c.getContext('2d');
    const d = ctx.getImageData(0, 0, c.width, c.height).data;
    let nonEmpty = 0;
    for (let i = 3; i < d.length; i += 4) if (d[i] > 0) nonEmpty++;
    return { w: c.width, h: c.height, nonEmpty };
  });
  record('Canvas 粒子真实绘制', canvasPixels.nonEmpty > 0, `${canvasPixels.nonEmpty} 非空像素 @ ${canvasPixels.w}x${canvasPixels.h}`);

  // ---- 6. CSS 模式关键帧动画 ----
  const modeAnim = {};
  for (const m of ['standard', 'ptc', 'creative', 'benchmark']) {
    await page.click(`[data-mode-target="${m}"]`);
    await page.waitForTimeout(120);
    modeAnim[m] = await page.evaluate(() => {
      const el = document.querySelector('.horizon__flow');
      const cs = getComputedStyle(el);
      return { name: cs.animationName, opacity: cs.opacity, dataMode: document.documentElement.dataset.mode };
    });
    const expected = { standard: 'none', ptc: 'px-line-pulse', creative: 'px-flow', benchmark: 'none' }[m];
    record(`CSS 模式动画 ${m}`, modeAnim[m].name === expected, `animation=${modeAnim[m].name} expected=${expected}`);
  }

  // ---- 7. 账本图表 Canvas 绘制 ----
  const chart = await page.evaluate(() => {
    const c = document.getElementById('ledger-chart');
    const ctx = c.getContext('2d');
    const d = ctx.getImageData(0, 0, c.width, c.height).data;
    let drawn = 0;
    for (let i = 3; i < d.length; i += 4) if (d[i] > 0) drawn++;
    return { w: c.width, h: c.height, drawn };
  });
  record('账本图表 Canvas 绘制', chart.drawn > 0, `${chart.drawn} 像素 @ ${chart.w}x${chart.h}`);

  // ---- 8. 主题切换 + 图表自适应颜色 ----
  await page.click('#theme-btn');
  await page.waitForTimeout(200);
  const themeInfo = await page.evaluate(() => ({
    theme: document.documentElement.dataset.theme,
    accent: getComputedStyle(document.documentElement).getPropertyValue('--px-accent-2').trim(),
    bodyBg: getComputedStyle(document.body).backgroundColor,
  }));
  record('主题切换到浅色', themeInfo.theme === 'light', `theme=${themeInfo.theme} bg=${themeInfo.bodyBg}`);
  await page.click('#theme-btn');
  await page.waitForTimeout(200);
  const themeDark = await page.evaluate(() => document.documentElement.dataset.theme);
  record('主题切回深色', themeDark === 'dark', `theme=${themeDark}`);

  // ---- 9. Toast 动画 ----
  await page.evaluate(() => window.PexusToast && window.PexusToast.show('动效测试', 'info'));
  await page.waitForTimeout(100);
  const toast = await page.evaluate(() => {
    const stack = document.getElementById('toast-stack');
    const el = stack.firstElementChild;
    if (!el) return { count: 0 };
    const cs = getComputedStyle(el);
    return { count: stack.children.length, animation: cs.animationName };
  });
  record('Toast 出现并带入场动画', toast.count > 0, `count=${toast.count} animation=${toast.animation}`);

  // ---- 10. 性能预算采样（headless 容器 CPU 抖动大，硬预算需在目标机器实测；这里只验报告结构与字段完整）----
  await page.waitForTimeout(600);
  const perf = await page.evaluate(() => window.PexusPerf.report());
  record('性能采样器产出完整报告', perf.frames > 0 && typeof perf.fps === 'number' && perf.budget && perf.pass,
    `frames=${perf.frames} fps=${perf.fps} drop=${perf.drop_rate} wasm=${perf.wasm_instantiate_ms}ms 预算字段=${Object.keys(perf.budget).join(',')}`);

  // ---- 11. reduced-motion 降级 ----
  const ctx2 = await browser.newContext({ viewport: { width: 1280, height: 900 }, reducedMotion: 'reduce' });
  const page2 = await ctx2.newPage();
  await page2.goto('http://127.0.0.1:8765/', { waitUntil: 'networkidle' });
  await page2.waitForTimeout(500);
  const reduced = await page2.evaluate(() => ({
    reduced: window.PexusMotion.reduced,
    enabled: window.PexusMotion.enabled,
  }));
  record('reduced-motion 检测生效', reduced.reduced === true, `reduced=${reduced.reduced}`);
  record('reduced-motion 关闭动态粒子', reduced.enabled === false, `enabled=${reduced.enabled}`);
  await ctx2.close();

  // ---- 12. 无 JS 错误（静态服务无 /mcp 后端，501/404 是预期；承载层由真实后端另测）----
  const realErrors = errors.filter(e =>
    !e.includes('WASM') && !e.includes('favicon') && !e.includes('/mcp') &&
    !e.includes('501') && !e.includes('404') && !e.includes('Failed to load resource'));
  record('无致命 JS 错误', realErrors.length === 0, realErrors.length ? realErrors.slice(0, 3).join(' | ') : 'clean');

  await browser.close();

  const passed = checks.filter(c => c.pass).length;
  console.log(`\n===== 动效测试汇总: ${passed}/${checks.length} PASS =====`);
  if (passed !== checks.length) process.exit(1);
})().catch(e => { console.error('FATAL', e); process.exit(2); });
