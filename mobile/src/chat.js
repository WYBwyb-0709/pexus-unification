// Pexus Mesh 移动端：RPC 桥接 + 会话/消息渲染 + 发送 + relay 管理 + 主题/语言 + PWA。
(function () {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const I18n = window.PxMeshI18n;
  const t = (k, ...a) => I18n.t(k, ...a);

  // 后端地址：URL ?api= 优先，其次 localStorage，默认同源 /mcp。
  let apiBase = new URLSearchParams(location.search).get('api')
    || localStorage.getItem('px-mesh-api') || '/mcp';
  if (apiBase !== '/mcp') localStorage.setItem('px-mesh-api', apiBase);
  const endpoint = apiBase === '/mcp' ? '/mcp' : apiBase.replace(/\/$/, '') + '/mcp';

  let seq = 0;
  let online = false;
  let identity = null;
  let status = null;
  let convs = [];
  let activePeer = null;
  let peerAddr = {}; // peer hex -> p2p addr
  let lastReport = null;

  async function rpc(method, params) {
    const id = ++seq;
    try {
      const res = await fetch(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id, method, params: params || {} }),
      });
      if (!res.ok) throw new Error('HTTP ' + res.status);
      const json = await res.json();
      if (json.error) throw new Error(json.error.message || 'rpc error');
      online = true;
      return json.result || {};
    } catch (e) {
      online = false;
      return null;
    }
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

  function renderConversations() {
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
    toast(t('toast.loaded', convs.length));
  }

  async function openThread(peer) {
    activePeer = peer;
    $('pane-list').hidden = true;
    $('pane-thread').hidden = false;
    $('thread-peer').textContent = shortKey(peer);
    $('thread-peer-sub').textContent = peerAddr[peer] ? t('channel.p2p') : t('channel.nostr');
    await renderMessages();
  }

  function closeThread() {
    activePeer = null;
    $('pane-thread').hidden = true;
    $('pane-list').hidden = false;
  }

  async function renderMessages() {
    const box = $('messages');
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
    box.scrollTop = box.scrollHeight;
  }

  async function sendMessage(text) {
    const result = await rpc('mesh/send', {
      to: activePeer,
      text,
      peer_addr: peerAddr[activePeer] || undefined,
    });
    if (result && result.report) {
      lastReport = result.report;
      toast(t('toast.sent', t('channel.' + result.report.channel)));
    } else {
      toast(t('toast.queued'), 'warn');
    }
    await renderMessages();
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
  }

  function bind() {
    $('lang-btn').addEventListener('click', () => { I18n.toggle(); globalApply(); });
    $('theme-btn').addEventListener('click', () => {
      applyTheme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
    });
    $('settings-btn').addEventListener('click', () => {
      const api = prompt('后端地址（http://host:port 或 /mcp）', apiBase);
      if (api) { apiBase = api; localStorage.setItem('px-mesh-api', api); location.reload(); }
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
      sendMessage(text);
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
