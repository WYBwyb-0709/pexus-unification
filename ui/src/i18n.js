// 双语字典：所有可见文案走 t(key)，动态 toast/错误也必须走这里。
(function (global) {
  'use strict';

  const DICT = {
    zh: {
      'app.title': 'Pexus Unification · 本地 Agent 运行时',
      'app.brand.sub': '统一运行时 · R1',
      'nav.mode.label': '运行模式',
      'nav.mode.standard': '标准',
      'nav.mode.ptc': 'PTC',
      'nav.mode.creative': '创造',
      'nav.mode.benchmark': '基准',
      'nav.lang.label': '语言',
      'nav.theme.label': '主题',
      'nav.theme.dark': '深色',
      'nav.theme.light': '浅色',
      'status.ready': '就绪',
      'status.loading': '加载中…',
      'status.error': '错误',
      'status.offline': '后端离线 · 本地预览',
      'status.calling': '调用中…',
      'status.called': '调用完成',
      'status.mode': '模式：{0}',
      'status.selected': '已选择 {0}',
      'status.halted': '已急停',
      'status.spawned': '子 Agent 已派生',
      'status.synced': '同步完成',
      'status.lang': '已切换为中文',
      'status.theme': '已切换主题',
      'action.refresh': '刷新',
      'action.call': '调用工具',
      'action.halt': '急停',
      'action.spawn': '派生',
      'action.sync': '同步',
      'action.skip': '跳到主内容',
      'panel.tools': '可见工具集',
      'panel.console': '调用控制台',
      'panel.ledger': '因果账本',
      'panel.subagents': '子 Agent',
      'panel.unifychat': 'UnifyChat',
      'field.session': '会话',
      'field.tool': '工具名',
      'field.args': '参数 JSON',
      'field.search': '搜索工具',
      'field.search.ph': '搜索工具（PTC: tool.search）',
      'field.task': '任务描述',
      'field.task.ph': '例如：分析因果账本最近 20 条事件',
      'field.source': '来源',
      'field.state': '状态',
      'field.count': '数量',
      'field.empty': '暂无数据',
      'field.loading': '加载中…',
      'field.error': '加载失败',
      'field.conversations': '会话',
      'field.messages': '消息',
      'field.sources': '来源',
      'tag.read': '只读',
      'tag.write': '写入',
      'tag.core': '核心',
      'confirm.tool.title': '确认执行工具调用',
      'confirm.tool.body': '工具 {0} 具有副作用（{1}）。\n参数：{2}\n\n确认执行？',
      'confirm.mode.body': '切换到 {0} 模式将扩大工具权限，确认继续？',
      'confirm.cancelled': '已取消调用',
      'status.mode.failed': '模式切换未获确认，已保持不变',
      'state.subagent.spawning': '派生中',
      'state.subagent.running': '运行中',
      'state.subagent.completed': '已完成',
      'state.subagent.cancelled': '已取消',
      'state.subagent.failed': '失败',
      'source.dsh': 'DSH',
      'source.workbuddy': 'WorkBuddy',
      'source.codebuddy': 'CodeBuddy',
      'source.trae': 'Trae',
      'source.opencode': 'OpenCode',
      'source.cloud': '云端',
      'hint.ptc': 'PTC 模式：初始仅元工具可见，使用 tool.search → tool.enable 渐进展开。',
      'hint.footer': '深紫等离子语义系统 · 模式即色彩 · 所有动效支持 prefers-reduced-motion',
      'panel.credentials': '模型凭证',
      'hint.credentials': '在终端用 pexus auth setup <provider> --stdin 一条命令配置；状态只显示来源与脱敏指纹，不含明文。',
      'credential.source.keyring': '钥匙串',
      'credential.source.environment': '环境变量',
      'credential.source.missing': '未配置',
      'empty.tools': '没有可见工具，试试切换模式或搜索。',
      'empty.events': '还没有事件，调用一次工具吧。',
      'ledger.corr': '链路',
      'ledger.cause': '因果',
      'ledger.filter_hint': '点击事件的链路编号可按因果链过滤',
      'ledger.clear_filter': '清除过滤',
      'empty.subagents': '还没有子 Agent，输入任务并派生。',
      'empty.unifychat': '还没有导入会话，可先同步一个来源。',
      'empty.credentials': '没有内置 provider 凭证状态（后端离线或使用 Mock 后端）。',
      'shortcut.help': '快捷键：⌘/Ctrl+K 搜索 · ⌘/Ctrl+R 刷新 · ⌘/Ctrl+. 急停 · Esc 关闭提示',
      'error.args': '参数 JSON 非法',
      'error.backend': '后端不可用，显示本地预览数据',
      'toast.welcome': '按 ⌘/Ctrl+K 搜索工具',
      'status.template': '已为 {0} 填入参数模板，可直接修改后调用',
      'status.call.error': '调用失败：{0}',
    },
    en: {
      'app.title': 'Pexus Unification · Local Agent Runtime',
      'app.brand.sub': 'Unification · R1',
      'nav.mode.label': 'Runtime mode',
      'nav.mode.standard': 'Standard',
      'nav.mode.ptc': 'PTC',
      'nav.mode.creative': 'Creative',
      'nav.mode.benchmark': 'Benchmark',
      'nav.lang.label': 'Language',
      'nav.theme.label': 'Theme',
      'nav.theme.dark': 'Dark',
      'nav.theme.light': 'Light',
      'status.ready': 'Ready',
      'status.loading': 'Loading…',
      'status.error': 'Error',
      'status.offline': 'Backend offline · local preview',
      'status.calling': 'Calling…',
      'status.called': 'Call complete',
      'status.mode': 'Mode: {0}',
      'status.selected': 'Selected {0}',
      'status.halted': 'Halted',
      'status.spawned': 'Subagent spawned',
      'status.synced': 'Sync complete',
      'status.lang': 'Switched to English',
      'status.theme': 'Theme switched',
      'action.refresh': 'Refresh',
      'action.call': 'Call tool',
      'action.halt': 'Halt',
      'action.spawn': 'Spawn',
      'action.sync': 'Sync',
      'action.skip': 'Skip to main content',
      'panel.tools': 'Visible Tools',
      'panel.console': 'Call Console',
      'panel.ledger': 'Causal Ledger',
      'panel.subagents': 'Subagents',
      'panel.unifychat': 'UnifyChat',
      'field.session': 'Session',
      'field.tool': 'Tool name',
      'field.args': 'Arguments JSON',
      'field.search': 'Search tools',
      'field.search.ph': 'Search tools (PTC: tool.search)',
      'field.task': 'Task',
      'field.task.ph': 'e.g. Analyze the last 20 causal ledger events',
      'field.source': 'Source',
      'field.state': 'State',
      'field.count': 'Count',
      'field.empty': 'No data',
      'field.loading': 'Loading…',
      'field.error': 'Load failed',
      'field.conversations': 'Conversations',
      'field.messages': 'Messages',
      'field.sources': 'Sources',
      'tag.read': 'Read',
      'tag.write': 'Write',
      'tag.core': 'Core',
      'confirm.tool.title': 'Confirm tool call',
      'confirm.tool.body': 'Tool {0} has side effects ({1}).\nArguments: {2}\n\nProceed?',
      'confirm.mode.body': 'Switching to {0} mode expands tool permissions. Continue?',
      'confirm.cancelled': 'Call cancelled',
      'status.mode.failed': 'Mode switch not confirmed; kept previous mode',
      'state.subagent.spawning': 'Spawning',
      'state.subagent.running': 'Running',
      'state.subagent.completed': 'Completed',
      'state.subagent.cancelled': 'Cancelled',
      'state.subagent.failed': 'Failed',
      'source.dsh': 'DSH',
      'source.workbuddy': 'WorkBuddy',
      'source.codebuddy': 'CodeBuddy',
      'source.trae': 'Trae',
      'source.opencode': 'OpenCode',
      'source.cloud': 'Cloud',
      'hint.ptc': 'PTC mode: only meta tools are visible. Use tool.search → tool.enable to expand gradually.',
      'hint.footer': 'Plasma semantics · mode drives accent · all motion respects prefers-reduced-motion',
      'panel.credentials': 'Model credentials',
      'hint.credentials': 'Run pexus auth setup <provider> --stdin in a terminal to configure in one step; status shows only source and a redacted fingerprint, never plaintext.',
      'credential.source.keyring': 'keyring',
      'credential.source.environment': 'environment',
      'credential.source.missing': 'not set',
      'empty.tools': 'No visible tools. Try switching mode or searching.',
      'empty.events': 'No events yet. Call a tool to get started.',
      'ledger.corr': 'trace',
      'ledger.cause': 'cause',
      'ledger.filter_hint': 'Click an event trace ID to filter by causal chain',
      'ledger.clear_filter': 'Clear filter',
      'empty.subagents': 'No subagents yet. Enter a task and spawn.',
      'empty.unifychat': 'No imported conversations. Sync a source first.',
      'empty.credentials': 'No built-in provider credentials (backend offline or mock backend).',
      'shortcut.help': 'Shortcuts: ⌘/Ctrl+K search · ⌘/Ctrl+R refresh · ⌘/Ctrl+. halt · Esc dismiss',
      'error.args': 'Invalid arguments JSON',
      'error.backend': 'Backend unavailable, showing local preview',
      'toast.welcome': 'Press ⌘/Ctrl+K to search tools',
      'status.template': 'Filled an argument template for {0} — edit and call',
      'status.call.error': 'Call failed: {0}',
    },
  };

  const I18n = {
    lang: 'zh',
    listeners: [],

    init() {
      const saved = localStorage.getItem('pexus.lang');
      const detected = (navigator.language || '').toLowerCase().startsWith('zh') ? 'zh' : 'en';
      this.lang = saved === 'zh' || saved === 'en' ? saved : detected;
      this.apply();
      return this;
    },

    t(key, ...args) {
      const table = DICT[this.lang] || DICT.zh;
      let text = table[key] || DICT.zh[key] || key;
      args.forEach((arg, i) => { text = text.replace(`{${i}}`, String(arg)); });
      return text;
    },

    onChange(fn) { this.listeners.push(fn); },

    setLang(lang) {
      if (lang !== 'zh' && lang !== 'en') return;
      this.lang = lang;
      localStorage.setItem('pexus.lang', lang);
      this.apply();
      this.listeners.forEach((fn) => fn(lang));
    },

    toggle() { this.setLang(this.lang === 'zh' ? 'en' : 'zh'); },

    apply() {
      document.documentElement.lang = this.lang === 'zh' ? 'zh-CN' : 'en';
      document.querySelectorAll('[data-i18n]').forEach((el) => {
        el.textContent = this.t(el.dataset.i18n);
      });
      document.querySelectorAll('[data-i18n-ph]').forEach((el) => {
        el.placeholder = this.t(el.dataset.i18nPh);
      });
      document.querySelectorAll('[data-i18n-aria]').forEach((el) => {
        el.setAttribute('aria-label', this.t(el.dataset.i18nAria));
      });
      document.title = this.t('app.title');
    },
  };

  global.PexusI18n = I18n;
})(window);
