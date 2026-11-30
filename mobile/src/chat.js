// Pexus Mesh 移动端：RPC 桥接 + 会话/消息渲染 + 发送 + relay 管理 + 主题/语言 + PWA。
(function () {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const I18n = window.PxMeshI18n;
  const t = (k, ...a) => I18n.t(k, ...a);

  // [v0.5.0 High] RPC 端点安全：仅允许同源地址，禁止 URL ?api= 静默劫持。
  // 风险：诱导点击 ?api=https://evil 会把 mesh/send 明文、mesh/identity 身份外发，
  // 且旧实现写入 localStorage 长期生效。现在跨源一律拒绝并回退同源 /mcp。
  function sanitizeApiBase(raw) {
    if (!raw) return '/mcp';
    try {
      const u = new URL(raw, location.href);
      // 只允许同源；相对路径（/mcp、/foo）天然同源。
      if (u.origin !== location.origin) return '/mcp';
      // 规范化为同源路径，禁止 userinfo 等混淆。
      if (u.username || u.password) return '/mcp';
      return u.pathname.replace(/\/$/, '') || '';
    } catch (_) {
      return '/mcp';
    }
  }
  // URL ?api= 不再持久化（防止一次性诱导链接永久劫持）；仅手动设置才写入 localStorage。
  const fromUrl = new URLSearchParams(location.search).get('api');
  let apiBase = sanitizeApiBase(fromUrl || localStorage.getItem('px-mesh-api') || '/mcp');
  const endpoint = apiBase === '/' ? '/mcp' : apiBase + '/mcp';

  let seq = 0;
  let online = false;
  let identity = null;
  let status = null;
  let convs = [];
  let activePeer = null;
  let peerAddr = {}; // peer hex -> p2p addr
  let lastReport = null;

  // failFast=true 时把错误抛给调用方（用于发送，直接拿到本次错误文本）。
  async function rpc(method, params, failFast) {
    const id = ++seq;
    let result = null;
    let error = null;
    try {
      const res = await fetch(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id, method, params: params || {} }),
      });
      if (!res.ok) throw new Error('HTTP ' + res.status);
      const json = await res.json();
      if (json.error) throw new Error(json.error.message || 'rpc error');
      const r = json.result || {};
      // 后端业务失败（如 mesh/send 非法 npub）放在 result.isError 里，不是顶层 error。
      // 文本已在后端说明真实情况（含"已入离线队列"），原样透出最准确。
      if (r.isError) {
        const parts = Array.isArray(r.content) ? r.content : [];
        error = new Error(parts.map((c) => c && c.text).filter(Boolean).join(' ') || t('toast.send_failed'));
        online = true; // 后端可达，只是本次业务失败
      } else {
        result = r;
        online = true;
      }
    } catch (e) {
      error = e;
      online = false;
    }
    if (error && failFast) throw error;
    return result;
  }

  function setStatus(text, kind) {
    $('status-text').textContent = text;
    const dot = $('status-dot');
    dot.className = 'statusbar__dot' + (kind ? ' statusbar__dot--' + kind : '');
  }

  function refreshStatus() {
    if (!online) {
      setStatus(t('status.offline'), 'offline');
      $('channel-badge').hidden = true;
      return;
    }
    const backend = status && status.npub ? 'Mesh' : 'RPC';
    setStatus(t('status.online', backend), 'online');
    if (lastReport && lastReport.channel) {
      const badge = $('channel-badge');
      badge.hidden = false;
      badge.textContent = t('channel.' + lastReport.channel);
      badge.className = 'badge badge--' + (lastReport.channel === 'p2p' ? 'p2p' : 'nostr');
    }
  }

  function shortKey(s) {
    if (!s) return '—';
    return s.length > 18 ? s.slice(0, 10) + '…' + s.slice(-6) : s;
  }

  function esc(s) {
    const d = document.createElement('div');
    d.textContent = s == null ? '' : String(s);
    return d.innerHTML;
  }

  function renderIdentity() {
    if (!identity) return;
    $('identity-card').innerHTML =
      '<span class="identity-card__label">' + esc(t('about.npub')) + '</span>' +
      '<code class="identity-card__key">' + esc(shortKey(identity.npub)) + '</code>' +
      '<span class="identity-card__relays">' + (identity.relays || []).length + ' relay</span>';
    $('about-npub').textContent = identity.npub || '—';
    $('about-backend').textContent = endpoint;
  }

  let convSignature = null;
  function renderConversations() {
    // 轮询每 5s 触发；列表没变就不碰 DOM，更不要弹 toast 覆盖发送回执。
    const sig = I18n.lang + '|' + convs.map((c) =>
      [c.peer, c.last_ts, c.count, c.last_preview].join('|')).join(';');
    if (sig === convSignature) return;
    convSignature = sig;
    const list = $('conv-list');
    if (!convs.length) {
      list.innerHTML = '<p class="empty">' + esc(t('empty.conversations')) + '</p>';
      return;
    }
    list.innerHTML = convs.map((c) => {
      const peer = c.peer;
      const label = shortKey(peer);
      const time = new Date(c.last_ts).toLocaleString();
      return '<button class="conv" data-peer="' + esc(peer) + '" role="listitem">' +
        '<span class="conv__avatar">' + esc(label.slice(0, 2)) + '</span>' +
        '<span class="conv__main"><strong>' + esc(label) + '</strong>' +
        '<span class="conv__preview">' + esc(c.last_preview || '') + '</span></span>' +
        '<span class="conv__meta"><span class="conv__count">' + c.count + '</span>' +
        '<span class="conv__time">' + esc(time) + '</span></span></button>';
    }).join('');
    list.querySelectorAll('.conv').forEach((btn) => {
      btn.addEventListener('click', () => openThread(btn.dataset.peer));
    });
  }

  async function openThread(peer) {
    activePeer = peer;
    $('pane-list').hidden = true;
    $('pane-thread').hidden = false;
    $('thread-peer').textContent = shortKey(peer);
    $('thread-peer-sub').textContent = peerAddr[peer] ? t('channel.p2p') : t('channel.nostr');
    await renderMessages(true);
  }

  function closeThread() {
    activePeer = null;
    $('pane-thread').hidden = true;
    $('pane-list').hidden = false;
  }

  async function renderMessages(forceScroll) {
    const box = $('messages');
    // 轮询刷新时若用户正在往上翻，不要把他拽回底部；距离底部一屏内才自动跟随。
    const nearBottom = forceScroll === true || box.scrollHeight - box.scrollTop - box.clientHeight < 60;
    const result = await rpc('mesh/messages', { peer: activePeer });
    const msgs = (result && result.messages) || [];
    if (!msgs.length) {
      box.innerHTML = '<p class="empty">' + esc(t('empty.messages')) + '</p>';
      return;
    }
    const myHex = identity && identity.public_hex;
    box.innerHTML = msgs.map((m) => {
      const mine = m.from === myHex;
      const who = mine ? t('msg.you') : t('msg.peer');
      const time = new Date(m.ts).toLocaleTimeString();
      const ch = m.channel === 'p2p' ? t('channel.p2p') : t('channel.nostr');
      return '<div class="msg ' + (mine ? 'msg--mine' : 'msg--theirs') + '">' +
        '<div class="msg__meta">' + esc(who) + ' · ' + esc(ch) + ' · ' + esc(time) + '</div>' +
        '<div class="msg__bubble">' + esc(m.body) + '</div></div>';
    }).join('');
    if (nearBottom) box.scrollTop = box.scrollHeight;
  }

  async function sendMessage(text, input) {
    let result;
    try {
      result = await rpc('mesh/send', {
        to: activePeer,
        text,
        peer_addr: peerAddr[activePeer] || undefined,
      }, true);
    } catch (e) {
      // 失败：草稿写回，绝不谎报"已发送/已入队"；如实显示后端错误文本。
      if (input) input.value = text;
      toast(e.message || t('toast.send_failed'), 'error');
      await renderMessages();
      refreshStatus();
      return;
    }
    if (result.report) {
      lastReport = result.report;
      toast(t('toast.sent', t('channel.' + result.report.channel)));
    } else {
      // 后端 Ok 必带 report；无 report 属异常，按失败处理并保留草稿。
      if (input) input.value = text;
      toast(t('toast.send_failed'), 'warn');
    }
    await renderMessages(true);
    refreshStatus();
  }

  async function renderRelays() {
    const box = $('relay-list');
    const urls = (identity && identity.relays) || [];
    if (!urls.length) {
      box.innerHTML = '<p class="empty">' + esc(t('relays.empty')) + '</p>';
      return;
    }
    box.innerHTML = urls.map((u) =>
      '<div class="relay"><span class="relay__dot"></span><code>' + esc(u) + '</code></div>'
    ).join('');
  }

  let toastTimer;
  function toast(msg, kind) {
    const el = $('toast');
    el.textContent = msg;
    el.className = 'toast' + (kind ? ' toast--' + kind : '');
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, 2600);
  }

  function applyTheme(theme) {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem('px-mesh-theme', theme);
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) meta.content = theme === 'dark' ? '#0B0616' : '#F6F3FC';
  }

  function switchView(name) {
    document.querySelectorAll('.tab').forEach((b) => b.classList.toggle('is-active', b.dataset.view === name));
    $('view-chat').hidden = name !== 'chat';
    $('view-relays').hidden = name !== 'relays';
    $('view-about').hidden = name !== 'about';
    if (name === 'relays') renderRelays();
  }

  function openSheet() {
    $('sheet').hidden = false;
    $('new-peer').focus();
  }
  function closeSheet() { $('sheet').hidden = true; }

  async function refresh() {
    status = await rpc('system/status');
    identity = await rpc('mesh/identity');
    const convResult = await rpc('mesh/messages', {});
    // 从消息聚合会话（后端 conversations 也可用，但 messages 已经够）。
    const msgs = (convResult && convResult.messages) || [];
    const map = new Map();
    for (const m of msgs) {
      const peer = m.from === (identity && identity.public_hex) ? m.to : m.from;
      const cur = map.get(peer) || { peer, last_ts: 0, count: 0, last_preview: '' };
      cur.count += 1;
      if (m.ts >= cur.last_ts) {
        cur.last_ts = m.ts;
        cur.last_preview = m.body;
      }
      map.set(peer, cur);
    }
    convs = Array.from(map.values()).sort((a, b) => b.last_ts - a.last_ts);
    renderIdentity();
    renderConversations();
    refreshStatus();
    if (activePeer) await renderMessages();
  }

  function bind() {
    $('lang-btn').addEventListener('click', () => { I18n.toggle(); globalApply(); });
    $('theme-btn').addEventListener('click', () => {
      applyTheme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
    });
    $('settings-btn').addEventListener('click', () => {
      const api = prompt('后端地址（同源 http(s)://host:port 或 /mcp）', apiBase);
      if (!api) return;
      const safe = sanitizeApiBase(api);
      if (safe === '/mcp' && new URL(api, location.href).origin !== location.origin) {
        toast('仅允许同源后端地址（跨源会被拒绝）', 'warn');
        return;
      }
      apiBase = safe; localStorage.setItem('px-mesh-api', apiBase); location.reload();
    });
    $('new-btn').addEventListener('click', openSheet);
    $('back-btn').addEventListener('click', closeThread);
    document.querySelectorAll('[data-close-sheet]').forEach((el) => el.addEventListener('click', closeSheet));
    $('new-start').addEventListener('click', () => {
      const peer = $('new-peer').value.trim();
      if (!peer) { toast(t('new.need_peer'), 'warn'); return; }
      const addr = $('new-addr').value.trim();
      // 会话键直接用用户输入的 npub/hex；发送时后端负责解析。
      activePeer = peer;
      if (addr) peerAddr[peer] = addr;
      closeSheet();
      openThread(peer);
    });
    $('composer').addEventListener('submit', (e) => {
      e.preventDefault();
      const input = $('msg-input');
      const text = input.value.trim();
      if (!text || !activePeer) return;
      input.value = '';
      sendMessage(text, input);
    });
    $('relay-form').addEventListener('submit', async (e) => {
      e.preventDefault();
      const url = $('relay-input').value.trim();
      if (!/^wss?:\/\//.test(url)) { toast(t('relays.bad'), 'warn'); return; }
      await rpc('mesh/add_relay', { url });
      $('relay-input').value = '';
      identity = await rpc('mesh/identity');
      renderRelays();
      toast(t('relays.added'));
    });
    $('flush-btn').addEventListener('click', async () => {
      const result = await rpc('mesh/flush', {});
      if (result && result.sent != null) {
        toast(t('relays.flushed', result.sent));
        refresh();
      }
    });
    document.querySelectorAll('.tab').forEach((b) => b.addEventListener('click', () => switchView(b.dataset.view)));
    // 轮询刷新（移动端低频，省电）。
    setInterval(() => { if (!document.hidden) refresh(); }, 5000);
    if ('serviceWorker' in navigator) {
      navigator.serviceWorker.register('./sw.js').catch(() => {});
    }
  }

  function globalApply() {
    I18n.apply();
    renderConversations();
    renderRelays();
    refreshStatus();
  }

  // 启动（URL 参数 ?theme=light&lang=en 可覆盖本地偏好，便于分享链接）
  const params = new URLSearchParams(location.search);
  const themeParam = params.get('theme');
  if (themeParam === 'light' || themeParam === 'dark') {
    applyTheme(themeParam);
  } else {
    applyTheme(localStorage.getItem('px-mesh-theme') || 'dark');
  }
  const langParam = params.get('lang');
  if (langParam === 'en' || langParam === 'zh') I18n.set(langParam);
  I18n.apply();
  bind();
  refresh();
})();
