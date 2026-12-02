// 视图交互逻辑：事件绑定 + 状态同步，虚拟列表窗口由 WASM 计算。
// 生产要点：RPC 用 requestId 防乱序、i18n 驱动全部文案、主题/语言持久化。
(function () {
  'use strict';

  const I18n = window.PexusI18n;
  const SOURCES = ['dsh', 'workbuddy', 'codebuddy', 'trae', 'opencode', 'cloud'];

  const state = {
    session: 'ui', mode: 'standard', theme: 'dark',
    tools: [], events: [], filter: '', subagents: [],
    unify: null, models: [], online: false, credentials: [],
    ledgerEvents: [], traceFilter: null, // [v0.4.0] 可验证溯源：真实账本事件 + 因果链过滤
    protocol: null, // [v0.7.0] server/discover 探测到的 MCP 协议版本
  };

  let requestSeq = 0;
  const $ = (id) => document.getElementById(id);
  const t = (key, ...args) => I18n.t(key, ...args);

  function setStatus(text, kind) {
    $('status-text').textContent = text;
    const dot = document.querySelector('.status__dot');
    dot.style.background = kind === 'error' ? 'var(--px-danger)'
      : kind === 'warn' ? 'var(--px-warning)' : 'var(--px-success)';
  }

  function toast(message, kind) {
    const el = document.createElement('div');
    el.className = 'toast' + (kind ? ' toast--' + kind : '');
    el.textContent = message;
    $('toast-stack').append(el);
    setTimeout(() => el.remove(), 3600);
  }

  async function rpc(method, params) {
    const id = ++requestSeq;
    const fullParams = Object.assign({ session: state.session, mode: state.mode }, params || {});
    const body = { jsonrpc: '2.0', id, method, params: fullParams };
    // [v0.7.0 SEP-2243] 发送路由镜像头，网关无需解析 body 即可策略路由；
    // 服务端会校验其与 body 一致，头/体不一致将被拒绝（-32020 HeaderMismatchError）。
    const headers = { 'Content-Type': 'application/json', 'Mcp-Method': method };
    if (method === 'tools/call' && typeof fullParams.name === 'string') {
      headers['Mcp-Name'] = fullParams.name;
    }
    try {
      const res = await fetch('/mcp', {
        method: 'POST', headers,
        body: JSON.stringify(body),
      });
      if (!res.ok) throw new Error('HTTP ' + res.status);
      const json = await res.json();
      // [v0.5.0 Low] 每个 fetch Promise 的响应天然与本请求的 id 对应，无需用
      // 全局 requestSeq 丢弃「非最新」请求——那会让并发刷新时先发的状态请求被
      // 误判作废，导致工具/会话面板停在旧数据。仅保留 id 一致性自检。
      if (json.id !== id) return null;
      state.online = true;
      return json.result || {};
    } catch (_) {
      if (!state.online) setStatus(t('status.offline'), 'warn');
      return null;
    }
  }

  function empty(container, key) {
    const el = document.createElement('div');
    el.className = 'empty';
    const icon = document.createElement('div');
    icon.className = 'empty__icon'; icon.setAttribute('aria-hidden', 'true'); icon.textContent = '◇';
    const label = document.createElement('div'); label.textContent = t(key);
    el.append(icon, label);
    container.replaceChildren(el);
  }

  // ---------- 主题与语言 ----------
  function applyTheme(theme) {
    state.theme = theme;
    document.documentElement.dataset.theme = theme;
    localStorage.setItem('pexus.theme', theme);
    $('theme-label').textContent = t(theme === 'dark' ? 'nav.theme.dark' : 'nav.theme.light');
    $('theme-icon').textContent = theme === 'dark' ? '◐' : '☀';
    if (window.PexusMotion && window.PexusMotion.redrawChart) window.PexusMotion.redrawChart();
  }

  function toggleTheme() {
    applyTheme(state.theme === 'dark' ? 'light' : 'dark');
    toast(t('status.theme'));
  }

  function toggleLang() {
    I18n.toggle();
    $('lang-label').textContent = I18n.lang === 'zh' ? '中文' : 'English';
    setStatus(t('status.lang'));
    renderTools(); renderSubagents(); renderUnifyChat(); renderEvents();
  }

  // ---------- 工具面板 ----------
  /// 依据工具 schema 生成可直接编辑的参数模板，减少手写 JSON 的负担。
  /// 只处理 JSON Schema 的 type 字段；未知类型退化为空字符串。
  function argumentTemplate(tool) {
    const schema = tool && tool.schema;
    const params = schema && schema.parameters;
    const props = params && params.properties && typeof params.properties === 'object'
      ? params.properties : null;
    if (!props) return '{}';
    const sample = (spec) => {
      const type = spec && spec.type;
      switch (type) {
        case 'string': return '';
        case 'number': case 'integer': return 0;
        case 'boolean': return false;
        case 'array': return [];
        case 'object': return {};
        default: return '';
      }
    };
    const out = {};
    // 必填项优先，再补可选属性；保持 schema 声明顺序。
    Object.keys(props).forEach((k) => { out[k] = sample(props[k]); });
    return JSON.stringify(out, null, 2);
  }

  async function refreshTools() {
    const result = await rpc('tools/list', {});
    if (!result) { renderTools(); return; }
    const tools = Array.isArray(result.tools) ? result.tools : [];
    if (tools.length) state.tools = tools;
    renderTools();
  }

  function renderTools() {
    const q = state.filter.trim().toLowerCase();
    const filtered = state.tools.filter((tool) => {
      if (!q) return true;
      const desc = (tool.schema && tool.schema.description) || tool.description || '';
      return tool.name.toLowerCase().includes(q) || String(desc).toLowerCase().includes(q);
    });
    $('tool-count').textContent = String(filtered.length);
    const list = $('tool-list');
    if (!filtered.length) { empty(list, 'empty.tools'); return; }
    const viewport = 320, itemHeight = 38;
    const [start, end] = window.PexusWasm.ready
      ? window.PexusWasm.virtualWindow(filtered.length, list.scrollTop, itemHeight, viewport)
      : [0, Math.min(filtered.length, 12)];
    const frag = document.createDocumentFragment();
    for (let i = start; i < end; i++) {
      const toolItem = filtered[i];
      const row = document.createElement('div');
      row.className = 'tool-item';
      row.setAttribute('role', 'listitem');
      const name = document.createElement('span');
      name.className = 'tool-item__name';
      name.textContent = toolItem.name;
      const writable = String(toolItem.side_effect || '').includes('write');
      const tag = document.createElement('span');
      tag.className = 'tool-item__tag' + (writable ? ' tool-item__tag--write' : '');
      tag.textContent = t(writable ? 'tag.write' : (toolItem.core ? 'tag.core' : 'tag.read'));
      row.append(name, tag);
      row.addEventListener('click', () => {
        $('call-name').value = toolItem.name;
        const template = argumentTemplate(toolItem);
        $('call-args').value = template;
        setStatus(t('status.template', toolItem.name));
        // 把用户注意力带到控制台，点选后即可改参数并调用。
        if ($('call-name').scrollIntoView) {
          $('call-name').scrollIntoView({ behavior: 'smooth', block: 'center' });
        }
      });
      frag.append(row);
    }
    list.replaceChildren(frag);
  }

  // ---------- 调用控制台 ----------
  /// [v0.6.0 High] 副作用工具调用前必须人工确认（MCP human-in-the-loop）。
  /// 展示工具名、服务端声明的副作用、参数摘要；参数摘要截断以防控制台回显密钥。
  function toolSideEffect(name) {
    const tool = state.tools.find((x) => x.name === name);
    return String((tool && tool.side_effect) || '').toLowerCase();
  }

  function argsDigest(args) {
    let s = typeof args === 'string' ? args : JSON.stringify(args || {});
    if (s && s.length > 160) s = s.slice(0, 160) + '…';
    return s || '{}';
  }

  async function callTool(name, args) {
    if (!name) { toast(t('field.error'), 'error'); return; }
    // 写/外部/不可逆副作用需显式确认；「不可信注解仅作参考」——这里确认是防御性
    // 默认：即便服务端把破坏性工具错标为只读，用户仍看到真实工具名与参数。
    const effect = toolSideEffect(name);
    const mutating = /write|external|irreversible/.test(effect);
    if (mutating) {
      const ok = window.confirm(t('confirm.tool.title') + '\n\n' + t('confirm.tool.body', name, effect || 'write', argsDigest(args)));
      if (!ok) { toast(t('confirm.cancelled'), 'warn'); return; }
    }
    setStatus(t('status.calling'));
    const result = await rpc('tools/call', { name, arguments: args });
    const out = $('call-result');
    if (!result) {
      out.textContent = t('error.backend');
      setStatus(t('error.backend'), 'error');
      toast(t('error.backend'), 'error');
      return;
    }
    out.textContent = JSON.stringify(result, null, 2);
    if (result.isError) {
      // 工具返回 isError 时给出醒目的可读提示，而不是让用户读原始 JSON。
      const msg = (result.content && result.content[0] && result.content[0].text) || t('status.error');
      setStatus(t('status.call.error', msg), 'error');
      toast(t('status.call.error', msg), 'error');
    } else {
      setStatus(t('status.called'), undefined);
    }
    state.events.push({ type: 'tool_call', name, at: Date.now() });
    renderEvents();
    // 工具写账本后刷新真实溯源事件，让 UI 立即看到可验证的执行链。
    refreshLedger();
  }

  // ---------- 因果账本 ----------
  /// [v0.4.0] 拉取真实账本事件，供 UI 展示 correlation/causation 溯源链。
  /// 调研：48% 开发者只在能验证答案时信任 AI；可引用的执行链是入场券。
  async function refreshLedger() {
    const result = await rpc('ledger/query', {
      session: state.session,
      correlation_id: state.traceFilter || undefined,
      limit: 50,
    });
    if (!result) return;
    state.ledgerEvents = Array.isArray(result.events) ? result.events : [];
    renderEvents();
  }

  function shortId(s, n) {
    const v = String(s || '');
    return v.length > n ? v.slice(0, n) + '…' : v;
  }

  function renderEvents() {
    const list = $('ledger-list');
    // 优先展示后端真实事件（带溯源字段），缺失时回退到本地会话事件。
    const real = state.ledgerEvents;
    const count = real.length || state.events.length;
    $('event-count').textContent = String(count);

    // 过滤状态提示 + 清除按钮（用 DOM 构建，避免注入）。
    if (state.traceFilter) {
      const bar = document.createElement('div');
      bar.className = 'ledger-filter';
      const label = document.createElement('span');
      label.textContent = t('ledger.corr') + ': ' + shortId(state.traceFilter, 12);
      const clear = document.createElement('button');
      clear.type = 'button';
      clear.textContent = t('ledger.clear_filter');
      clear.addEventListener('click', () => { state.traceFilter = null; refreshLedger(); });
      bar.append(label, clear);
      list.replaceChildren(bar);
    } else if (!real.length) {
      const hint = document.createElement('div');
      hint.className = 'ledger-hint';
      hint.textContent = t('ledger.filter_hint');
      list.append(hint);
    }

    if (real.length) {
      real.forEach((e) => {
        const row = document.createElement('div');
        row.className = 'event-item';
        row.setAttribute('role', 'listitem');
        const time = document.createElement('span');
        // [v0.14.0] 后端缺失时间戳写 0，旧逻辑 `Number(ts)||Date.now()`
        // 会把 0/非法值误标为「现在」；用 Number.isFinite 判定，缺失显示占位。
        const ts = Number(e.ts_ms);
        time.textContent = Number.isFinite(ts) && ts > 0
          ? new Date(ts).toLocaleTimeString()
          : '—';
        const type = document.createElement('span');
        type.textContent = ' · ' + String(e.event_type || '') + ' ';
        const corr = document.createElement('button');
        corr.type = 'button';
        corr.className = 'event-trace';
        corr.textContent = t('ledger.corr') + ':' + shortId(e.correlation_id, 8);
        corr.title = String(e.correlation_id || '');
        corr.addEventListener('click', () => { state.traceFilter = e.correlation_id; refreshLedger(); });
        const cause = document.createElement('span');
        cause.textContent = ' ' + t('ledger.cause') + ':' + shortId(e.causation_id, 8);
        row.append(time, type, corr, cause);
        list.append(row);
      });
    } else if (!state.traceFilter) {
      state.events.slice(-24).forEach((e) => {
        const row = document.createElement('div');
        row.className = 'event-item';
        row.textContent = new Date(e.at).toLocaleTimeString() + ' · ' + e.type + ' · ' + (e.name || '');
        list.append(row);
      });
      if (!state.events.length) empty(list, 'empty.events');
    }

    if (window.PexusMotion && window.PexusMotion.drawChart) {
      const buckets = 24;
      const density = new Array(buckets).fill(0);
      const source = real.length ? real : state.events;
      source.forEach((_, i) => { density[Math.min(buckets - 1, Math.floor(i / buckets))] += 1; });
      window.PexusMotion.drawChart(density);
    }
  }

  // ---------- SubAgent ----------
  async function refreshSubagents() {
    const result = await rpc('subagents/list', {});
    if (!result) { renderSubagents(); return; }
    state.subagents = Array.isArray(result.subagents) ? result.subagents : [];
    renderSubagents();
  }

  function renderSubagents() {
    const list = $('subagent-list');
    $('subagent-count').textContent = String(state.subagents.length);
    if (!state.subagents.length) { empty(list, 'empty.subagents'); return; }
    const frag = document.createDocumentFragment();
    state.subagents.slice().reverse().forEach((agent) => {
      const card = document.createElement('div');
      card.className = 'card';
      card.setAttribute('role', 'listitem');
      card.innerHTML = '<div class="card__head"><span class="card__title"></span><span class="card__state"></span></div><div class="card__meta"></div>';
      card.querySelector('.card__title').textContent = String(agent.id || '').slice(0, 8);
      const stateValue = String(agent.state || '').toLowerCase();
      const known = ['spawning', 'running', 'completed', 'cancelled', 'failed'].includes(stateValue);
      const stateEl = card.querySelector('.card__state');
      stateEl.textContent = known ? t('state.subagent.' + stateValue) : String(agent.state || '');
      stateEl.classList.add('card__state--' + stateValue);
      card.querySelector('.card__meta').textContent =
        (agent.model ? agent.model + ' · ' : '') +
        (agent.depth !== undefined ? 'depth ' + agent.depth + ' · ' : '') +
        (agent.created_at_ms ? new Date(agent.created_at_ms).toLocaleString() : '');
      frag.append(card);
    });
    list.replaceChildren(frag);
  }

  async function spawnSubagent(task) {
    const payload = { task };
    const model = $('spawn-model').value;
    if (model) payload.model = model;
    payload.depth = Number($('spawn-depth').value) || 0;
    const result = await rpc('subagents/spawn', payload);
    if (result && result.subagent) {
      toast(t('status.spawned'), 'success');
      state.events.push({ type: 'subagent_spawn', name: String(result.subagent.id || '').slice(0, 8), at: Date.now() });
      renderEvents();
    } else toast(t('field.error'), 'error');
    await refreshSubagents();
  }

  // ---------- UnifyChat ----------
  async function refreshUnifyChat() {
    const result = await rpc('unifychat/status', {});
    if (!result) {
      state.unify = null;
      state.unifyOffline = true;
      renderUnifyChat();
      return;
    }
    state.unifyOffline = false;
    state.unify = result;
    const models = await rpc('model/providers', {});
    if (models && Array.isArray(models.models)) {
      state.models = models.models.filter((m) => m.includes(':'));
      updateModelOptions();
    }
    // 凭证状态独立拉取，失败不影响主面板。
    try {
      const auth = await rpc('auth/status', {});
      state.credentials = auth && Array.isArray(auth.providers) ? auth.providers : [];
    } catch (_) {
      state.credentials = [];
    }
    renderCredentials();
    renderUnifyChat();
  }

  function renderCredentials() {
    const list = $('credential-list');
    if (!list) return;
    list.replaceChildren();
    const creds = state.credentials || [];
    if (!creds.length) {
      empty(list, state.online ? 'empty.credentials' : 'status.offline');
      return;
    }
    creds.forEach((c) => {
      const row = document.createElement('div');
      row.className = 'credential-row';
      const sourceKey = 'credential.source.' + (c.source || 'missing');
      const sourceText = t(sourceKey);
      const name = document.createElement('span');
      name.className = 'credential-name';
      name.textContent = c.id || '?';
      const badge = document.createElement('span');
      badge.className = 'credential-badge' + (c.configured ? ' is-ok' : '');
      badge.textContent = sourceText;
      const fp = document.createElement('span');
      fp.className = 'credential-fp';
      fp.textContent = c.fingerprint || '—';
      row.append(name, badge, fp);
      list.append(row);
    });
  }

  function updateModelOptions() {
    const select = $('spawn-model');
    const current = select.value;
    select.replaceChildren();
    const opt = document.createElement('option');
    opt.value = ''; opt.textContent = 'model: default';
    select.append(opt);
    state.models.slice(0, 16).forEach((m) => {
      const o = document.createElement('option');
      o.value = m.split(':').slice(1).join(':'); o.textContent = m;
      select.append(o);
    });
    select.value = current;
  }

  function renderUnifyChat() {
    const strip = $('unifychat-stats');
    const list = $('unifychat-list');
    if (!state.unify) { empty(list, state.online ? 'field.loading' : 'status.offline'); return; }
    const bySource = state.unify.by_source || {};
    strip.replaceChildren();
    [['conversations', state.unify.conversations], ['messages', state.unify.messages],
     ['sources', Object.keys(bySource).length]].forEach(([key, value]) => {
      const el = document.createElement('div');
      el.className = 'stat';
      el.textContent = t('field.' + key);
      const b = document.createElement('b');
      b.textContent = String(value || 0);
      el.append(b);
      strip.append(el);
    });
    $('unifychat-source-count').textContent = String(Object.keys(bySource).length);
    const sources = SOURCES.map((id) => ({ id, count: bySource[id] || 0 }));
    if (!sources.some((s) => s.count > 0)) { empty(list, 'empty.unifychat'); }
    else {
      const frag = document.createDocumentFragment();
      sources.filter((s) => s.count > 0).forEach((s) => {
        const card = document.createElement('div');
        card.className = 'card';
        card.setAttribute('role', 'listitem');
        card.innerHTML = '<div class="card__head"><span class="card__title"></span><span class="card__state card__state--completed"></span></div>';
        card.querySelector('.card__title').textContent = t('source.' + s.id);
        card.querySelector('.card__state').textContent = s.count;
        const btn = document.createElement('button');
        btn.className = 'secondary btn-icon';
        btn.style.marginTop = '8px';
        btn.textContent = t('action.sync');
        btn.addEventListener('click', async () => {
          setStatus(t('status.loading'));
          await rpc('unifychat/sync', { source: s.id });
          setStatus(t('status.synced'), 'success');
          toast(t('status.synced'), 'success');
          await refreshUnifyChat();
        });
        card.append(btn);
        frag.append(card);
      });
      list.replaceChildren(frag);
    }
  }

  // ---------- 模式 / 快捷键 ----------
  async function setMode(mode) {
    // [v0.6.0 Medium] 先与后端确认再改本地状态：避免 Creative/Benchmark
    // 需要 confirm 却被拒绝时，UI 仍显示「已切换」的状态欺骗。
    const needsConfirm = mode === 'creative' || mode === 'benchmark';
    if (needsConfirm && !window.confirm(t('confirm.mode.body', mode))) {
      setStatus(t('status.mode.failed'), 'warn');
      return;
    }
    const result = await rpc('pexus/mode', { target: mode, confirm: needsConfirm });
    if (result === null || result.isError) {
      // 后端不可用或确认被拒：保持原有模式，不更新 UI。
      setStatus(result && result.isError ? t('status.mode.failed') : t('error.backend'), 'warn');
      return;
    }
    // 后端已确认，现在同步本地状态。
    state.mode = mode;
    document.documentElement.dataset.mode = mode;
    document.querySelectorAll('.mode-btn').forEach((b) => {
      b.setAttribute('aria-pressed', String(b.dataset.modeTarget === mode));
    });
    if (window.PexusMotion) window.PexusMotion.setMode(mode);
    setStatus(t('status.mode', mode));
    refreshTools();
  }

  function bindShortcuts() {
    document.addEventListener('keydown', (e) => {
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === 'k') {
        e.preventDefault(); $('tool-search').focus(); $('tool-search').select();
      } else if (mod && e.key.toLowerCase() === 'r') {
        e.preventDefault(); refreshTools(); refreshSubagents(); refreshUnifyChat();
        toast(t('action.refresh'));
      } else if (mod && e.key === '.') {
        e.preventDefault(); halt();
      } else if (e.key === 'Escape') {
        $('toast-stack').replaceChildren();
      }
    });
  }

  async function halt() {
    await rpc('pexus/halt', {});
    setStatus(t('status.halted'), 'error');
    toast(t('status.halted'), 'error');
  }

  // ---------- 绑定与启动 ----------
  function bind() {
    document.querySelectorAll('.mode-btn').forEach((btn) => {
      btn.addEventListener('click', () => setMode(btn.dataset.modeTarget));
    });
    $('lang-btn').addEventListener('click', toggleLang);
    $('theme-btn').addEventListener('click', toggleTheme);
    $('tool-search').addEventListener('input', (e) => { state.filter = e.target.value; renderTools(); });
    $('tool-list').addEventListener('scroll', renderTools);
    $('tools-refresh').addEventListener('click', refreshTools);
    $('subagents-refresh').addEventListener('click', refreshSubagents);
    $('unifychat-refresh').addEventListener('click', refreshUnifyChat);
    $('call-form').addEventListener('submit', (e) => {
      e.preventDefault();
      let args;
      try { args = JSON.parse($('call-args').value); }
      catch (_) { toast(t('error.args'), 'error'); setStatus(t('error.args'), 'error'); return; }
      callTool($('call-name').value.trim(), args);
    });
    $('spawn-form').addEventListener('submit', (e) => {
      e.preventDefault();
      const task = $('spawn-task').value.trim();
      if (!task) return;
      spawnSubagent(task);
      $('spawn-task').value = '';
    });
    $('halt-btn').addEventListener('click', halt);
    bindShortcuts();
    I18n.onChange(() => {
      $('lang-label').textContent = I18n.lang === 'zh' ? '中文' : 'English';
      $('theme-label').textContent = t(state.theme === 'dark' ? 'nav.theme.dark' : 'nav.theme.light');
      setStatus(t('status.ready'));
    });
  }

  async function boot() {
    I18n.init();
    const savedTheme = localStorage.getItem('pexus.theme');
    applyTheme(savedTheme === 'light' || savedTheme === 'dark' ? savedTheme : 'dark');
    $('lang-label').textContent = I18n.lang === 'zh' ? '中文' : 'English';
    $('session-info').textContent = 'session: ' + state.session;
    $('session-name').textContent = 'session: ' + state.session;
    bind();
    if (window.PexusPerf) window.PexusPerf.start();
    await window.PexusWasm.init();
    if (window.PexusMotion) await window.PexusMotion.start();
    renderTools(); renderEvents(); renderSubagents();
    setStatus(t('status.loading'));
    // [v0.7.0] MCP 2026-07-28：先做无状态能力探测（server/discover），
    // 记录协议版本供状态栏显示；失败不影响后续功能（向后兼容旧运行时）。
    const discovery = await rpc('server/discover', {
      _meta: { 'io.modelcontextprotocol/protocolVersion': '2026-07-28' },
    });
    if (discovery && Array.isArray(discovery.supportedVersions)) {
      state.protocol = discovery.supportedVersions[0];
      const pv = $('protocol-info');
      if (pv) pv.textContent = 'MCP ' + state.protocol;
    }
    await refreshTools();
    await refreshSubagents();
    await refreshUnifyChat();
    await refreshLedger();
    setStatus(t('status.ready'));
    toast(t('toast.welcome'));
  }

  document.addEventListener('DOMContentLoaded', boot);
})();
