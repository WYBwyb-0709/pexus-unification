// 移动端双语字典与主题偏好。所有可见文案走 t(key)，持久化语言与主题。
(function (global) {
  'use strict';

  const DICT = {
    zh: {
      'app.title': 'Pexus Mesh · 加密消息',
      'app.name': 'Pexus Mesh',
      'status.offline': '离线 · 本地预览',
      'status.online': '已连接 · {0}',
      'status.error': '连接异常',
      'channel.p2p': 'P2P 直连',
      'channel.nostr': 'Nostr 中继',
      'chat.conversations': '会话',
      'chat.placeholder': '输入消息…',
      'action.new': '新建',
      'action.add': '添加',
      'action.cancel': '取消',
      'action.start': '开始',
      'tab.chat': '消息',
      'tab.relays': '中继',
      'tab.about': '关于',
      'relays.title': 'Nostr 中继',
      'relays.hint': 'P2P 不可达时，消息经这些中继转发（仅传输密文）。',
      'relays.input': 'wss://relay.example.com',
      'relays.empty': '尚未配置中继，消息仅走 P2P。',
      'relays.added': '已添加中继',
      'relays.bad': '中继地址须以 ws:// 或 wss:// 开头',
      'relays.flush': '重试离线队列',
      'relays.flushed': '已补发 {0} 条离线消息',
      'new.title': '开始对话',
      'new.peer': '对方 npub / 公钥',
      'new.addr': 'P2P 地址（可选）',
      'new.hint': '留空则直接经 Nostr 中继发送。',
      'new.need_peer': '请填写对方 npub 或公钥',
      'about.desc': '端到端加密的移动端消息：优先 P2P 直连，失败自动经 Nostr 中继备用。身份与 Nostr 生态互通。',
      'about.backend': '后端',
      'about.npub': '身份',
      'about.version': '版本',
      'empty.conversations': '还没有会话，点「新建」开始。',
      'empty.messages': '暂无消息，发送第一条吧。',
      'msg.pending': '离线队列',
      'msg.you': '我',
      'msg.peer': '对方',
      'toast.sent': '已发送（{0}）',
      'toast.queued': '两条通道均不可达，消息已入离线队列',
      'toast.send_failed': '发送失败，请重试',
      'toast.loaded': '已加载 {0} 条会话',
    },
    en: {
      'app.title': 'Pexus Mesh · Encrypted Messages',
      'app.name': 'Pexus Mesh',
      'status.offline': 'Offline · local preview',
      'status.online': 'Connected · {0}',
      'status.error': 'Connection error',
      'channel.p2p': 'P2P direct',
      'channel.nostr': 'Nostr relay',
      'chat.conversations': 'Conversations',
      'chat.placeholder': 'Type a message…',
      'action.new': 'New',
      'action.add': 'Add',
      'action.cancel': 'Cancel',
      'action.start': 'Start',
      'tab.chat': 'Chats',
      'tab.relays': 'Relays',
      'tab.about': 'About',
      'relays.title': 'Nostr Relays',
      'relays.hint': 'When P2P is unreachable, messages are relayed here (ciphertext only).',
      'relays.input': 'wss://relay.example.com',
      'relays.empty': 'No relays configured. Messages use P2P only.',
      'relays.added': 'Relay added',
      'relays.bad': 'Relay must start with ws:// or wss://',
      'relays.flush': 'Retry offline queue',
      'relays.flushed': 'Flushed {0} offline messages',
      'new.title': 'Start a chat',
      'new.peer': 'Peer npub / public key',
      'new.addr': 'P2P address (optional)',
      'new.hint': 'Leave blank to send via Nostr relay only.',
      'new.need_peer': 'Enter a peer npub or public key',
      'about.desc': 'End-to-end encrypted mobile messaging: P2P direct first, automatic Nostr relay fallback. Identity interoperates with the Nostr ecosystem.',
      'about.backend': 'Backend',
      'about.npub': 'Identity',
      'about.version': 'Version',
      'empty.conversations': 'No conversations. Tap New to start.',
      'empty.messages': 'No messages yet. Say hello.',
      'msg.pending': 'Offline queue',
      'msg.you': 'You',
      'msg.peer': 'Peer',
      'toast.sent': 'Sent via {0}',
      'toast.queued': 'Both channels unreachable, message queued offline',
      'toast.send_failed': 'Send failed, please retry',
      'toast.loaded': 'Loaded {0} conversations',
    },
  };

  const I18n = {
    lang: localStorage.getItem('px-mesh-lang') || (navigator.language.startsWith('zh') ? 'zh' : 'en'),
    t(key, ...args) {
      let s = (DICT[this.lang] && DICT[this.lang][key]) || DICT.en[key] || key;
      args.forEach((a, i) => { s = s.replaceAll(`{${i}}`, String(a)); });
      return s;
    },
    set(lang) {
      this.lang = lang === 'zh' ? 'zh' : 'en';
      localStorage.setItem('px-mesh-lang', this.lang);
      this.apply();
    },
    toggle() { this.set(this.lang === 'zh' ? 'en' : 'zh'); },
    apply() {
      document.documentElement.lang = this.lang === 'zh' ? 'zh-CN' : 'en';
      document.querySelectorAll('[data-i18n]').forEach((el) => { el.textContent = this.t(el.dataset.i18n); });
      document.querySelectorAll('[data-i18n-ph]').forEach((el) => { el.placeholder = this.t(el.dataset.i18nPh); });
      document.title = this.t('app.title');
    },
  };

  global.PxMeshI18n = I18n;
})(window);
