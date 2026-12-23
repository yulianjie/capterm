/* CapTerm Bot 协作工作台 · 交互原型
 * 场景与 URL 参数见 bot.html 顶部注释；设计说明见 ../bot.md（第 7–9 节是尺寸、调整大小与折叠规则）。
 * 只依赖 bot-data.js 和两份图标表，不用框架：状态集中在 S，改状态后重画受影响的区域。 */
(function () {
  'use strict';

  const D = window.BOT_DATA;
  const files = window.REPLY_FILES;
  const P = new URLSearchParams(location.search);
  const root = document.documentElement;
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));
  const STATIC = P.has('static');
  if (STATIC) root.setAttribute('data-static', '');
  let SCENE = ['group', 'task', 'dm', 'done', 'new'].includes(P.get('scene')) ? P.get('scene') : 'group';
  const LIVE = SCENE === 'group' || SCENE === 'task' || SCENE === 'new';
  const review = P.get('review');
  const interrupted = SCENE === 'done' && review === 'interrupted';
  const approvalReview = SCENE === 'group' && review === 'approval';
  const decisionReview = SCENE === 'done' && review === 'decision';

  /* ============ 小工具 ============ */
  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  const ic = (n, c) => `<svg class="i${c ? ' ' + c : ''}" aria-hidden="true"><use href="#i-${n}"/></svg>`;
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const preview = (text) => `data-text-preview="${esc(text)}"`;

  /* ============ 场景数据 ============ */
  const bots = JSON.parse(JSON.stringify(D.bots));
  const convs = D.conversations.map((c) => Object.assign({}, c));
  const featuredConversation = convs[0];
  const projects = [
    { id: 'default', name: '默认项目' },
    { id: 'capterm', name: 'CapTerm', environment: '本机', directory: 'C:\\Projects\\CapTerm' },
    { id: 'shop-api', name: 'shop-api', environment: 'WSL · Ubuntu', directory: '/home/dev/projects/shop-api',
      mappings: { 'SSH · db-staging': '/opt/shop-api' } }
  ];
  const projectEnvironments = ['本机', 'WSL · Ubuntu', 'SSH · db-staging', 'SSH · npu-01'];
  const directoryModes = { project: '项目根目录', subdir: '项目子目录', coordinate: '仅协调（助手目录）' };
  const accessModes = { default: 'CLI 默认', bypass: 'Bypass', readOnly: 'Codex 文件只读沙箱' };
  const emptyRoom = { title: '', members: [], created: true };
  const catalogProject = P.get('project');
  for (const c of convs) {
    c.project = 'default';
    c.archived = c.id === 'c4';
    if (c.id !== 'c1') Object.assign(c, { created: true, messages: [] });
  }
  convs.find((c) => c.id === 'c4').transcript = [
    { author: 'me', body: '把本周发布记录和待跟进事项整理到周报。', time: '16:38' },
    { author: 'docs', body: '周报已写入 weekly/2026-48.md。已补充发布链接、验证结果和待跟进事项。', time: '16:42' },
    { author: 'coord', body: '周报已整理完成，可以在下次发布评审前复核待跟进事项。', time: '16:43' }
  ];
  for (const [id, projectId, title, members, preview, archived = false] of [
    ['c5', 'capterm', 'Bot 工作台回归', ['verify', 'docs'], '验证助手：检查深浅主题的布局'],
    ['c6', 'capterm', '发布说明', ['docs'], '文档助手：整理本次变更'],
    ['c7', 'shop-api', '订单接口追踪', ['deploy', 'db'], '数据库助手：核对慢查询记录'],
    ['c8', 'shop-api', '预发布检查', ['verify'], '验证助手：完成冒烟测试'],
    ['c9', 'shop-api', '回滚演练记录', ['deploy'], '部署助手：验证了回滚步骤', true]
  ]) {
    const p = projects.find((candidate) => candidate.id === projectId);
    convs.push({ id, project: projectId, title, members, preview, archived, environment: p.environment,
      directory: p.directory, created: true, messages: [], status: 'done', time: '昨天' });
  }
  const project = (id = S.project) => projects.find((p) => p.id === id);
  const room = () => convs.find((c) => c.id === S.room) || emptyRoom;
  const projectRooms = (id = S.project) => convs
    .filter((c) => c.project === id && c.archived === S.archivedProjects.has(id))
    .sort((a, b) => Number(Boolean(b.pinned)) - Number(Boolean(a.pinned)));
  const projectWaits = () => S.project === 'default' && !room().archived ? waits : [];
  const defaultProject = projects.some((p) => p.id === catalogProject) ? catalogProject : 'default';
  const inProject = (b, id = S.project) => !b.projectId || b.projectId === id;
  const availableBots = (id = S.project) => Object.values(bots).filter((b) => inProject(b, id))
    .sort((a, b) => Number(!!b.coordinator) - Number(!!a.coordinator) || Number(!!b.pinned) - Number(!!a.pinned));
  const membersOf = (c) => c.members.filter((id) => inProject(bots[id], c.project));
  if (P.get('menu') === 'assistant' || P.get('dialog') === 'edit-assistant') {
    const sample = bots[P.get('assistant') || 'opsdev'];
    if (sample) sample.projectId = defaultProject;
  }
  let tasks = D.tasks.map((t) => Object.assign({}, t));
  let waits = [];

  if (LIVE) {
    waits = [{ task: 21, bot: 'db', text: '确认迁移方式', where: '发布 shop-api v0.2.2', since: '22 秒' }];
    if (approvalReview) {
      tasks = tasks.map((t) => [21, 23, 24].includes(t.id) ? t : { ...t, ...D.doneTasks[t.id], activity: '', dep: '' });
      waits[0].text = '确认迁移窗口、写入队列和分批回填的检查点';
      featuredConversation.title = '发布 shop-api v0.2.2 · 迁移与分批回填验收';
      waits[0].where = featuredConversation.title;
      bots.db.dir = '/opt/shop/migrations/staging/validation/batched-backfill/release-v0.2.2/checkpoints';
    }
  } else {
    // 第 3 轮已于 09:29:08 结束
    tasks = tasks.map((t) => Object.assign({}, t, D.doneTasks[t.id], { activity: '', dep: '' }));
    for (const b of Object.values(bots)) {
      if (!b.coordinator && b.state !== 'offline') { b.state = 'idle'; b.stateText = '待命 · ' + b.where; }
    }
    Object.assign(featuredConversation, { status: 'done', time: '09:29', preview: '主助手：v0.2.2 已部署到 staging，冒烟测试 24 项通过' });
    if (decisionReview) Object.assign(featuredConversation, { status: 'interrupted', preview: '主助手决策已暂停 · 6 项任务完成' });
    if (interrupted) {
      Object.assign(featuredConversation, {
        title: '发布 shop-api v0.2.2 · 核对远端进程与复测记录',
        status: 'failed',
        preview: '主助手：冒烟测试已通过，安全扫描因 SSH 中断需要确认',
        archived: P.has('archive')
      });
      bots.verify.name = '负责发布验证与复核异常日志的远程执行助手';
      Object.assign(tasks.find((t) => t.id === 26), {
        title: '完成镜像扫描，核对远端进程、任务锁和已经落盘的扫描结果',
        status: 'interrupted',
        report: '助手报告：正在扫描镜像',
        detail: 'SSH 通道已关闭，远端进程的退出状态未知。请核对任务锁和远端进程状态，确认可以从哪个检查点继续扫描。'
      });
    }
    if (SCENE === 'dm') {
      Object.assign(bots.opsdev, { state: 'waiting', stateText: '等待你 · 技能加载失败' });
      waits = [{ task: 30, bot: 'opsdev', text: '技能加载失败', where: '私聊', since: '刚刚' }];
    }
  }

  // 私聊页：ops-dev 在所有会话里的任务
  const dmTasks = [
    { id: 30, title: '为 add_custom 补 bf16 支持', owner: 'opsdev', caller: 'me', status: 'waiting', start: '10:05:20', elapsed: '00:20', conv: '私聊',
      report: '助手报告：受阻 · 技能 ops-registry-invoke-workflow 加载失败' },
    { id: 29, title: '你会干什么', owner: 'opsdev', caller: 'me', status: 'done', start: '10:02:09', elapsed: '0:18', conv: '私聊', report: '助手报告：已完成 · 按 agent.md 回答' },
    { id: 12, title: 'bf16 精度比对', owner: 'opsdev', caller: 'coord', status: 'done', elapsed: '6:02', conv: '算子 bf16 支持', report: '助手报告：已完成 · 36 组全部通过' },
    { id: 9, title: 'add_custom tiling 设计', owner: 'opsdev', caller: 'coord', status: 'done', elapsed: '11:40', conv: '算子 bf16 支持', report: '助手报告：已完成 · 设计写入 docs/tiling.md' }
  ];
  [...tasks, ...dmTasks, ...D.earlierTasks].forEach((task) => {
    if (task.status !== 'queued') {
      const bot = bots[task.owner];
      task.location = fullTaskLocation(bot);
      task.cliDir = bot.kind === 'local' ? `D:\\Bots\\${bot.id}` : `/home/dev/bots/${bot.id}`;
      task.locationShort = compactTaskLocation(bot);
    }
  });
  const listTasks = () => (SCENE === 'dm' ? dmTasks : tasks);
  const T = (id) => listTasks().find((t) => t.id === id) || tasks.find((t) => t.id === id) || D.earlierTasks.find((t) => t.id === id);

  const ST = {
    queued: ['circle', '待执行'], running: ['loader-circle', '运行中'], waiting: ['circle-pause', '等待你'],
    done: ['circle-check', '已完成'], failed: ['circle-x', '失败'], cancelled: ['circle-slash', '已取消'], interrupted: ['unplug', '已中断']
  };
  const st = (s, label = true) => `<span class="st ${s}" title="${ST[s][1]}">${ic(ST[s][0])}${label ? `<b>${ST[s][1]}</b>` : ''}</span>`;

  /* ============ 头像、航线 ============ */
  function av(id, size = 28, o = {}) {
    if (id === 'me') return `<span class="av round me s${size}" title="你">你</span>`;
    const b = bots[id];
    if (b.coordinator) {
      return `<span class="av round coord s${size}" title="主助手">${ic('bot-message-square')}${size >= 20 ? `<span class="star">${ic('star')}</span>` : ''}</span>`;
    }
    const latin = /^[A-Za-z]/.test(b.initial);
    const working = o.pres && b.state === 'working';
    const pres = o.pres && !working ? `<span class="pres ${b.state}"></span>` : '';
    return `<span class="av s${size}${latin ? ' latin' : ''}${working ? ' working' : ''}" data-tone="${b.tone}" title="${esc(b.name)}">${b.avatarImage ? avatarPicture(b.avatarImage, '助手头像') : b.initial}${pres}</span>`;
  }
  // 协作会话的群头像：成员首字 2 × 2 拼合
  function gav(members, size, badge) {
    const m = members.slice(0, 4);
    const style = m.length === 1 ? 'grid-template-columns:1fr' : m.length === 2 ? 'grid-template-rows:1fr' : '';
    const cells = m.map((id, i) => `<i data-tone="${bots[id].tone}"${m.length === 3 && i === 0 ? ' style="grid-row:span 2"' : ''}>${bots[id].avatarImage ? avatarPicture(bots[id].avatarImage, '') : bots[id].initial.charAt(0)}</i>`).join('');
    return `<span class="gav${size === 32 ? ' s32' : ''}" style="${style}">${cells}${badge || ''}</span>`;
  }
  const convIcon = (s) => ['waiting', 'running', 'failed', 'interrupted'].includes(s) ? st(s, false) : '';
  function route(b) {
    if (b.coordinator) return `<span class="mroute"><span class="rhop origin">${ic('folder')}${esc(room().environment || '本机')}</span></span>`;
    if (b.kind !== 'ssh') return `<span class="mroute"><span class="rhop origin">${ic(b.kind === 'wsl' ? 'square-terminal' : 'laptop')}${esc(b.host)}</span></span>`;
    return `<span class="mroute">${b.route.map((h, i) => (i === 0
      ? `<span class="rhop origin">${ic('laptop')}${h}</span>`
      : `<span class="rleg"><span class="rseg"></span><span class="rhop${i === b.route.length - 1 ? ' target' : ''}"><span class="nd"></span>${h}</span></span>`)).join('')}</span>`;
  }
  function compactTaskLocation(bot) {
    return bot.kind === 'ssh' ? `${bot.where}:${bot.dir}` : bot.kind === 'wsl' ? `WSL:${bot.dir}` : bot.dir;
  }
  function fullTaskLocation(bot) {
    return bot.kind === 'local' ? `本机 · ${bot.dir}` : `${bot.host} · ${bot.dir}`;
  }

  /* ============ 尺寸档位与面板形态（bot.md 第 7 节） ============ */
  const TIERS = ['xs', 's', 'm', 'l', 'xl'];
  const TMIN = { xs: 0, s: 640, m: 900, l: 1200, xl: 1440 };
  const HTS = ['short', 'mid', 'tall'];
  const HMIN = { short: 0, mid: 600, tall: 760 };
  const HYST = STATIC ? 0 : 24; // 档位回差：变窄立即切换，变宽要多出 24px 才恢复（导出画板时不用回差，保证落在目标档位）
  const DEF = {
    xl: { left: 'open', right: 'docked', navW: 256, panelW: 360, cmin: 560 },
    l: { left: 'open', right: 'docked', navW: 232, panelW: 320, cmin: 520 },
    m: { left: 'open', right: 'rail', navW: 232, panelW: 320, cmin: 480 },
    s: { left: 'rail', right: 'closed', navW: 256, panelW: 380, cmin: 0 },
    xs: { left: 'hidden', right: 'closed', navW: 300, panelW: 0, cmin: 0 }
  };

  const S = {
    theme: P.get('theme') === 'dark' ? 'dark' : 'light',
    tier: null, htier: null, L: null,
    leftPref: {}, rightPref: {},        // 每个档位分别记住左右栏形态
    navW: null, panelW: null, graphH: null, cmpH: null, cmpBig: false, // 拖动得到的偏好尺寸（全局）
    navOverlay: false, panelOverlay: false,
    file: SCENE === 'done' && Object.hasOwn(files.items, P.get('file')) ? P.get('file') : null,
    tab: P.get('tab') || (SCENE === 'task' || SCENE === 'dm' ? 'detail' : 'tasks'),
    sel: SCENE === 'task' || (interrupted && P.get('tab') === 'detail') ? { kind: 'task', id: 26 } : SCENE === 'dm' ? { kind: 'bot', id: 'opsdev' } : null,
    dtab: 'activity',
    strip: P.get('strip') ? P.get('strip') === 'open' : null, // null = 按 6.4 的默认规则
    stripGone: false,
    project: defaultProject,
    openProjects: new Set(P.get('projects') === 'expanded' ? projects.map((p) => p.id) : [defaultProject]),
    archivedProjects: new Set(P.has('archive') ? [defaultProject] : []),
    newProject: defaultProject,
    newMembers: null,
    search: '',
    room: convs.find((c) => c.project === defaultProject && c.archived === P.has('archive'))?.id,
    drafts: new Map(),
    draftImages: new Map(),
    nsec: { wait: true, projects: true, bots: true, hidden: false },
    tgroup: {},
    graph: null,                       // null = 按高度档默认
    turns: { 1: false, 2: false, 3: true },
    proc: {},
    work: {},
    workDone: {},
    buildCommandsOpen: P.get('commands') === 'open',
    handoff: true,
    members: { db: SCENE === 'done' },
    view: 'list',
    answered: SCENE === 'done' ? '改为分批回填' : null,
    zoom: null, pan: { x: 0, y: 0 },
    gfull: false, pzoom: false,
    takeovers: new Set(),
    decisionResumed: false,
    dlg: SCENE === 'new' ? 'new' : P.get('dialog') === 'settings' && SCENE !== 'dm' ? 'settings' : null,
    menu: null
  };
  TIERS.forEach((t) => { S.leftPref[t] = DEF[t].left; S.rightPref[t] = DEF[t].right; });
  const FL = P.get('left'), FR = P.get('right');
  if (['open', 'rail', 'hidden'].includes(FL)) TIERS.forEach((t) => (S.leftPref[t] = FL));
  if (['docked', 'rail', 'closed'].includes(FR)) TIERS.forEach((t) => (S.rightPref[t] = FR));
  if (FR === 'overlay') S.panelOverlay = true;

  function stepTier(list, min, cur, v) {
    let raw = list[0];
    for (const t of list) if (v >= min[t]) raw = t;
    if (!cur) return raw;
    let ci = list.indexOf(cur);
    const ri = list.indexOf(raw);
    if (ri <= ci) return raw;
    while (ci < ri && v >= min[list[ci + 1]] + HYST) ci++;
    return list[ci];
  }

  // 7.3：先把面板压到最小宽度，仍放不下就按「右栏停靠 → 右栏图标栏 → 左栏头像栏 → 隐藏图标栏 → 隐藏头像栏」折叠
  function resolve() {
    const W = innerWidth, t = S.tier, d = DEF[t];
    let left = S.leftPref[t], right = S.rightPref[t];
    if (S.file && (t === 'xl' || t === 'l')) right = 'docked';
    if (t === 's' && left === 'open') left = 'rail';
    if (t === 'xs' && left !== 'hidden') left = 'hidden';
    if ((t === 's' || t === 'xs') && right !== 'closed') right = 'closed';
    let navW = clamp(S.navW == null ? d.navW : S.navW, 200, 360);
    const pmax = Math.max(300, Math.min(600, Math.floor(W * 0.45)));
    const preferred = S.file ? (t === 'xl' ? 440 : 400) : d.panelW || 320;
    let panelW = clamp(S.panelW ?? preferred, 300, pmax);
    const lw = () => (left === 'open' ? navW + 1 : left === 'rail' ? 57 : 0);
    const rw = () => (right === 'docked' ? panelW + 1 : right === 'rail' ? 44 : 0);
    const fits = () => W - lw() - rw() >= d.cmin;
    if (!fits() && right === 'docked') panelW = Math.max(300, W - d.cmin - lw() - 1);
    if (!fits() && left === 'open') navW = Math.max(200, W - d.cmin - rw() - 1);
    const steps = [
      () => { if (right === 'docked') right = 'rail'; },
      () => { if (left === 'open') left = 'rail'; },
      () => { if (right === 'rail') right = 'closed'; },
      () => { if (left === 'rail') left = 'hidden'; }
    ];
    for (const s of steps) { if (fits()) break; s(); }
    return { left, right, navW, panelW, W, H: innerHeight };
  }
  const panelMode = () => {
    if (!S.panelOverlay && S.L.right === 'docked') return 'docked';
    return S.panelOverlay || S.file ? (S.tier === 'xs' ? 'page' : 'overlay') : null;
  };
  const canDock = () => S.tier === 'm' && innerWidth - (S.L.left === 'open' ? S.L.navW + 1 : S.L.left === 'rail' ? 57 : 0) - 301 >= DEF.m.cmin;

  function applyLayout() {
    const L = (S.L = resolve());
    const app = $('#app'), ws = $('#ws');
    app.dataset.tier = root.dataset.tier = S.tier;
    app.dataset.htier = S.htier;
    const navCol = L.left === 'open' ? L.navW : L.left === 'rail' ? 56 : 0;
    const panelCol = panelMode() === 'docked' ? L.panelW : 0;
    ws.style.setProperty('--nav-col', navCol + 'px');
    ws.style.setProperty('--nav-split', navCol ? '1px' : '0px');
    ws.style.setProperty('--panel-col', panelCol + 'px');
    ws.style.setProperty('--panel-split', panelCol ? '1px' : '0px');
    ws.style.setProperty('--prail-col', L.right === 'rail' ? '44px' : '0px');
    ws.dataset.prail = L.right === 'rail' ? 'on' : 'off';
    const ow = S.tier === 's' || S.tier === 'xs'
      ? clamp(S.panelW == null ? Math.min(380, L.W - 56) : S.panelW, 280, L.W - 56)
      : clamp(L.panelW, 280, L.W - 56);
    ws.style.setProperty('--overlay-panel-w', ow + 'px');
    ws.style.setProperty('--overlay-nav-w', (S.tier === 'xs' ? Math.min(300, L.W - 48) : Math.min(256, L.W - 48)) + 'px');
    const sn = $('[data-split="nav"]'), spn = $('[data-split="panel"]');
    sn.toggleAttribute('data-off', L.left !== 'open' || S.navOverlay);
    spn.toggleAttribute('data-off', !panelCol);
    sn.setAttribute('aria-valuenow', navCol);
    spn.setAttribute('aria-valuenow', panelCol);
    $('#scrim').classList.toggle('on', S.navOverlay || ['overlay', 'page'].includes(panelMode()));
  }

  /* ============ 标题栏 ============ */
  function renderTitlebar() {
    const leftOn = S.L.left !== 'hidden' || S.navOverlay;
    const rightOn = !!panelMode();
    $('#titlebar').innerHTML = `
      <capterm-identity class="tb-left" mode="bot"></capterm-identity>
      <button class="quick" title="搜索 (Ctrl+Shift+P)">${ic('search', 'sm')}<span class="quick-text">搜索会话、助手、任务和消息</span><span class="kbds"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>P</kbd></span></button>
      <div class="tb-right">
        <button class="icon-btn" data-act="toggle-left" aria-pressed="${leftOn}" title="左栏 (Ctrl+Shift+E)">${ic('panel-left')}</button>
        <button class="icon-btn" data-act="toggle-right" aria-pressed="${rightOn}" title="右栏 (Ctrl+Shift+B)">${ic('panel-right')}</button>
        <span class="divider-v"></span>
        <button class="icon-btn" title="通知">${ic('bell')}</button>
        <button class="icon-btn" data-act="theme" title="切换深色 / 浅色主题 (Ctrl+Shift+L)">${ic(S.theme === 'dark' ? 'sun' : 'moon')}</button>
        <button class="icon-btn" title="设置 (Ctrl+,)">${ic('settings')}</button>
        <div class="win-ctl" aria-hidden="true"><span>${ic('minus')}</span><span>${ic('square')}</span><span class="close">${ic('x')}</span></div>
      </div>`;
  }

  /* ============ 左栏 ============ */
  function renderNav() {
    const nav = $('#nav'), L = S.L;
    const overlay = S.navOverlay;
    nav.hidden = !overlay && L.left === 'hidden';
    nav.className = 'nav' + (overlay ? ' overlay' : L.left === 'rail' ? ' as-rail' : '');
    const scrollTop = $('.nav-scroll', nav)?.scrollTop || 0;
    nav.innerHTML = nav.hidden ? '' : !overlay && L.left === 'rail' ? navRail() : navFull(overlay);
    const scroll = $('.nav-scroll', nav);
    if (scroll) scroll.scrollTop = scrollTop;
  }
  const selConv = (id) => SCENE !== 'dm' && id === S.room;
  const selBot = (id) => SCENE === 'dm' && id === 'opsdev';

  function navFull(overlay) {
    return `
      <div class="nav-top">
        <label class="field">${ic('search', 'sm')}<input id="nav-query" value="${esc(S.search)}" placeholder="项目 / 会话 / 助手" aria-label="搜索项目、会话和助手"></label>
        <div class="newbtn"><button data-act="new" title="新建协作会话 (Ctrl+Shift+N)">${ic('square-pen', 'sm')}</button><button data-act="new-menu" title="新建…">${ic('chevron-down', 'xs')}</button></div>
        ${overlay ? `<button class="icon-btn" data-act="nav-close" title="关闭 (Esc)">${ic('x')}</button>` : ''}
      </div>
      <div class="nav-scroll">${navSections()}</div>`;
  }

  function navSections() {
    const search = S.search.trim().toLowerCase();
    const matches = (...values) => values.some((value) => value?.toLowerCase().includes(search));
    const sec = (key, title, count, body, caution, action = '') => {
      const open = S.nsec[key] || Boolean(search);
      return `<section class="nsec${open ? ' open' : ''}">
        <div class="nsec-h"><button class="section-toggle" type="button" data-act="sec" data-key="${key}" aria-expanded="${open}">${ic('chevron-right', 'chev')}<span>${title}</span><span class="cnt${caution ? ' caution' : ''}">${count}</span></button>${action}</div>
        <div class="nsec-b">${open ? body : ''}</div>
      </section>`;
    };
    const pending = waits.filter((w) => !search || matches(w.text, w.where, bots[w.bot].name));
    const waitRows = pending.map((w) => `
      <div class="nrow wait" data-act="wait" data-task="${w.task}" title="打开并滚动到卡片">
        ${av(w.bot, 20)}
        <div class="nb"><div class="l1"><span class="nm">${esc(bots[w.bot].name)} · ${esc(w.text)}</span></div><div class="l2"><span class="tx">${esc(w.where)}</span></div></div>
        <span class="tm">${w.since}</span>
      </div>`).join('');
    const convRow = (c) => `
      <div class="project-conversation">
        <button class="nrow conv${selConv(c.id) ? ' sel' : ''}${c.unread ? ' unread' : ''}" data-act="conv" data-conv="${c.id}" ${preview([c.title, c.preview].filter(Boolean).join('\n'))}>
          ${gav(membersOf(c), 28)}
          <span class="nb">
            <span class="l1"><span class="nm">${esc(c.title)}</span>${c.pinned ? ic('pin', 'pin') : ''}<span class="tm">${c.time}</span></span>
            <span class="l2${c.status === 'waiting' ? ' caution' : ''}">${convIcon(c.status)}<span class="tx">${esc(c.preview)}</span></span>
          </span>
        </button>
        ${c.archived ? `<button class="btn ghost restore-row" title="恢复会话：${esc(c.title)}" data-act="restore" data-conv="${c.id}">恢复</button>` : ''}
      </div>`;
    const projectRows = projects.map((p) => {
      const projectMatch = !search || matches(p.name, p.environment, p.directory);
      const rooms = projectRooms(p.id).filter((c) => projectMatch || matches(c.title, c.preview));
      if (!projectMatch && !rooms.length) return '';
      const open = search ? true : S.openProjects.has(p.id);
      const archived = S.archivedProjects.has(p.id);
      const archiveLabel = archived ? '返回活动会话' : '已归档会话';
      return `<section class="project-group">
        <div class="project-row${p.id === S.project && SCENE !== 'dm' ? ' current' : ''}">
          <button class="project-name" data-act="project-toggle" data-project="${p.id}" aria-expanded="${open}"
            title="${esc(p.directory ? p.name + ' · ' + p.environment + ' · ' + p.directory : p.name)}">
            ${ic(open ? 'chevron-down' : 'chevron-right', 'xs')}${ic(open ? 'folder-open' : 'folder', 'sm')}<span>${esc(p.name)}</span>
          </button>
          ${p.directory ? `<button class="icon-btn sm project-action" data-act="project-mappings" data-project="${p.id}" title="工作目录映射 · ${esc(p.name)}" aria-label="工作目录映射 · ${esc(p.name)}">${ic('settings', 'sm')}</button>` : ''}
          <button class="icon-btn sm project-action" data-act="new" data-project="${p.id}" title="新建协作会话 · ${esc(p.name)}">${ic('plus', 'sm')}</button>
          <button class="icon-btn sm project-action" data-act="archive-toggle" data-project="${p.id}" title="${archiveLabel} · ${esc(p.name)}" aria-pressed="${archived}">${ic(archived ? 'arrow-left' : 'archive', 'sm')}</button>
        </div>
        ${open ? `<div class="project-children">
          ${archived ? `<div class="project-archive-label">已归档 <span>${rooms.length}</span></div>` : ''}
          ${rooms.map(convRow).join('') || `<p class="nav-empty">${archived ? '暂无已归档会话' : '暂无协作会话'}</p>`}
        </div>` : ''}
      </section>`;
    }).join('');
    const botRow = (b) => `
      <div class="nrow bot${selBot(b.id) ? ' sel' : ''}" data-act="bot" data-bot="${b.id}">
        ${av(b.id, 28, { pres: true })}
        <div class="nb"><div class="l1"><span class="nm">${esc(b.name)}</span>${b.projectId ? `<span class="assistant-project" title="仅「${esc(project().name)}」可见">${ic('folder', 'xs')}</span>` : ''}</div><div class="l2${b.state === 'waiting' ? ' caution' : ''}"><span class="tx">${esc(b.coordinator && project().directory ? `待命 · ${project().environment}${room().cli ? ' · ' + room().cli : ''}` : b.stateText)}</span></div></div>
        ${b.coordinator ? '' : `<div class="hover-acts"><button class="icon-btn sm" data-act="mention" data-v="${esc(b.name)}" title="在输入栏 @${esc(b.name)}">${ic('at-sign', 'sm')}</button></div>`}
      </div>`;
    const filtered = availableBots().filter((b) => !search || matches(b.name, b.role, b.where));
    const visible = filtered.filter((b) => !b.hidden);
    const hidden = filtered.filter((b) => b.hidden);
    return `${pending.length ? sec('wait', '等待你', pending.length, waitRows, true) : ''}
      ${sec('projects', '项目', '', projectRows || '<p class="nav-empty">无匹配项目或会话</p>', false,
        `<button class="icon-btn add-project" data-act="project-new" title="添加项目">${ic('folder-plus', 'sm')}</button>`)}
      ${visible.length ? sec('bots', '助手', visible.length, visible.map(botRow).join('')) : ''}
      ${hidden.length ? sec('hidden', '已隐藏', hidden.length, hidden.map(botRow).join('')) : ''}`;
  }
  function navRail() {
    const convBadge = (s) => (convIcon(s) ? `<span class="sbadge">${convIcon(s)}</span>` : '');
    return `
      <div class="rail-top"><button class="rail-btn" data-act="nav-expand" title="展开左栏 (Ctrl+Shift+E)">${ic('panel-left-open')}</button></div>
      <div class="nav-scroll">
        <button class="rail-btn" data-act="nav-expand" title="项目">${ic('folder')}</button>
        <button class="rail-btn" data-act="new" title="新建协作会话 (Ctrl+Shift+N)">${ic('square-pen')}</button>
        ${waits.length ? `<button class="rail-btn" data-act="wait" data-task="${waits[0].task}" title="等待你 · ${waits.length} 项">${ic('inbox')}<span class="num-badge">${waits.length}</span></button>` : ''}
        <span class="rail-sep"></span>
        ${projectRooms().map((c) => `<button class="rail-btn${selConv(c.id) ? ' sel' : ''}" data-act="conv" data-conv="${c.id}" title="${esc(c.title)}">${gav(membersOf(c), 32, convBadge(c.status))}</button>`).join('')}
        <span class="rail-sep"></span>
        ${availableBots().filter((b) => !b.hidden).map((b) => `<button class="rail-btn${selBot(b.id) ? ' sel' : ''}" data-act="bot" data-bot="${b.id}" title="${esc(b.name)} · ${esc(b.stateText)}">${av(b.id, 32, { pres: true })}</button>`).join('')}
      </div>`;
  }

  /* ============ 会话头 ============ */
  function renderHead() {
    const h = $('#flow-head'), t = S.tier;
    const docked = panelMode() === 'docked';
    const menuBtn = S.L.left === 'hidden' ? `<button class="icon-btn" data-act="nav-open" title="会话与助手 (Ctrl+Shift+E)">${ic('menu')}</button>` : '';
    const more = `<button class="icon-btn" data-act="head-menu" title="更多">${ic('ellipsis')}</button>`;
    if (SCENE === 'dm') {
      const b = bots.opsdev;
      h.innerHTML = `${menuBtn}${av('opsdev', 32, { pres: true })}
        <div class="dm-name"><b ${preview(b.name)}>${esc(b.name)}</b><span>${esc(b.role)} · <span class="${b.state === 'waiting' ? 'caution-text' : ''}">${esc(b.stateText)}</span></span></div>
        <div class="dm-meta">
          <span class="chip" title="执行位置">${ic('server')}<span class="tx">${esc(b.where)}</span></span>
          <span class="chip mono" title="工作目录">${ic('folder')}<span class="tx">${esc(b.dir)}</span></span>
          <span class="chip" title="CLI 和模型">${ic('bot')}<span class="tx">${esc(b.model === '默认模型' ? b.cli : b.cli + ' · ' + b.model)}</span></span>
        </div>
        <span class="sp"></span>
        <button class="icon-btn" title="在终端中打开 ops-dev 的工作目录">${ic('square-terminal')}</button>
        <button class="icon-btn" data-act="assistant-edit" data-bot="opsdev" title="编辑助手">${ic('square-pen')}</button>
        ${docked ? '' : `<button class="icon-btn" data-act="board" title="助手资料 (Ctrl+Shift+B)">${ic('panel-right-open')}</button>`}
        ${more}`;
      return;
    }
    const conv = room();
    if (conv === emptyRoom) {
      h.innerHTML = `${menuBtn}<div class="ttl">${esc(project().name)}</div>`;
      return;
    }
    const nshow = { xl: 4, l: 4, m: 3, s: 3, xs: 0 }[t];
    const mem = membersOf(conv);
    const avg = nshow ? `<button class="avg" data-act="tab" data-tab="members" title="成员：主助手、${mem.map((id) => bots[id].name).join('、')}">${mem.slice(0, nshow).map((id) => av(id, 24)).join('')}${mem.length > nshow ? `<span class="more">+${mem.length - nshow}</span>` : ''}</button>` : '';
    const environment = conv.environment || '本机';
    const cli = conv.cli || 'Codex CLI';
    const coord = t === 'xs' ? '' : t === 's'
      ? `<button class="icon-btn" data-act="room-settings" title="主助手 · ${esc(environment)} · ${esc(cli)}">${av('coord', 20)}</button>`
      : `<button class="coord-chip" data-act="room-settings" title="主助手设置">${av('coord', 20)}<b>主助手</b><span class="sub">${esc(environment)} · ${esc(cli)}</span></button>`;
    const board = docked ? '' : `<button class="btn ghost board-btn" data-act="board" title="任务板 (Ctrl+Shift+B)">${ic('list-checks', 'sm')}<span class="lbl">任务板</span>${projectWaits().length ? `<span class="cnt">${waits.length}</span>` : ''}</button>`;
    const settings = `<button class="icon-btn" data-act="room-settings" title="会话设置" aria-label="会话设置">${ic('settings')}</button>`;
    if (conv.archived) {
      h.innerHTML = `${menuBtn}<div class="ttl" ${preview(conv.title)}>${esc(conv.title)}</div><span class="chip">${ic('archive', 'sm')}已归档</span><span class="sp"></span><button class="btn" data-act="restore" data-conv="${conv.id}">${ic('archive-restore', 'sm')}恢复会话</button>`;
      return;
    }
    h.innerHTML = `${menuBtn}<div class="ttl" ${preview(conv.title)}>${esc(conv.title)}</div>${avg}<span class="sp"></span>${coord}${settings}${board}${more}`;
  }

  /* ============ 协作进度条（6.4） ============ */
  function stripOpen() {
    if (S.htier === 'short') return false;
    if (S.strip != null) return S.strip;
    return !(panelMode() === 'docked' && S.tab === 'tasks');
  }
  function renderStrip() {
    const el = $('#strip');
    if (SCENE === 'dm' || S.stripGone || room().created || room().archived) { el.className = 'strip'; el.innerHTML = ''; return; }
    if (SCENE === 'done') {
      el.className = 'strip';
      if (decisionReview && !S.decisionResumed) {
        el.innerHTML = `<div class="strip-h"><span class="run waiting">${ic('circle-pause')}第 3 轮 · 决策暂停</span><span class="summary">6 项任务完成</span><span class="sp"></span><button class="icon-btn sm" data-act="strip-close" title="关闭，下一轮开始时再出现">${ic('x', 'sm')}</button></div>`;
        return;
      }
      const status = interrupted ? 'failed' : 'done';
      el.innerHTML = `<div class="strip-h"><span class="run ${status}">${ic(ST[status][0])}第 3 轮${ST[status][1]}</span><span class="summary">6 项任务 · 5 位助手 · 用时 14 分 08 秒</span><button class="linkbtn" data-act="goto-synth">查看汇总</button><span class="sp"></span><button class="icon-btn sm" data-act="strip-close" title="关闭，下一轮开始时再出现">${ic('x', 'sm')}</button></div>`;
      return;
    }
    const open = stripOpen();
    const short = S.htier === 'short';
    el.className = 'strip' + (open ? ' open' : '');
    const statusCount = (status) => tasks.filter((t) => t.status === status).length;
    const phase = statusCount('running') ? 'running' : statusCount('waiting') ? 'waiting' : statusCount('queued') ? 'queued' : 'running';
    const phaseText = phase === 'running' ? '运行中 03:12' : `${statusCount(phase)} 项${ST[phase][1]}`;
    const counts = ['waiting', 'running', 'queued', 'done'].map((s) => {
      const n = statusCount(s);
      return n && (phase === 'running' || s !== phase) ? `<span class="st ${s}" ${preview(`${n} 项${ST[s][1]}`)}>${ic(ST[s][0])}<b>${n}</b><span class="lbl">${ST[s][1]}</span></span>` : '';
    }).join('');
    const tog = short ? `<span class="tog">第 3 轮</span>` : `<button class="tog" data-act="strip" aria-expanded="${open}" title="${open ? '收起为一行' : '展开每位助手的进度'}">${ic('chevron-right', 'chev')}第 3 轮</button>`;
    let lanes = '';
    if (open) {
      const items = ['waiting', 'running', 'queued'].flatMap((s) => tasks.filter((t) => t.status === s));
      const max = S.htier === 'tall' ? 4 : 2;
      const shown = items.slice(0, max), rest = items.length - shown.length;
      lanes = `<div class="lanes">${shown.map(lane).join('')}${rest > 0 ? `<button class="lane-more" data-act="board">另有 ${rest} 项 · 打开任务板 ${ic('arrow-right', 'xs')}</button>` : ''}</div>`;
    }
    el.innerHTML = `<div class="strip-h">${tog}<span class="run ${phase}">${ic(ST[phase][0])}${phaseText}</span><span class="counts">${counts}</span><span class="sp"></span></div>${lanes}`;
  }
  const askQuestion = '迁移 0042 预计锁表 35–40 秒，是否现在执行？';
  function lane(t) {
    const b = bots[t.owner];
    const action = t.status === 'waiting' ? askQuestion : t.activity || t.dep || ST[t.status][1];
    let act;
    if (t.status === 'waiting') act = `<span class="act waiting">${ic('circle-pause')}<span class="tx">等待你：${esc(waits[0]?.text || '确认迁移方式')}</span><button class="btn xs" data-act="goto-ask">去处理</button></span>`;
    else if (t.status === 'running') act = `<span class="act running${/[㐀-鿿]/.test(t.activity) ? ' ui' : ''}">${ic('loader-circle')}<span class="tx">${esc(t.activity)}</span></span>`;
    else act = `<span class="act queued">${ic('circle')}<span class="tx">${esc(t.activity || t.dep)}</span></span>`;
    return `<div class="lane" data-act="lane" data-task="${t.id}" ${preview(`#${t.id} ${t.title} · ${b.name}\n${action}`)}>${taskAvatar(t, 20)}<span class="who">${esc(b.name)}</span><span class="task"><span class="id">#${t.id}</span><span class="tx">${esc(t.title)}</span></span>${act}<span class="tm${t.status === 'waiting' ? ' caution' : ''}">${t.status === 'queued' ? '—' : t.elapsed}</span></div>`;
  }

  /* ============ 消息流（6.5） ============ */
  const toCoord = () => `→ ${av('coord', 16)}<b>主助手</b>`;
  const tchip = (id) => `<button class="tchip" data-act="open-task" data-task="${id}" ${preview(`#${id} ${T(id).title}`)}><span class="id">#${id}</span><span class="tx">${esc(T(id).title)}</span></button>`;
  function msg(key, author, o) {
    o = o || {};
    const name = author === 'me' ? '你' : bots[author].name;
    const hdr = `<div class="msg-h"><span class="who" ${preview(name)}>${esc(name)}</span>${o.to ? `<span class="to">${o.to}</span>` : ''}${o.chip || ''}<span class="tm">${o.time}</span></div>`;
    const acts = author === 'me' ? '' : `<div class="acts">${[['reply', '回复'], ['copy', '复制'], ['scroll-text', '查看日志'], ['ellipsis', '更多']].map(([i, t]) => `<button class="icon-btn sm" title="${t}">${ic(i, 'sm')}</button>`).join('')}</div>`;
    return `<div class="msg${author === 'me' ? ' me' : ''}${o.cls ? ' ' + o.cls : ''}" data-key="${key}"${o.id ? ` id="${o.id}"` : ''}>${av(author, 28)}<div class="msg-c">${hdr}${o.body ? `<div class="msg-b">${o.body}</div>` : ''}${o.cards || ''}</div>${acts}</div>`;
  }
  const TURNS = {
    1: { time: '09:02', ask: '整理 v0.2.1..HEAD 的变更范围，评估这次发布的风险', bots: ['docs', 'verify'], tasks: [18, 19], meta: '2 项任务全部完成 · 用时 2 分 10 秒',
      synth: '变更 17 个提交，包含 1 个数据库迁移（0042）。风险集中在迁移锁表，建议先在本地演练。',
      rows: [[18, '变更范围已整理到 notes/v0.2.2-scope.md'], [19, '风险 3 项：迁移锁表（高）、依赖升级（中）、配置项改名（低）']] },
    2: { time: '09:08', ask: '准备迁移 0042 并在本地演练', bots: ['db'], tasks: [20], meta: '1 项任务完成 · 用时 3 分 20 秒',
      synth: '迁移脚本已在本地演练通过：回填 1.2 万行用时 1.4 秒，回滚脚本可用。',
      rows: [[20, '演练通过，脚本 migrations/0042_region_code.py']] },
    3: { time: '09:15', ask: 'v0.2.2 发 staging：先跑数据库迁移 0042，镜像构建好以后部署并做冒烟测试；同时起草发布说明', bots: ['db', 'deploy', 'docs', 'verify'] }
  };
  function turnSum(n) {
    const t = TURNS[n];
    let meta = t.meta;
    if (n === 3) {
      if (LIVE) meta = approvalReview && !S.answered ? '1 项等待你' : S.answered ? '运行中 03:12' : '运行中 03:12 · 1 项等待你';
      else if (interrupted) meta = '5 项任务完成 · 用时 14 分 08 秒';
      else if (decisionReview && !S.decisionResumed) meta = '6 项任务完成 · 决策暂停';
      else meta = '6 项任务全部完成 · 用时 14 分 08 秒';
    }
    return `<button class="turn-sum" data-key="turn${n}" data-act="turn" data-turn="${n}" title="展开第 ${n} 轮">${ic('chevron-right', 'chev')}<b>第 ${n} 轮</b><span class="tx">你：${esc(t.ask)}</span><span class="avg">${t.bots.map((id) => av(id, 16)).join('')}</span><span class="meta">${meta}</span></button>`;
  }
  const turnSep = (n) => `<div class="turn-sep" data-key="sep${n}"><button data-act="turn" data-turn="${n}" title="收起第 ${n} 轮">${ic('chevron-right', 'chev')}第 ${n} 轮 · ${TURNS[n].time}</button></div>`;
  function synthCard(o) {
    const readOnly = room().archived;
    return `<div class="card synth ${o.status || 'done'}"${o.id ? ` id="${o.id}"` : ''}><div class="card-h">${st(o.status || 'done', false)}<span class="ttl">${o.title}</span><span class="muted">${o.meta}</span></div>
      <div class="synth-b"><p>${o.conclusion}</p>${o.links || ''}${o.rows.map(([id, tx]) => {
        const task = T(id);
        const result = task.detail || tx;
        return `<div class="res-row ${task.status}">${st(task.status, false)}<button class="id" data-act="open-task" data-task="${id}" ${preview(task.title)}>#${id}</button><span class="res-text" tabindex="0" ${preview(result)}>${esc(result)}</span></div>`;
      }).join('')}</div>
      ${o.next ? `<div class="next"><div class="next-head"><b>下一步</b>${readOnly ? '' : '<span class="muted">点击填入输入栏</span>'}</div>${o.next.map((text) => readOnly
        ? `<div class="next-readonly">${esc(text)}</div>`
        : `<button class="btn next-step" data-act="fill" data-v="${esc(text)}" ${preview(text)} aria-label="填入输入栏：${esc(text)}"><span>${esc(text)}</span>${ic('pencil', 'sm')}</button>`).join('')}</div>` : ''}</div>`;
  }
  function procFold(n) {
    const t = TURNS[n];
    const open = !!S.proc[n];
    const tx = n === 3 ? '派工计划 · 6 项任务 · 1 次交接 · 你回答了 1 个问题' : `${t.tasks.length} 项任务 · ${t.tasks.map((id) => '#' + id).join(' ')}`;
    return `<button class="turn-sum proc${open ? ' open' : ''}" data-key="proc${n}" data-act="proc" data-turn="${n}" title="${open ? '收起执行过程' : '展开执行过程'}">${ic('chevron-right', 'chev')}<b>执行过程</b><span class="avg">${t.bots.map((id) => av(id, 16)).join('')}</span><span class="tx">${tx}</span><span class="meta">${n === 3 ? '用时 14 分 08 秒' : t.meta.split(' · ')[1]}</span></button>`;
  }
  const WT = { 18: '09:02:20', 19: '09:02:24', 20: '09:08:15' };
  function earlierTurn(n) {
    const t = TURNS[n];
    return turnSep(n)
      + msg(`t${n}a`, 'me', { to: toCoord(), time: t.time + ':00', body: esc(t.ask) + '。' })
      + procFold(n)
      + (S.proc[n] ? t.tasks.map((id) => msg(`t${n}w${id}`, T(id).owner, { chip: tchip(id), time: WT[id], cards: workCard(id) })).join('') : '')
      + msg(`t${n}b`, 'coord', { time: n === 1 ? '09:04:10' : '09:11:20', cards: synthCard({ title: `第 ${n} 轮汇总`, meta: t.meta, conclusion: t.synth, rows: t.rows }) });
  }

  function planCard() {
    const rows = [21, 22, 23, 24, 25].map((id) => {
      const t = T(id), b = bots[t.owner];
      return `<div class="plan-row" data-act="open-task" data-task="${id}">
        <span class="id">#${id}</span>
        <span class="own">${taskAvatar(t, 20)}<span class="nm">${esc(b.name)}</span></span>
        <span class="tt">${esc(t.title)}${t.dep && t.status === 'queued' ? `<small>${t.dep}</small>` : ''}</span>
        ${st(t.status)}
        <span class="tm">${t.status === 'queued' ? '—' : t.elapsed}</span></div>`;
    }).join('');
    return `<div class="card plan"><div class="card-h">${ic('list-checks', 'sm')}<span class="ttl">派工计划</span><span class="muted">5 项 · 3 个依赖</span><span class="sp"></span></div>${rows}
      <div class="card-note">${ic('corner-down-right')}<span>部署助手在 #22 中把 #26 镜像安全扫描转派给了验证助手</span></div></div>`;
  }
  const KIND_ICON = { cmd: 'terminal', read: 'file-text', edit: 'pencil', note: 'info', report: 'message-square-text', handoff: 'arrow-right-left' };
  function wlines(lines, timeline) {
    return `<div class="wlines">${lines.map((l) => `<div class="wline ${l.st} ${l.k}${timeline ? ' tline' : ''}" ${timeline ? '' : preview(l.text)}>${timeline ? `<span class="time">${l.time || ''}</span>` : ''}${ic(l.st === 'run' ? 'loader-circle' : KIND_ICON[l.k] || 'info', 'ic')}<span class="tx">${esc(timeline ? l.text : l.text.split('\n')[0])}</span><span class="dur">${esc(l.dur || '')}</span></div>`).join('')}</div>`;
  }
  function buildCommandGroup() {
    const open = S.buildCommandsOpen, lines = D.buildCommands;
    const count = !open && lines.length > 3 ? `最近 3 / ${lines.length} 条命令` : `${lines.length} 条命令`;
    const visible = open ? lines : lines.slice(-3);
    return `<section class="inline-commands">
      <button class="command-head" data-act="build-commands" aria-expanded="${open}" aria-controls="build-command-lines">
        ${ic('terminal', 'sm')}<span>${count}</span><span class="command-action">${open ? '收起详情' : '展开详情'} ${ic('chevron-right', 'xs')}</span>
      </button>
      <div id="build-command-lines">${wlines(visible, open)}</div>
      ${open ? `<button class="command-foot" data-act="build-commands" aria-expanded="true" aria-controls="build-command-lines">${ic('chevron-right', 'xs')}收起详情</button>` : ''}
    </section>`;
  }
  function workCard(id) {
    const t = T(id), w = D.work[id] || {}, b = bots[t.owner];
    if (['done', 'failed', 'cancelled', 'interrupted'].includes(t.status)) {
      const open = !!S.workDone[id];
      return `<div class="card work done ${t.status}${open ? ' open' : ''}"><div class="card-h"${w.lines ? ` data-act="work-done" data-task="${id}" title="${open ? '收起' : '展开动态'}"` : ''}>${st(t.status)}<span class="muted">${esc(w.summary || '用时 ' + t.elapsed)}</span><span class="sp"></span>${w.lines ? ic('chevron-right', 'chev') : ''}</div>${t.detail ? `<div class="work-detail" ${preview(t.detail)}>${esc(t.detail)}</div>` : ''}${open && w.lines ? wlines(w.lines, true) : ''}</div>`;
    }
    const all = !!S.work[id] && w.all;
    const sel = S.sel && S.sel.kind === 'task' && S.sel.id === id;
    const head = t.status === 'waiting'
      ? `${st('waiting', false)}<span class="now caution-text">等待你回答</span><button class="linkbtn" data-act="goto-ask">跳到问题 ${ic('arrow-down', 'xs')}</button>`
      : `${st('running', false)}<span class="now" ${preview(w.now)}>${esc(w.now)}</span>`;
    return `<div data-work="${id}" class="card work ${t.status}${sel ? ' sel' : ''}${all ? ' all' : ''}">
      <div class="card-h">${head}<span class="sp"></span><span class="loc" ${preview(t.location || fullTaskLocation(b))}>${esc(t.locationShort || compactTaskLocation(b))}</span><span class="tm">${t.elapsed}</span></div>
      ${wlines(all ? w.all : w.lines, all)}
      <div class="card-f">
        ${w.all ? `<button class="btn xs ghost" data-act="work-all" data-task="${id}">${ic('chevron-right', 'xs chev')}${all ? '只看最近 3 条' : `展开全部动态（${w.total} 条）`}</button>` : `<span class="muted cnt-note">最近 3 条 · 共 ${w.total} 条</span>`}
        <span class="sp"></span>
        ${t.status === 'running' ? `<button class="btn xs ghost">${ic('circle-stop', 'xs')}停止</button>` : ''}
        ${takeoverButton(t, 'btn xs')}
      </div></div>`;
  }
  function handoffCard() {
    const t = T(26), open = S.handoff;
    return `<div class="card handoff${open ? ' open' : ''}">
      <div class="card-h" data-act="handoff" title="${open ? '收起' : '展开交接内容'}">${ic('arrow-right-left', 'sm arrow')}<span class="ttl">交接</span>
        <span class="hand">${av('deploy', 18)}部署助手${ic('arrow-right', 'xs')}${av('verify', 18)}验证助手</span>${tchip(26)}<span class="sp"></span>${st(t.status)}${ic('chevron-right', 'chev')}</div>
      ${open ? `<dl class="hfields">
        <div class="hf wide"><dt>请求</dt><dd>扫描镜像的高危漏洞，结果写回任务板</dd></div>
        <div class="hf"><dt>产出</dt><dd><code>registry.example.test/shop/api:0.2.2</code></dd></div>
        <div class="hf"><dt>已完成</dt><dd>构建、容器内 128 项单测、推送</dd></div>
        <div class="hf"><dt>证据</dt><dd>推送摘要 <code>sha256:9f2c…e41a</code></dd></div>
        <div class="hf"><dt>待办</dt><dd>发现高危漏洞时阻断发布</dd></div>
      </dl>` : ''}</div>`;
  }
  function askCard() {
    if (S.answered) return `<div class="ask-done">${ic('circle-check', 'sm ok-text')}<span>你选择了：<b>${esc(S.answered)}</b></span><span class="muted">· 09:19</span></div>`;
    const preferred = approvalReview
      ? '改为分批回填。先记录当前迁移检查点、设备锁和数据库连接数，再核对写入队列、上一轮验证结果及预计耗时，选择一个可以安全恢复的窗口。'
      : '改为分批回填';
    return `<div class="card ask" id="ask-21">
      <div class="card-h">${st('waiting', false)}<span class="ttl">等待你决定</span><span class="muted ask-topic">${esc(waits[0]?.text || '迁移方式')}</span><span class="muted ask-time">等待 22 秒</span></div>
      <div class="ask-q">${askQuestion}</div>
      <div class="ask-b"><code>orders</code> 表有 1,204,331 行，新增的 <code>NOT NULL</code> 列需要回填默认值；staging 正在跑 QA 冒烟流量，锁表期间的写入会排队。</div>
      <div class="ask-ctx"><div class="rt">${route(bots.db)}<span class="mono ask-path">${esc(bots.db.dir)}</span></div><pre><span class="p">-- alembic upgrade 0041:0042 --sql（节选）</span>
ALTER TABLE orders ADD COLUMN region_code text NOT NULL DEFAULT 'cn';</pre></div>
      <div class="ask-opts">
        <button class="btn primary" data-act="answer" data-v="${esc(preferred)}" aria-label="推荐：${esc(preferred)}"><span>${esc(preferred)}</span><span class="tag">推荐</span></button>
        <button class="btn" data-act="answer" data-v="现在执行">现在执行</button>
        <button class="btn" data-act="answer" data-v="跳过迁移">跳过迁移</button>
      </div>
      <div class="ask-reply"><label class="field">${ic('message-square-text', 'sm')}<input aria-label="补充说明（可选）" placeholder="补充说明（可选）"></label><button class="btn" data-act="answer-text" disabled>回复</button></div>
      <div class="ask-sec">${takeoverButton(T(21), 'linkbtn')}<button class="linkbtn" data-act="task-logs" data-task="21">${ic('scroll-text')}查看 CLI 日志</button><span class="sp"></span><span class="muted">回答后 #21 在同一原生会话中继续</span></div>
    </div>`;
  }

  function threadLive() {
    let h = (S.turns[1] ? earlierTurn(1) : turnSum(1)) + (S.turns[2] ? earlierTurn(2) : turnSum(2));
    if (!S.turns[3]) return h + turnSum(3);
    h += turnSep(3);
    h += msg('m1', 'me', { to: toCoord(), time: '09:15:00', body: 'v0.2.2 发 staging：先跑数据库迁移 0042，镜像构建好以后部署并做冒烟测试；同时起草发布说明。' });
    h += msg('m2', 'coord', { time: '09:15:12', body: '拆成 5 项。#23 部署要等迁移和镜像都完成，#24 验证要等部署完成。', cards: planCard() });
    h += msg('m3', 'db', { chip: tchip(21), time: '09:15:20', cards: workCard(21) });
    h += msg('m4', 'deploy', { chip: tchip(22), time: '09:15:25', body: '镜像已推送：<code>registry.example.test/shop/api:0.2.2</code>，容器内 128 项单测通过。', cards: buildCommandGroup() });
    h += msg('m5', 'docs', { chip: tchip(25), time: '09:15:30', cards: workCard(25) });
    h += msg('m6', 'deploy', { chip: tchip(22), time: '09:17:13', cards: handoffCard() });
    h += msg('m7', 'verify', { chip: tchip(26), time: '09:17:31', cards: workCard(26) });
    h += msg('m8', 'db', { chip: tchip(21), time: '09:17:50', cards: askCard() });
    return h;
  }
  function threadDone() {
    let h = (S.turns[1] ? earlierTurn(1) : turnSum(1)) + (S.turns[2] ? earlierTurn(2) : turnSum(2));
    if (!S.turns[3]) return h + turnSum(3);
    h += turnSep(3);
    h += msg('m1', 'me', { to: toCoord(), time: '09:15:00', body: 'v0.2.2 发 staging：先跑数据库迁移 0042，镜像构建好以后部署并做冒烟测试；同时起草发布说明。' });
    h += procFold(3);
    if (S.proc[3]) {
      h += msg('m2', 'coord', { time: '09:15:12', body: '拆成 5 项。#23 部署要等迁移和镜像都完成，#24 验证要等部署完成。', cards: planCard() });
      h += msg('m3', 'db', { chip: tchip(21), time: '09:15:20', body: '分批回填完成：每批 5000 行，共 241 批，用时 6 分 12 秒，期间没有锁表。', cards: `<div class="ask-done">${ic('circle-check', 'sm ok-text')}<span>你选择了：<b>改为分批回填</b></span><span class="muted">· 09:19</span></div>` + workCard(21) });
      h += msg('m4', 'deploy', { chip: tchip(22), time: '09:15:25', body: '镜像已推送：<code>registry.example.test/shop/api:0.2.2</code>，容器内 128 项单测通过。', cards: workCard(22) });
      h += msg('m5', 'docs', { chip: tchip(25), time: '09:15:30', body: '发布说明草稿已写入 <code>docs/releases/v0.2.2.md</code>，有 2 处描述需要你确认。', cards: workCard(25) });
      h += msg('m6', 'deploy', { chip: tchip(22), time: '09:17:13', cards: handoffCard() });
      h += msg('m7', 'verify', { chip: tchip(26), time: '09:17:31', body: interrupted ? '' : '没有高危漏洞；2 个中危（openssl、urllib3）已记入 <code>docs/security/v0.2.2.md</code>。', cards: workCard(26) });
      h += msg('m8', 'deploy', { chip: tchip(23), time: '09:24:05', body: 'staging 已更新到 0.2.2，3/3 副本健康。', cards: workCard(23) });
      h += msg('m9', 'verify', { chip: tchip(24), time: '09:26:40', body: '冒烟测试 24 项全部通过。', cards: workCard(24) });
    }
    if (interrupted) {
      h += `<div class="sysline" data-key="ssh-closed">${ic('info')}<span class="tx">SSH 通道意外关闭。请核对任务锁和远端进程的退出状态，并在确认没有未完成的写入后检查扫描目录。日志和已有扫描结果可在任务详情中查看。</span>${room().archived ? '' : `<button class="linkbtn" data-act="retry-task" data-task="26">${ic('rotate-ccw')}重新运行</button>`}</div>`;
    }
    if (decisionReview && !S.decisionResumed) {
      h += `<div class="sysline" data-key="decision-pause">${ic('info')}<span class="tx caution-text">主助手决策已暂停。这次汇总的送达或完成状态未知。已有 6 项任务及证据保留在任务板中。</span><button class="linkbtn" data-act="continue-decision">${ic('rotate-ccw', 'sm')}核对后继续决策</button></div>`;
      return h;
    }
    h += msg('syn', 'coord', {
      time: '09:29:08',
      cards: synthCard({
        id: 'synth', title: '第 3 轮汇总', status: interrupted ? 'failed' : 'done',
        links: !interrupted && !decisionReview ? fileLinks(Object.keys(files.items)) : '',
        meta: `${interrupted ? '5 项任务完成' : '6 项任务全部完成'} · 用时 14 分 08 秒`,
        conclusion: interrupted ? 'staging 已更新，24 项冒烟测试通过。镜像扫描因连接中断，需要确认远端状态后继续。' : 'v0.2.2 已部署到 staging，冒烟测试 24 项通过，可以安排上线。',
        rows: [
          [21, '迁移 0042 改为分批回填，6 分 12 秒完成，未锁表'],
          [22, '镜像 registry.example.test/shop/api:0.2.2，128 项单测通过'],
          [26, interrupted ? '扫描未确认完成，查看远端进程和落盘记录' : '没有高危漏洞，2 个中危已记入 docs/security/v0.2.2.md'],
          [23, 'staging 部署完成，3/3 副本健康'],
          [24, '冒烟测试 24 项通过'],
          [25, interrupted ? '已核对发布说明和本轮的落盘结果，补齐了镜像构建、测试设备队列和上线验证的记录。完整文件在 docs/releases/v0.2.2.md，仍有两处描述待审阅。' : '发布说明草稿 docs/releases/v0.2.2.md，2 处待确认']
        ],
        next: interrupted ? [
          '恢复 SSH 后，先核对远端进程、任务锁和已经落盘的结果，再检查恢复点。确认远端状态后从最后一次有效记录继续，并把完整复测结果附在本轮任务中。',
          '复核已完成的冒烟测试，逐项核对设备记录、运行参数和历史基线。补齐尚未确认的扫描结果后，再更新发布说明里的验收结论。'
        ] : [
          '把 v0.2.2 发布到生产，流程同 staging',
          '审阅 docs/releases/v0.2.2.md，标出需要改的描述',
          '处理安全扫描发现的 2 个中危漏洞'
        ]
      })
    });
    if (interrupted) h += `<div class="sysline round-note" data-key="round-note">${ic('info')}<span class="tx">主助手复盘后结束本轮，任务未全部完成。</span></div>`;
    return h;
  }
  function threadDm() {
    const rec = (key, html) => `<div class="sysline rec" data-key="${key}">${ic('messages-square')}<span class="tx">${html}</span><button class="linkbtn">打开</button></div>`;
    return `<div class="turn-sep" data-key="d0"><span class="day">其他会话中的任务</span></div>`
      + rec('r1', '在「算子 bf16 支持」完成 <b>#9 add_custom tiling 设计</b> · 12-05')
      + rec('r2', '在「算子 bf16 支持」完成 <b>#12 bf16 精度比对</b> · 36 组全部通过 · 昨天 18:40')
      + `<div class="turn-sep" data-key="d1"><span class="day">今天</span></div>`
      + msg('p1', 'me', { to: `→ ${av('opsdev', 16)}<b>@ops-dev</b>`, time: '10:02:05', body: '你会干什么' })
      + msg('p2', 'opsdev', {
        chip: tchip(29), time: '10:02:09',
        body: `我负责 Ascend C 自定义算子开发，可以只处理其中一个环节：<ul><li><b>需求与规格</b>：整理输入输出、数据类型、shape 约束和精度要求</li><li><b>设计与实现</b>：tiling 策略、核函数和 host 侧注册</li><li><b>测试与排障</b>：单测、精度比对和性能分析</li><li><b>上库准备</b>：按 ops-registry 规范整理提交</li></ul>`,
        cards: `<div class="card work done"><div class="card-h">${st('done')}<span class="muted">用时 18 秒 · 读取 agent.md · 未执行命令</span><span class="sp"></span>${ic('chevron-right', 'chev')}</div></div>`
      })
      + msg('p3', 'me', { to: `→ ${av('opsdev', 16)}<b>@ops-dev</b>`, time: '10:05:12', body: '给 add_custom 补 bf16 支持：先按 ops-registry 的流程生成任务单，再改 tiling。' })
      + msg('p4', 'opsdev', {
        chip: tchip(30), time: '10:05:20', id: 'ask-30',
        cards: `<div class="card ask">
          <div class="card-h">${st('waiting', false)}<span class="ttl">等待你处理</span><span class="muted ask-topic">技能加载失败</span><span class="muted ask-time">刚刚</span></div>
          <div class="ask-q">无法加载技能 ops-registry-invoke-workflow，#30 已暂停</div>
          <div class="ask-b">npu-01 上的 Codex CLI 找不到这个技能。可以在终端里检查安装后重试，也可以让 ops-dev 不用这个技能、按 agent.md 的说明继续。</div>
          <div class="ask-ctx"><div class="rt">${route(bots.opsdev)}<span class="mono ask-path">${esc(bots.opsdev.dir)}</span></div><pre><span class="p">CLI 日志 · 第 214 行</span>
skill not found: ops-registry-invoke-workflow (searched ~/.codex/skills, ./.codex/skills)</pre></div>
          <div class="ask-opts"><button class="btn primary">${ic('rotate-ccw', 'sm')}重试</button><button class="btn">不用技能继续</button><button class="btn ghost">取消任务</button></div>
          <div class="ask-sec"><button class="linkbtn" data-act="task-logs" data-task="30">${ic('scroll-text')}查看 CLI 日志</button><button class="linkbtn">${ic('folder-open')}在终端中打开目录</button><span class="sp"></span><span class="muted">重试会在同一原生会话中继续</span></div>
        </div>`
      });
  }
  function renderThread(o) {
    o = o || {};
    const sc = $('#thread-scroll'), th = $('#thread');
    const first = !th.childElementCount;
    const atBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight < 8;
    let key = o.anchor || null, top = 0;
    if (key) {
      const el = th.querySelector(`[data-key="${key}"]`);
      if (el) top = el.getBoundingClientRect().top; else key = null;
    } else if (!atBottom) {
      const scTop = sc.getBoundingClientRect().top;
      for (const el of th.children) {
        const r = el.getBoundingClientRect();
        if (r.bottom > scTop + 4) { key = el.dataset.key; top = r.top; break; }
      }
    }
    const conv = room();
    if (SCENE === 'dm') th.innerHTML = threadDm();
    else if (conv === emptyRoom) {
      const archived = S.archivedProjects.has(S.project);
      th.innerHTML = `<div class="new-room-empty"><p>${archived ? '暂无已归档会话' : '当前项目暂无会话'}</p>${archived ? '' : '<button class="btn primary" data-act="new">新建协作会话</button>'}</div>`;
    }
    else if (conv.created) {
      const transcript = conv.transcript || [];
      const messages = (conv.messages || []).map(({ body, images }) => ({ author: 'me', body, images, time: '刚刚' }));
      th.innerHTML = [...transcript, ...messages].map(({ author, body, time, images }, i) =>
        msg(`prototype-message-${i}`, author, { to: author === 'me' ? toCoord() : '', body: imageAttachments(images) + esc(body), time })
      ).join('') || `<p class="new-room-empty">${conv.preview === '暂无消息' ? '与主助手开始对话' : esc(conv.preview)}</p>`;
    }
    else th.innerHTML = SCENE === 'done' ? threadDone() : threadLive();
    if (first || (atBottom && !o.anchor)) sc.scrollTop = sc.scrollHeight;
    else {
      const after = th.querySelector(`[data-key="${o.after || key}"]`);
      if (key && after) sc.scrollTop += after.getBoundingClientRect().top - top;
    }
    syncLatest();
  }

  function syncLatest() {
    const sc = $('#thread-scroll');
    $('#jump-latest').hidden = sc.scrollHeight - sc.scrollTop - sc.clientHeight <= 48;
  }

  function jumpLatest() {
    const sc = $('#thread-scroll');
    sc.scrollTop = sc.scrollHeight;
    if (document.activeElement === $('#jump-latest')) sc.focus({ preventScroll: true });
    syncLatest();
  }

  /* ============ 输入栏（6.6） ============ */
  function mentions(text) {
    const out = [];
    if (text.includes('@全体')) out.push('all');
    for (const b of availableBots()) if (!b.coordinator && text.includes('@' + b.name)) out.push(b.id);
    return out;
  }
  const replyingToTask = () => ['low', 'unknown', 'loading'].includes(P.get('context'));
  function modelRecipient(text) {
    if (SCENE === 'dm') return 'opsdev';
    const recipients = mentions(text);
    if (recipients.includes('all') || recipients.length > 1) return 'multiple';
    return recipients[0] || 'coord';
  }
  function modelStorageKey(recipient) {
    return `capterm.bot.model.${S.project}.${SCENE === 'dm' ? 'dm' : S.room}.${recipient}`;
  }
  function composerModel(recipient) {
    if (STATIC) return P.get('dialog') === 'composer-model' && recipient === 'coord' ? 'gpt-6.3-astra' : '';
    return localStorage.getItem(modelStorageKey(recipient)) || '';
  }
  const modelLabel = (text) => `模型：${composerModel(modelRecipient(text)) || '默认'}`;
  function modelTool(text) {
    const label = modelLabel(text);
    return `<button id="cmp-model" class="btn ghost" data-act="composer-model" aria-haspopup="dialog" title="${esc(label)}">${ic('sparkles', 'sm')}<span>${esc(label)}</span>${ic('chevron-down', 'xs')}</button>`;
  }
  function cmpContext(text) {
    const usage = P.get('context');
    const history = SCENE === 'dm' || mentions(text).length > 0
      ? [14, '会话历史预算', '已用 3,440 / 共 24,576 字节']
      : room().created
        ? [0, '会话历史预算', '已用 0 / 共 40,960 字节']
        : [28, '会话历史预算', '已用 11,469 / 共 40,960 字节'];
    const [used, label, detail] = usage === 'low'
      ? [82, '模型上下文', '已用 164,000 / 共 200,000 token']
      : usage === 'unknown' ? [null, '上下文未知', 'CLI 尚未提供完整的用量和窗口大小']
        : usage === 'loading' ? [null, '读取上下文…', '正在读取该任务的原生 CLI 会话用量'] : history;
    const state = used >= 80 ? 'low' : used === null ? usage : '';
    const percentage = used === null ? '' : `已用 ${used}% · 剩余 ${100 - used}%`;
    return `<span class="cmp-context ${state}" tabindex="0" role="img" aria-label="${label} ${percentage} ${detail}" style="--used: ${used ?? (usage === 'loading' ? 25 : 0)}%">
        <span class="cmp-context-ring" aria-hidden="true"></span>
        <span class="cmp-context-tip" aria-hidden="true"><span>${label}</span>${percentage ? `<b>${percentage}</b>` : ''}<span>${detail}</span></span>
      </span>`;
  }
  function cmpTo(text) {
    const hint = `<span class="sp"></span><span class="hint">Enter 发送 · Shift+Enter 换行</span>`;
    const destination = (label, recipients, who, suffix = '') => `<div class="cmp-destination"><span>${label}</span><span class="cmp-recipients" ${preview(recipients)}>${who}</span>${suffix ? `<span class="cmp-route" ${preview(suffix)}>${suffix}</span>` : ''}</div>${hint}`;
    if (replyingToTask()) return destination('回复', `${bots.verify.name} · #26`, `<span class="rc">${av('verify', 16)}<b>${esc(bots.verify.name)} · #26</b></span>`);
    if (SCENE === 'dm') return destination('发送给', '@ops-dev', `<span class="rc">${av('opsdev', 16)}<b>@ops-dev</b></span>`, '（直接执行，不经过主助手）');
    const m = mentions(text);
    if (m.length) {
      const names = m.map((id) => id === 'all' ? '@全体' : `@${bots[id].name}`).join(' ');
      return destination('发送给', names, `<span class="rc"><b>${esc(names)}</b></span>`, '· 各自执行');
    }
    return destination('发送给', '主助手', `<span class="rc">${av('coord', 16)}<b>主助手</b></span>`, '（自动分派）');
  }
  function updateComposerRouting(text) {
    $('#cmp-to').innerHTML = cmpTo(text);
    $('#cmp-context-slot').innerHTML = cmpContext(text);
    const tool = $('#cmp-model');
    if (tool) {
      tool.title = modelLabel(text);
      $('span', tool).textContent = tool.title;
    }
  }
  function imageAttachments(images = [], draft = false) {
    if (!images.length) return '';
    return `<div class="image-attachments${draft ? ' cmp-images' : ''}">${images.map((src, i) => `
      <div class="image-attachment">
        <button class="image-open" data-act="image-open" data-image="${esc(src)}" aria-label="查看图片 ${i + 1}">
          <img src="${esc(src)}" alt="图片 ${i + 1}">
        </button>
        ${draft ? `<button class="image-remove" data-act="image-remove" data-index="${i}" aria-label="移除图片 ${i + 1}">${ic('x', 'sm')}</button>` : ''}
      </div>`).join('')}</div>`;
  }
  function renderComposer() {
    const el = $('#composer');
    const old = $('#cmp-input');
    if (SCENE !== 'dm' && room() === emptyRoom) { el.innerHTML = ''; return; }
    if (SCENE !== 'dm' && room().archived) {
      el.innerHTML = `<div class="archived-composer">${ic('archive', 'sm')}恢复会话后可继续发送消息</div>`;
      return;
    }
    const val = old ? old.value : S.drafts.get(S.room) || '';
    const focused = old && document.activeElement === old;
    const xs = S.tier === 'xs';
    const running = LIVE && !room().created && tasks.some((task) => task.status === 'running');
    el.innerHTML = `<div class="cmp-grip" data-split="cmp" role="separator" aria-orientation="horizontal" aria-label="调整输入框高度" tabindex="0" title="拖动调整输入框高度，双击恢复自动"></div>
      <div class="cmp">
        <div class="cmp-to" id="cmp-to">${cmpTo(val)}</div>
        <div class="cmp-box">${imageAttachments(S.draftImages.get(S.room), true)}<textarea id="cmp-input" rows="1" placeholder="${SCENE === 'dm' ? '给 ops-dev 派活…' : '输入消息，@ 指定负责人…'}" aria-label="消息">${esc(val)}</textarea><button class="icon-btn sm expand" data-act="cmp-big" title="${S.cmpBig ? '收起编辑器' : '展开编辑器'}">${ic(S.cmpBig ? 'minimize-2' : 'maximize-2', 'sm')}</button>
        <div class="cmp-tools">
          ${xs ? `<button class="icon-btn" data-act="plus-menu" title="@ 成员、模型、附件">${ic('plus')}</button>`
            : `<button class="btn ghost" data-act="at-menu">${ic('at-sign', 'sm')}成员</button>${replyingToTask() ? '' : modelTool(val)}<button class="btn ghost">${ic('paperclip', 'sm')}附件</button>`}
          <div class="cmp-actions">
            <span id="cmp-context-slot">${cmpContext(val)}</span>
            ${running ? (xs ? `<button class="icon-btn halt-ic" title="停止本轮">${ic('circle-stop')}</button>` : `<button class="btn halt">${ic('circle-stop', 'sm')}停止本轮</button>`) : ''}
            <button class="btn primary" data-act="send" title="发送 (Enter)">${ic('send-horizontal', 'sm')}${xs ? '' : '发送'}</button>
          </div>
        </div></div>
      </div>`;
    sizeTextarea();
    if (focused) {
      const next = $('#cmp-input');
      next.focus();
      next.setSelectionRange(old.selectionStart, old.selectionEnd);
    }
  }
  function sizeTextarea() {
    const ta = $('#cmp-input');
    if (!ta) return;
    const flowH = $('#flow').clientHeight;
    const attachments = $('.cmp-images')?.offsetHeight || 0;
    if (S.cmpBig) { ta.style.maxHeight = 'none'; ta.style.height = Math.max(80, Math.round(flowH * 0.7 - 84 - attachments)) + 'px'; return; }
    if (S.cmpH) { ta.style.maxHeight = 'none'; ta.style.height = clamp(S.cmpH, 40, Math.round(flowH * 0.5 - 84 - attachments)) + 'px'; return; }
    const lines = { tall: 8, mid: 6, short: 4 }[S.htier];
    const max = lines * 20 + 12;
    ta.style.maxHeight = max + 'px';
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight + 2, max) + 'px';
  }
  function fillDraft(text) {
    const field = $('#cmp-input');
    if (!field) return;
    field.focus();
    const end = field.value.length;
    const append = Boolean(field.value.trim());
    field.setSelectionRange(append ? end : 0, end);
    const inserted = append ? '\n' + text : text;
    // Chromium's editing command preserves the textarea's native undo history.
    if (!document.execCommand('insertText', false, inserted)) {
      field.setRangeText(inserted, field.selectionStart, field.selectionEnd, 'end');
      updateComposerRouting(field.value);
      sizeTextarea();
    }
  }

  let previewAnchor, previewTimer;
  function hidePreview() {
    clearTimeout(previewTimer);
    if (previewAnchor?.getAttribute('aria-describedby') === 'text-preview') {
      previewAnchor.removeAttribute('aria-describedby');
    }
    previewAnchor = null;
    $('#text-preview').hidden = true;
  }
  function showPreview(anchor, x, y) {
    if (!anchor?.isConnected || !anchor.dataset.textPreview) return;
    const popover = $('#text-preview');
    const rect = anchor.getBoundingClientRect();
    popover.textContent = anchor.dataset.textPreview;
    popover.hidden = false;
    anchor.setAttribute('aria-describedby', popover.id);
    const left = x ?? rect.left;
    const bottom = y ?? rect.bottom;
    const top = bottom + 8 + popover.offsetHeight <= innerHeight - 8
      ? bottom + 8 : (y ?? rect.top) - popover.offsetHeight - 8;
    popover.style.left = clamp(left, 8, innerWidth - popover.offsetWidth - 8) + 'px';
    popover.style.top = clamp(top, 8, innerHeight - popover.offsetHeight - 8) + 'px';
  }
  function queuePreview(event) {
    const anchor = event.target.closest('[data-text-preview]');
    if (anchor === previewAnchor) return;
    hidePreview();
    if (!anchor) return;
    previewAnchor = anchor;
    previewTimer = setTimeout(() => showPreview(anchor, event.clientX, event.clientY), 500);
  }
  if (!STATIC) {
    document.addEventListener('pointerover', queuePreview);
    document.addEventListener('focusin', queuePreview);
    document.addEventListener('focusout', (e) => {
      if (e.target === previewAnchor) hidePreview();
    });
    document.addEventListener('scroll', hidePreview, true);
  }
  function previewResult() {
    previewAnchor = $('#synth .res-row:last-child .res-text');
    showPreview(previewAnchor);
  }

  /* ============ 右栏：协作面板（6.7） ============ */
  function fileLinks(keys) {
    return '<div class="reply-files">' + keys.map((key) => {
      const f = files.items[key];
      return `<button data-act="preview-file" data-file="${key}" title="${files.root}/${f.name}">${f.title}</button>`;
    }).join('<span>·</span>') + '</div>';
  }
  function latencyChart() {
    return `<figure class="latency-chart" role="img" aria-label="各接口 P95 耗时对照图，单位为毫秒">
      <figcaption>P95 耗时（ms）<span>v0.2.1</span><span>v0.2.2</span></figcaption>
      ${files.timings.map(([name, , prev, curr]) => `<div><span>${name}</span>
        <div><i style="width:${prev / 2.5}%"><b>${prev}</b></i><i style="width:${curr / 2.5}%"><b>${curr}</b></i></div></div>`).join('')}</figure>`;
  }
  function filePanel(zoomed = false) {
    const f = files.items[S.file], path = files.root + '/' + f.name;
    let body;
    if (S.file === 'report') {
      const l = f.lines;
      body = `<article class="file-report"><h2>${l[0].slice(2)}</h2><p class="muted">${l[2]}</p>
        <p>${l[4].replace(/\*\*(.+?)\*\*/, '<strong>$1</strong>')}</p>
        <h3>${l[6].slice(3)}</h3>${latencyChart()}
        <h3>${l[10].slice(3)}</h3><p>${l[12]}</p><p>${l[14]}</p>${fileLinks(['data', 'log'])}</article>`;
    } else if (S.file === 'chart') {
      body = '<div class="file-image">' + latencyChart() + '</div>';
    } else {
      body = '<div class="file-source">' + f.lines.map((line, i) =>
        `<div class="${f.line === i + 1 ? 'target' : ''}"><span>${i + 1}</span>${esc(line)}</div>`).join('') + '</div>';
    }
    return `<div class="file-heading">${ic('file-text')}<b title="${path}">${f.name}${f.line ? ':' + f.line + ':1' : ''}</b>
      <button class="icon-btn" data-act="${zoomed ? 'pzoom-close' : 'pzoom'}" title="${zoomed ? '还原' : '放大'}">${ic(zoomed ? 'minimize-2' : 'maximize-2')}</button>
      <button class="icon-btn" data-act="panel-close" title="关闭预览 (Esc)">${ic('x')}</button></div>
      <div class="file-info"><span>SSH · staging</span>
        <button class="btn xs" data-act="file-terminal" title="切换到对应的终端并定位文件">${ic('terminal', 'sm')}在终端中打开</button>
        <span title="${path}">${path}</span><button class="icon-btn sm" data-act="file-copy" title="复制路径">${ic('copy','sm')}</button></div>
      <div class="file-content" tabindex="0">${body}</div>`;
  }
  function renderPanel() {
    const el = $('#panel');
    const mode = panelMode();
    el.hidden = !mode;
    if (!mode) { el.innerHTML = ''; el.className = 'panel'; return; }
    el.className = 'panel' + (mode === 'overlay' ? ' overlay' : mode === 'page' ? ' page' : '');
    el.dataset.mode = mode;
    if (S.file) {
      el.innerHTML = filePanel() + (mode === 'overlay' ? '<div class="overlay-edge" data-split="drawer" title="拖动调整宽度，双击恢复默认"></div>' : '');
      return;
    }
    const body = S.tab === 'members' && SCENE !== 'dm' ? membersTab() : S.tab === 'detail' ? detailTab() : tasksTab();
    el.innerHTML = ptabs(mode) + body + (mode === 'overlay' ? '<div class="overlay-edge" data-split="drawer" title="拖动调整宽度，双击恢复默认"></div>' : '');
    $$('.gbody', el).forEach(drawGraph);
  }
  function ptabs(mode) {
    const dm = SCENE === 'dm';
    const tabs = dm
      ? [['tasks', '任务', dmTasks.length], ['detail', '详情']]
      : [['tasks', '任务', room().created ? 0 : tasks.length], ['members', '成员', membersOf(room()).length + 1]].concat(S.sel ? [['detail', '详情']] : []);
    const pin = mode === 'overlay' && canDock() ? `<button class="icon-btn" data-act="panel-pin" title="固定为停靠">${ic('pin')}</button>` : '';
    const close = mode === 'page' ? '' : `<button class="icon-btn" data-act="panel-close" title="${mode === 'docked' ? '收起 (Ctrl+Shift+B)' : '关闭 (Esc)'}">${ic(mode === 'docked' ? 'panel-right-close' : 'x')}</button>`;
    return `<div class="ptabs" role="tablist">
      ${mode === 'page' ? `<button class="icon-btn back" data-act="panel-close" title="返回协作流">${ic('arrow-left')}</button>` : ''}
      ${tabs.map(([k, l, n]) => `<button class="tabb" role="tab" data-act="tab" data-tab="${k}" aria-selected="${S.tab === k}">${l}${n != null ? `<span class="n">${n}</span>` : ''}</button>`).join('')}
      <span class="sp"></span>
      <span class="tools">${pin}${mode === 'page' ? '' : `<button class="icon-btn" data-act="pzoom" title="放大">${ic('maximize-2')}</button>`}${close}</span>
    </div>`;
  }
  const graphOpen = () => (S.graph == null ? S.htier !== 'short' : S.graph);
  function graphSection(zoomed) {
    const open = graphOpen();
    const h = zoomed ? 280 : S.graphH || (S.htier === 'mid' ? 160 : 180);
    return `<div class="gsec${open ? '' : ' closed'}">
        <div class="gsec-h" data-act="graph" role="button" aria-expanded="${open}">${ic('chevron-right', 'chev')}<span>调用图</span><span class="sub">实线派工 · 虚线依赖</span><span class="sp"></span>${zoomed ? '' : `<button class="icon-btn" data-act="gfull" title="在协作流中展开">${ic('expand', 'sm')}</button>`}</div>
        ${open ? `<div class="gbody" style="--graph-h:${h}px"${zoomed ? ' data-graph="wide"' : ''}><div class="gcanvas"></div>${gzoom()}</div>` : ''}
      </div>${open && !zoomed ? '<div class="splitter-h gsplit" data-split="graph" role="separator" aria-orientation="horizontal" aria-label="调整调用图高度" tabindex="0"></div>' : ''}`;
  }
  const gzoom = () => `<div class="gzoom"><button class="icon-btn" data-act="gz" data-v="out" title="缩小 (Ctrl+滚轮)">${ic('zoom-out', 'sm')}</button><button class="icon-btn" data-act="gz" data-v="in" title="放大 (Ctrl+滚轮)">${ic('zoom-in', 'sm')}</button><button class="icon-btn" data-act="gz" data-v="fit" title="适应区域 (0)">${ic('scan', 'sm')}</button></div>`;
  function tasksTab(zoomed) {
    if (SCENE === 'dm') return `<div class="pscroll">${taskGroups(dmTasks)}</div>`;
    if (room().created) return '<div class="dempty">此范围暂无任务。</div>';
    return `<div class="ptool"><button class="field select">本轮${ic('chevron-down', 'xs')}</button><button class="icon-btn sm" title="筛选：负责人、状态">${ic('list-filter', 'sm')}</button><span class="sp"></span><div class="seg-ctl sm"><button data-act="view" data-v="list" aria-pressed="${S.view === 'list'}">列表</button><button data-act="view" data-v="tree" aria-pressed="${S.view === 'tree'}">树</button></div></div>
      ${graphSection(zoomed)}
      <div class="pscroll">${S.view === 'tree' ? taskTree() : taskGroups(tasks)}</div>`;
  }
  function taskGroups(list) {
    const G = [['waiting', '等待你'], ['running', '运行中'], ['queued', '待执行'], ['done', '已完成'], ['failed', '失败与中断']];
    return G.map(([k, label]) => {
      const items = list.filter((t) => (k === 'failed' ? ['failed', 'cancelled', 'interrupted'].includes(t.status) : t.status === k));
      if (!items.length) return '';
      const open = S.tgroup[k] == null ? !(k === 'done' && items.length > 5) : S.tgroup[k];
      return `<div class="tgroup${open ? '' : ' closed'}"><div class="tgroup-h" data-act="tgroup" data-key="${k}" role="button" aria-expanded="${open}">${ic('chevron-right', 'chev')}<span>${label}</span><span class="n">${items.length}</span></div>${open ? items.map((t) => trow(t)).join('') : ''}</div>`;
    }).join('');
  }
  function taskTree() {
    const roots = tasks.filter((t) => t.caller === 'coord');
    return `<div class="tgroup"><div class="tgroup-h">${ic('chevron-right', 'chev')}<span>第 3 轮 · 按转派关系</span><span class="n">${tasks.length}</span></div>${roots.map((t) => trow(t) + tasks.filter((c) => c.parent === t.id).map((c) => trow(c, true)).join('')).join('')}</div>`;
  }
  function trow(t, child) {
    const b = bots[t.owner];
    const issue = ['failed', 'interrupted'].includes(t.status);
    const detail = (issue && t.detail) || (t.status === 'waiting'
      ? `等待你：${SCENE === 'dm' ? '技能加载失败' : waits[0]?.text || '确认迁移方式'}`
      : t.caller !== 'coord' && t.caller !== 'me' ? `由 ${bots[t.caller].name} 转派`
      : t.status === 'queued' ? t.dep : t.report || '');
    const owner = SCENE === 'dm' ? t.conv : b.name;
    const who = `${SCENE === 'dm' ? '' : taskAvatar(t, 16)}<span class="own">${esc(owner)}</span>`;
    const l2 = detail ? `<span>·</span><span class="tx ${t.status}">${esc(detail)}</span>` : '';
    const sel = S.sel && S.sel.kind === 'task' && S.sel.id === t.id;
    return `<div class="trow${child ? ' child' : ''}${sel ? ' sel' : ''}" data-act="open-task" data-task="${t.id}" ${preview([`#${t.id} ${t.title}`, `${owner} · ${ST[t.status][1]}`, detail].filter(Boolean).join('\n'))}>${st(t.status, false)}<div class="tb"><div class="l1"><span class="id">#${t.id}</span><span class="tx">${esc(t.title)}</span></div><div class="l2${detail ? ' has-detail' : ''}">${who}${l2}</div></div><span class="tm">${t.status === 'queued' ? '' : t.elapsed || ''}</span></div>`;
  }
  function membersTab() {
    const ids = ['coord'].concat(membersOf(room()));
    const others = availableBots().filter((b) => !b.coordinator && !b.hidden && !room().members.includes(b.id));
    return `<div class="pscroll"><div class="mlist"><button class="btn madd">${ic('user-plus', 'sm')}邀请助手</button>${ids.map((id) => memberItem(id)).join('')}</div>
      ${others.length ? `<div class="msec-h">其他助手 · @ 后自动邀请</div><div class="mlist">${others.map((b) => memberItem(b.id, true)).join('')}</div>` : ''}</div>`;
  }
  function memberItem(id, other) {
    const b = bots[id], open = !!S.members[id];
    const l2 = b.coordinator ? '待命 · 本机 · Codex CLI（自动）' : `${b.stateText} · ${b.role}`;
    const ts = { deploy: ['#22', '#23'], verify: ['#24', '#26'], db: ['#21'], docs: ['#25'] }[id];
    const detail = open ? `<div class="mdetail">
        <dl class="mkv"><dt>位置</dt><dd>${route(b)}</dd>${b.dir ? `<dt>目录</dt><dd class="mono">${esc(b.dir)}</dd>` : ''}<dt>CLI</dt><dd>${esc(b.cli)} · ${esc(b.model)}</dd>${ts && !other ? `<dt>本会话</dt><dd>${ts.length} 项任务 · ${ts.join(' ')}</dd>` : ''}</dl>
        ${b.desc ? `<p class="desc">${esc(b.desc)}</p>` : ''}
        <div class="acts"><button class="btn xs">${ic('message-square', 'xs')}私聊</button><button class="btn xs" data-act="mention" data-v="${esc(b.name)}">${ic('at-sign', 'xs')}提及</button><button class="btn xs">${ic('square-terminal', 'xs')}在终端中打开</button>${b.coordinator ? '' : `<button class="btn xs ghost">${other ? '邀请到会话' : '移出会话'}</button>`}</div>
      </div>` : '';
    return `<div class="mitem${open ? ' open' : ''}"><div class="mrow" data-act="member" data-bot="${id}" role="button" aria-expanded="${open}">${av(id, 28, { pres: true })}<div class="mb"><div class="l1">${esc(b.name)}</div><div class="l2${b.state === 'waiting' ? ' caution' : ''}">${esc(l2)}</div></div>${ic('chevron-right', 'chev')}</div>${detail}</div>`;
  }
  function detailTab() {
    if (!S.sel) return `<div class="empty"><div class="ic">${ic('scan-eye')}</div><strong>没有选中的任务或助手</strong><span>点击任务、调用图节点或助手名查看详情</span></div>`;
    return S.sel.kind === 'task' ? taskDetail(S.sel.id) : botDetail(S.sel.id);
  }
  const SESS = { 21: 'b7e2c1d0-…-4f9a', 22: '0199f3a2-…-c41e', 23: '—', 25: '6a1d0e77-…-90b2', 26: 'ses_01JF8Q2N…7KD2', 30: '0199f7c4-…-2be8' };
  const TASK_AVATARS = {
    code: ['代码', 'square-terminal', 'indigo'], review: ['检查', 'search', 'teal'],
    document: ['文档', 'file-text', 'violet'], tool: ['工具', 'wrench', 'coral']
  };
  function taskAvatar(task, size) {
    if (task.avatarImage) return `<span class="av s${size} custom-task-avatar"><img src="${esc(task.avatarImage)}" alt="自定义任务头像"></span>`;
    const preset = TASK_AVATARS[task.avatar];
    if (!preset) return av(task.owner, size);
    return `<span class="av s${size}" data-tone="${preset[2]}" title="${preset[0]}">${ic(preset[1], 'sm')}</span>`;
  }
  function takeoverButton(task, cls) {
    const session = SESS[task.id] && SESS[task.id] !== '—';
    const label = S.takeovers.has(task.id) ? '取消等待接管' : task.status === 'running' ? '结束后在终端接管' : '在终端中接管';
    return `<button class="${cls}" data-act="task-takeover" data-task="${task.id}" ${session ? '' : 'disabled title="没有可恢复的原生会话"'}>${ic('square-terminal', 'sm')}${label}</button>`;
  }
  function taskDetail(id) {
    const t = T(id), b = bots[t.owner], w = D.work[id];
    const caller = t.caller === 'coord' ? `${av('coord', 16)}主助手` : t.caller === 'me' ? `${av('me', 16)}你` : `${av(t.caller, 16)}${esc(bots[t.caller].name)}，转派自 <button class="tchip" data-act="open-task" data-task="${t.parent}"><span class="id">#${t.parent}</span></button>`;
    const live = t.status === 'running' || t.status === 'waiting';
    const time = t.start ? `${t.start} 开始 · ${live ? '已用' : '用时'} ${t.elapsed}` : t.status === 'queued' ? `尚未开始 · ${esc(t.dep)}` : `用时 ${t.elapsed}`;
    const tabs = [['activity', '动态'], ['reply', '回复'], ['req', '请求'], ['log', 'CLI 日志']];
    const description = t.detail || t.report;
    return `<div class="dhead"><button class="icon-btn" data-act="detail-back" title="返回任务列表">${ic('chevron-left')}</button><div class="ttl" ${preview(t.title)}>${st(t.status, false)}<span class="id">#${t.id}</span><span class="tx">${esc(t.title)}</span></div><span class="sp"></span>${live ? `<button class="icon-btn" title="停止">${ic('circle-stop')}</button>` : `<button class="icon-btn" title="重试" data-act="retry-task" data-task="${id}">${ic('rotate-ccw')}</button>`}<button class="icon-btn" title="更多：复制任务 ID、改派、在终端中打开">${ic('ellipsis')}</button></div>
      <dl class="dmeta">
        <dt>状态</dt><dd>${st(t.status)}${description ? `<span class="muted detail-status">${esc(description)}</span>` : ''}</dd>
        <dt>负责</dt><dd><span class="detail-owner">${taskAvatar(t, 16)}<span>${esc(b.name)}</span></span><button class="linkbtn" data-act="task-avatar-menu" data-task="${id}">更换头像</button></dd>
        <dt>发起</dt><dd>${caller}</dd>
        <dt>任务目录</dt><dd class="mono">${esc(t.location || fullTaskLocation(b))}</dd>
        <dt>启动目录</dt><dd class="mono">${esc(t.cliDir || b.dir)}</dd>
        <dt>模型</dt><dd>${esc(b.cli)} · ${esc(b.model)}<span class="muted">助手默认</span></dd>
        <dt>时间</dt><dd>${time}</dd>
        ${SESS[id] && SESS[id] !== '—' ? `<dt>会话</dt><dd class="mono">${SESS[id]}<button class="icon-btn copy" title="复制原生会话 ID">${ic('copy', 'xs')}</button></dd>` : ''}
      </dl>
      <div class="dtabs" role="tablist">${tabs.map(([k, l]) => `<button role="tab" data-act="dtab" data-v="${k}" aria-selected="${S.dtab === k}">${l}</button>`).join('')}</div>
      <div class="dbody">${detailBody(t, w)}</div>
      <div class="dfoot">${takeoverButton(t, 'btn')}<button class="btn ghost">${ic('folder-open', 'sm')}打开目录</button><span class="sp"></span><button class="icon-btn" title="复制任务 ID">${ic('copy')}</button>${S.takeovers.has(id) ? '<small class="takeover-note">当前任务继续运行。退出后打开原生会话。</small>' : ''}</div>`;
  }
  function detailBody(t, w) {
    if (S.dtab === 'activity') {
      if (!w) return `<div class="dempty">${t.status === 'queued' ? '任务开始后，这里实时显示命令、文件修改和工具调用。' : '没有记录到动态。'}</div>`;
      const lines = w.all || w.lines;
      if (t.status === 'interrupted' && t.detail) {
        return wlines([
          ...lines.map((line) => line.st === 'run' ? { ...line, st: 'interrupted' } : line),
          { time: '09:19:23', k: 'note', text: t.detail, st: 'interrupted' }
        ], true);
      }
      const sample = { st: 'run', k: 'cmd', time: '09:17:12', dur: '1.2 秒', text: '正在核对镜像摘要并记录验收结果\nregistry.example.test/shop/api@sha256:8ffe9c3912ea79c84080c942710afba6972e99097af083c91e5e328c69d43d4b' };
      return wlines(t.id === 26 ? [sample, ...lines] : lines, true);
    }
    if (S.dtab === 'reply') {
      return t.status === 'done' ? `<div class="dtext"><p>${esc((t.report || '').replace('助手报告：已完成 · ', ''))}。</p></div>` : `<div class="dempty">任务结束后显示助手的回复（Markdown）。</div>`;
    }
    if (S.dtab === 'req') {
      const req = t.id === 26 ? '扫描镜像的高危漏洞，结果写回任务板。\n\n产出：registry.example.test/shop/api:0.2.2\n证据：推送摘要 sha256:9f2c…e41a\n待办：发现高危漏洞时阻断发布' : t.title;
      return `<div class="dtext"><pre>${esc(req)}</pre><p class="muted">随任务发送的任务板快照：6 项 · 1.8 KiB</p></div>`;
    }
    const log = t.id === 26
      ? '[09:17:31] opencode run --session ses_01JF8Q2N…7KD2 --model lab/reviewer\n[09:17:33] $ trivy --version\nVersion: 0.58.1\n[09:17:34] $ trivy image --severity HIGH,CRITICAL registry.example.test/shop/api:0.2.2\n2026-12-07T09:17:52Z  INFO  Downloading vulnerability DB…  54.2 MiB\n2026-12-07T09:18:05Z  INFO  Detected OS: debian 12.8\n2026-12-07T09:18:12Z  INFO  Number of OS packages: 143'
      : '（原型只为 #26 准备了 CLI 日志）';
    return `<pre class="dlog">${esc(log)}</pre>`;
  }
  function botDetail(id) {
    const b = bots[id];
    const hist = id === 'opsdev' ? dmTasks : tasks.filter((t) => t.owner === id);
    const waiting = b.state === 'waiting';
    return `<div class="pscroll">
        <div class="prof">${av(id, 40, { pres: true })}<div class="pb"><div class="nm">${esc(b.name)}</div><div class="rl">${esc(b.role)}</div></div>
          <div class="stt${waiting ? ' caution' : ''}">${waiting ? st('waiting', false) : b.state === 'working' ? st('running', false) : ''}<span class="ellipsis">${esc(b.stateText)}</span>${waiting ? `<span class="sp"></span><button class="linkbtn" data-act="goto-ask">去处理</button>` : ''}</div></div>
        <div class="psec"><h4>执行位置</h4>${route(b)}<div class="pdir mono">${esc(b.dir || '')}</div></div>
        <div class="psec"><h4>CLI 与模型</h4><p>${esc(b.cli)} · ${esc(b.model)}</p></div>
        ${b.desc ? `<div class="psec"><h4>简介<span class="sp"></span><button class="linkbtn">编辑</button></h4><p>${esc(b.desc)}</p></div>` : ''}
        <div class="psec"><h4>本周</h4><div class="stats"><div><b>12</b><span>任务</span></div><div><b>11</b><span>完成</span></div><div><b>4:10</b><span>平均用时</span></div></div></div>
        <div class="psec"><h4>历史任务<span class="sp"></span><span class="seg-ctl sm"><button aria-pressed="false">本会话</button><button aria-pressed="true">所有会话</button></span></h4>
          ${hist.map((t) => `<div class="hrow" data-act="open-task" data-task="${t.id}">${st(t.status, false)}<span class="tx">#${t.id} ${esc(t.title)}</span><span class="tm">${t.elapsed || ''}</span><span class="sub">${esc(t.conv || featuredConversation.title)}</span></div>`).join('')}</div>
      </div>
      <div class="dfoot">${SCENE === 'dm' ? '' : `<button class="btn">${ic('message-square', 'sm')}私聊</button>`}<button class="btn ghost" data-act="assistant-edit" data-bot="${id}">${ic('square-pen', 'sm')}编辑助手</button><span class="sp"></span><button class="btn ghost">${ic('square-terminal', 'sm')}在终端中打开</button></div>`;
  }

  /* ---------- 调用图：横向分层，节点紧凑（面板 ≥ 480px 时显示标题） ---------- */
  function drawGraph(body) {
    const canvas = $('.gcanvas', body);
    if (!canvas) return;
    const wide = body.dataset.graph === 'wide' || body.clientWidth >= 470;
    const NW = wide ? 184 : 70, NH = 26, RG = wide ? 8 : 6, C = 26, pad = wide ? 10 : 8;
    const gA = wide ? 30 : 20, gB = wide ? 40 : 24, gC = wide ? 44 : 30;
    const x0 = pad, x1 = x0 + C + gA, x2 = x1 + C + gB, x3 = x2 + NW + gC;
    const roots = tasks.filter((t) => t.caller === 'coord');
    const hasKids = (t) => tasks.some((c) => c.parent === t.id);
    const order = roots.filter(hasKids).concat(roots.filter((t) => !hasKids(t)));
    const pos = {};
    order.forEach((t, i) => (pos[t.id] = { x: x2, y: pad + i * (NH + RG), row: i }));
    order.forEach((t) => tasks.filter((c) => c.parent === t.id).forEach((c, j) => (pos[c.id] = { x: x3, y: pos[t.id].y + j * (NH + RG), row: pos[t.id].row + j })));
    const rowsH = order.length * (NH + RG) - RG;
    const cy = pad + rowsH / 2, Wd = x3 + NW + pad, Ht = pad * 2 + rowsH;
    const cls = (t) => (t.status === 'running' ? ' run' : t.status === 'waiting' ? ' wait' : '');
    const e = [`<path class="ge" d="M${x0 + C} ${cy}H${x1}"/>`];
    order.forEach((t) => { const ty = pos[t.id].y + NH / 2; e.push(`<path class="ge${cls(t)}" d="M${x1 + C} ${cy}C${x1 + C + gB * 0.6} ${cy} ${x2 - gB * 0.6} ${ty} ${x2} ${ty}"/>`); });
    tasks.filter((c) => c.parent && pos[c.parent]).forEach((c) => {
      const a = pos[c.parent], b = pos[c.id], ay = a.y + NH / 2, by = b.y + NH / 2;
      e.push(`<path class="ge${cls(c)}" d="M${a.x + NW} ${ay}C${a.x + NW + gC / 2} ${ay} ${b.x - gC / 2} ${by} ${b.x} ${by}"/>`);
    });
    tasks.filter((t) => t.deps).forEach((t) => t.deps.forEach((d) => {
      const a = pos[d], b = pos[t.id];
      if (!a || !b) return;
      const bulge = 8 + Math.abs(b.row - a.row) * 4, xr = a.x + NW, ay = a.y + NH / 2 + 5, by = b.y + NH / 2 - 5;
      e.push(`<path class="ge dep" marker-end="url(#garrow)" d="M${xr} ${ay}C${xr + bulge} ${ay} ${xr + bulge} ${by} ${xr + 2} ${by}"/>`);
    }));
    const nodes = [`<span class="gnode circle" style="left:${x0}px;top:${cy - C / 2}px" title="你">${av('me', 24)}</span>`, `<span class="gnode circle" style="left:${x1}px;top:${cy - C / 2}px" title="主助手">${av('coord', 24)}</span>`];
    for (const t of tasks) {
      const p = pos[t.id];
      if (!p) continue;
      const sel = S.sel && S.sel.kind === 'task' && S.sel.id === t.id;
      nodes.push(`<button class="gnode ${t.status}${sel ? ' sel' : ''}" data-act="open-task" data-task="${t.id}" style="left:${p.x}px;top:${p.y}px;width:${NW}px" title="#${t.id} ${esc(t.title)} · ${esc(bots[t.owner].name)} · ${ST[t.status][1]}">${taskAvatar(t, 18)}<span class="id">#${t.id}</span>${wide ? `<span class="nm">${esc(t.title)}</span>` : ''}${st(t.status, false)}</button>`);
    }
    canvas.style.width = Wd + 'px';
    canvas.style.height = Ht + 'px';
    canvas.dataset.w = Wd;
    canvas.dataset.h = Ht;
    canvas.innerHTML = `<svg width="${Wd}" height="${Ht}" viewBox="0 0 ${Wd} ${Ht}" aria-hidden="true"><defs><marker id="garrow" viewBox="0 0 6 6" refX="5" refY="3" markerWidth="5" markerHeight="5" orient="auto"><path d="M0 0L6 3L0 6z" fill="var(--muted)"/></marker></defs>${e.join('')}</svg>${nodes.join('')}`;
    fitGraph(body);
  }
  function fitGraph(body) {
    const canvas = $('.gcanvas', body);
    if (!canvas || !canvas.dataset.w) return;
    const bw = body.clientWidth, bh = body.clientHeight, gw = +canvas.dataset.w, gh = +canvas.dataset.h;
    const fit = Math.min(1, (bw - 8) / gw, (bh - 8) / gh);
    const z = S.zoom ? clamp(S.zoom, 0.5, 2) : fit;
    canvas.style.transform = `translate(${Math.round((bw - gw * z) / 2 + S.pan.x)}px, ${Math.round((bh - gh * z) / 2 + S.pan.y)}px) scale(${z})`;
    canvas.dataset.z = z;
  }
  function renderGfull() {
    let el = $('#gfull');
    if (!S.gfull) { if (el) el.remove(); return; }
    if (!el) { el = document.createElement('div'); el.id = 'gfull'; el.className = 'gfull'; $('#flow').appendChild(el); }
    el.innerHTML = `<div class="gfull-h">${ic('workflow', 'sm')}<b>调用图 · 第 3 轮</b><span class="muted">实线派工 · 虚线依赖 · 双击节点折叠子树</span><span class="sp"></span><button class="btn xs ghost" data-act="gfull-close">${ic('shrink', 'xs')}返回协作流<kbd>Esc</kbd></button></div><div class="gbody" data-graph="wide"><div class="gcanvas"></div>${gzoom()}</div>`;
    drawGraph($('.gbody', el));
  }

  /* ---------- 右侧图标栏 ---------- */
  function renderPrail() {
    const el = $('#prail');
    if (S.L.right !== 'rail') { el.innerHTML = ''; return; }
    const cur = S.panelOverlay ? S.tab : null;
    const items = [['tasks', 'list-checks', '任务'], ['members', 'users', '成员']].concat(S.sel ? [['detail', 'scan-eye', '详情']] : []);
    el.innerHTML = items.map(([k, i, l]) => `<button class="rail-btn" data-act="prail" data-tab="${k}" aria-pressed="${cur === k}" title="${l}">${ic(i)}${k === 'tasks' && waits.length ? `<span class="num-badge">${waits.length}</span>` : ''}</button>`).join('');
  }

  /* ============ 浮层：会话表单、放大 ============ */
  function directoryField(directory = '', isProject = false, label) {
    return `<div><label class="fl" for="room-directory">${label || (isProject ? '项目文件夹' : '工作目录<small>可选</small>')}</label>
      <div class="room-path"><label class="field lg mono"><input id="room-directory" placeholder="${isProject ? '当前运行环境中的绝对路径' : '留空时使用临时目录'}" value="${esc(directory)}" aria-describedby="room-directory-error" ${isProject ? 'required' : ''}></label><button class="btn" data-act="room-browse">浏览…</button></div>
      <div id="room-directory-error" class="hint danger-text" role="alert" hidden>请输入当前运行环境中的绝对路径。</div></div>`;
  }

  function projectContext(p = project()) {
    return `<div class="project-context">${ic('folder', 'sm')}<div><strong>${esc(p.name)}</strong>${p.directory ? `<small class="mono">${esc(p.environment)} · ${esc(p.directory)}</small>` : ''}</div></div>`;
  }

  function conversationFields(current = {}, p = project()) {
    return `${p.directory ? '' : directoryField(current.directory)}
      <div><label class="fl" for="room-prompt">默认提示词<small>可选</small></label><textarea class="ta" id="room-prompt" placeholder="例如：先列出步骤，再按优先级说明风险。" aria-describedby="room-prompt-hint">${esc(current.prompt || '')}</textarea>
      <div id="room-prompt-hint" class="hint">应用于当前会话。留空时使用主助手的内置指令。</div></div>`;
  }

  function projectDialog() {
    return `<div class="dialog ng room-settings" role="dialog" aria-modal="true" aria-labelledby="project-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="project-title">添加项目</div></div><button class="icon-btn" data-act="dlg-close" title="关闭 (Esc)">${ic('x')}</button></div>
      <div class="dlg-body">
        <div><label class="fl" for="project-name">项目名称<small>可留空，使用文件夹名</small></label><label class="field lg"><input id="project-name" placeholder="例如：shop-api"></label></div>
        <div><label class="fl" for="room-environment">运行位置</label><select class="field lg" id="room-environment">${projectEnvironments.map((env) => `<option${P.get('environment') === 'ssh' && env === 'SSH · db-staging' ? ' selected' : ''}>${esc(env)}</option>`).join('')}</select></div>
        ${directoryField('', true)}
      </div>
      <div class="dlg-foot"><span class="sp"></span><button class="btn" data-act="dlg-close">取消</button><button class="btn primary" data-act="project-save">添加项目</button></div>
    </div>`;
  }

  function mappingDialog() {
    const p = project(S.mappingProject);
    const environments = projectEnvironments.filter((env) => env !== p.environment);
    const selected = environments.find((env) => p.mappings?.[env]) || environments[0];
    const directory = directoryField(p.mappings?.[selected] || '', true, '目标项目根目录');
    return `<div class="dialog ng room-settings" role="dialog" aria-modal="true" aria-labelledby="mapping-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="mapping-title">工作目录映射</div></div><button class="icon-btn" data-act="dlg-close" title="关闭 (Esc)">${ic('x')}</button></div>
      <div class="dlg-body">
        ${projectContext(p)}
        <div><label class="fl" for="room-environment">执行环境</label><select class="field lg" id="room-environment">${environments.map((env) => `<option${env === selected ? ' selected' : ''}>${esc(env)}</option>`).join('')}</select></div>
        ${directory}
        <div class="hint">助手从这里读取项目文件。请确认目标端已有所需项目和证据。</div>
      </div>
      <div class="dlg-foot"><button class="btn ghost" data-act="mapping-clear"${p.mappings?.[selected] ? '' : ' hidden'}>清除映射</button><span class="sp"></span><button class="btn" data-act="dlg-close">取消</button><button class="btn primary" data-act="mapping-save">保存</button></div>
    </div>`;
  }

  function openMappingDialog(projectId, environment) {
    S.mappingProject = projectId;
    S.dlg = 'mapping';
    renderLayer();
    const select = $('#room-environment');
    if (environment && Array.from(select.options).some((option) => option.value === environment)) {
      select.value = environment;
      updateMappingDirectory();
    }
    select.focus();
  }

  function updateMappingDirectory() {
    const existing = project(S.mappingProject).mappings?.[$('#room-environment').value];
    $('#room-directory').value = existing || '';
    $('#room-directory-error').hidden = true;
    $('[data-act="mapping-clear"]').hidden = !existing;
  }

  function memberChoice(b, selected) {
    return `
      <div class="mpick-row" role="checkbox" aria-label="${esc(b.name)}" data-bot="${b.id}" aria-checked="${selected}" tabindex="0">
        <span class="check" aria-checked="${selected}"></span>${av(b.id, 28, { pres: true })}<div class="mb">
        <div class="l1">${esc(b.name)}<span class="state${b.state === 'waiting' ? ' caution-text' : ''}">${esc(b.stateText)}</span></div>
        <div class="l2">${esc(b.role)}</div></div><span class="where">${esc(b.where)}</span>
      </div>`;
  }
  function newDialog() {
    const p = project(S.newProject);
    const visible = availableBots(p.id).filter((b) => !b.coordinator && !b.hidden);
    const selected = visible.filter((b) => S.newMembers === null || S.newMembers.includes(b.id));
    const rows = visible.map((b) => memberChoice(b, selected.includes(b))).join('');
    return `<div class="dialog ng" role="dialog" aria-modal="true" aria-labelledby="ng-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="ng-title">新建协作会话</div><div class="dlg-desc">${S.newMembers === null ? '主助手只在会话成员之间派工。发送时 @ 其他助手会自动邀请。' : '已复制原会话的可见成员，可继续调整。新会话不带入消息和任务。'}</div></div><button class="icon-btn" data-act="dlg-close" title="关闭 (Esc)">${ic('x')}</button></div>
      <div class="dlg-body">
        ${projectContext(p)}
        <div><label class="fl" for="room-title">标题<small>可留空，使用「新会话」</small></label><label class="field lg"><input id="room-title" placeholder="例如：准备下一版发布"></label></div>
        <div><div class="fl">主助手<small>负责拆解、分派和汇总</small></div>
          <div class="${p.directory ? '' : 'row2'}">${p.directory ? '' : '<select class="field lg" id="room-environment" aria-label="主助手运行位置"><option>本机</option><option>WSL · Ubuntu</option></select>'}<select class="field lg" id="room-cli" aria-label="主助手 CLI"><option>自动选择 CLI</option><option>Codex CLI</option><option>Claude Code</option></select></div></div>
        ${conversationFields({}, p)}
        <div><div class="fl">成员<small>已选 <span id="room-member-count">${selected.length}</span> 位 · 仅显示未隐藏的助手</small></div>
          <div class="mpick"><label class="field">${ic('search', 'sm')}<input id="room-member-filter" placeholder="搜索助手、角色或主机"></label><div class="mpick-list">${rows}</div>
            <div class="mpick-foot"><button class="btn ghost xs" data-act="assistant-new">${ic('user-plus', 'xs')}新建助手</button></div>
          </div></div>
      </div>
      <div class="dlg-foot"><span class="sp"></span><button class="btn" data-act="dlg-close">取消</button><button class="btn primary" data-act="room-create">创建会话</button></div>
    </div>`;
  }

  function settingsDialog() {
    return `<div class="dialog ng room-settings" role="dialog" aria-modal="true" aria-labelledby="settings-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="settings-title">会话设置</div></div><button class="icon-btn" data-act="dlg-close" title="关闭 (Esc)">${ic('x')}</button></div>
      <div class="dlg-body">${projectContext()}${conversationFields(room())}</div>
      <div class="dlg-foot"><span class="sp"></span><button class="btn" data-act="dlg-close">取消</button><button class="btn primary" data-act="room-save">保存</button></div>
    </div>`;
  }

  const avatarPicture = (src, alt) => `<img class="identity-picture" src="${esc(src)}" alt="${esc(alt)}">`;
  const ASSISTANT_COLORS = { indigo: '靛', violet: '紫', teal: '青绿', sand: '沙', coral: '珊瑚', slate: '石板' };
  function assistantAvatarPreview() {
    const draft = S.assistantDraft;
    return `<span class="av s40" data-tone="${esc(draft.tone || 'indigo')}">${draft.avatarImage ? avatarPicture(draft.avatarImage, '助手头像预览') : esc(Array.from(draft.name.trim())[0] || '助')}</span>`;
  }

  function validProjectSubdirectory(directory) {
    const path = directory.trim();
    return Boolean(path && !/^(?:[\\/]|[a-z]:|~)/i.test(path) && !path.split(/[\\/]/).includes('..'));
  }

  const formProject = () => project(S.parentRoom ? S.newProject : S.project);
  function assistantTargetHint() {
    const { directoryMode, where, subdir } = S.assistantDraft;
    const p = formProject();
    const environment = where === '本机' || where.startsWith('WSL · ') ? where : 'SSH · ' + where;
    const root = p.environment === environment ? p.directory : p.mappings?.[environment];
    return directoryMode === 'coordinate' ? '仅协调，无需映射项目目录。'
      : !p.directory ? '默认项目未设置工作目录时沿用助手目录。'
      : root ? `任务目录 · ${root}${directoryMode === 'subdir' ? '/' + (subdir || '') : ''}` : '当前项目尚未为此执行环境配置工作目录映射。';
  }
  function assistantDirectoryField() {
    const { dir, directoryMode } = S.assistantDraft;
    const subdirectory = directoryMode === 'subdir' ? `<div>
      <label class="fl" for="assistant-subdir">项目内相对路径</label>
      <label class="field lg mono"><input id="assistant-subdir" name="subdir" value="${esc(S.assistantDraft.subdir || '')}" placeholder="例如 operators/cummin" aria-describedby="assistant-dir-error"></label>
      <div id="assistant-dir-error" class="hint danger-text" role="alert" hidden>请输入项目内的相对路径。</div>
    </div>` : '';
    return `${subdirectory}<div>
      <label class="fl" for="assistant-dir">助手目录（CLI 启动目录）</label>
      <div class="room-path">
        <label class="field lg mono"><input id="assistant-dir" name="dir" value="${esc(dir || '')}" placeholder="当前用户主目录" readonly></label>
        <button class="btn" data-act="room-browse" data-directory-input="assistant-dir">浏览…</button>
      </div>
      <div class="hint">CLI 始终从助手目录启动，读取 BOT.md 和技能。任务目标通过提示词告知助手。</div>
      <div class="hint" id="assistant-path-hint">${esc(assistantTargetHint())}</div>
    </div>`;
  }

  function assistantAccessField() {
    const draft = S.assistantDraft;
    const supportsReadOnly = /^codex(?: cli)?$/i.test(draft.cli.trim());
    return `<label class="fl" for="assistant-access">执行权限</label><select class="field lg" id="assistant-access" name="access">${Object.entries(accessModes).map(([mode, label]) =>
      `<option value="${mode}"${mode === draft.access ? ' selected' : ''}${mode === 'readOnly' && !supportsReadOnly ? ' disabled' : ''}>${label}</option>`).join('')}</select>`;
  }
  function assistantScopeField() {
    const option = (id, icon, label, detail) => {
      const checked = (S.assistantDraft.projectId || '') === id;
      return `<button type="button" aria-pressed="${checked}" data-act="assistant-scope" data-project="${id}" title="${esc(detail)}">
        ${ic(icon)}<span><b>${label}</b><small>${esc(detail)}</small></span>${checked ? ic('check', 'sm') : ''}
      </button>`;
    };
    return `<div class="fl">可见范围</div>
      <div class="assistant-scope row2" role="group" aria-label="可见范围">
        ${option('', 'globe', '全局可见', '所有项目')}
        ${option(formProject().id, 'folder', '项目可见', formProject().name)}
      </div>
      <div class="hint">${S.assistantDraft.projectId ? '其他项目保留历史记录，无法再邀请或派工。' : '所有项目都可以邀请、提及和私聊此助手。'}</div>`;
  }

  function assistantFormDialog() {
    const draft = S.assistantDraft;
    const title = draft.id ? '编辑助手' : '新建助手';
    const field = (id, label, value, placeholder = '') => `<div><label class="fl" for="assistant-${id}">${label}</label><label class="field lg"><input id="assistant-${id}" name="${id}" value="${esc(value || '')}" placeholder="${placeholder}"></label></div>`;
    const select = (id, label, values) => `<div><label class="fl" for="assistant-${id}">${label}</label><select class="field lg" id="assistant-${id}" name="${id}">${[...new Set([draft[id], ...values])].map((v) => `<option>${esc(v)}</option>`).join('')}</select></div>`;
    return `<div class="dialog ng assistant-form" role="dialog" aria-modal="true" aria-labelledby="assistant-form-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="assistant-form-title">${title}</div></div><button class="icon-btn" data-act="dlg-close" title="关闭 (Esc)">${ic('x')}</button></div>
      <div class="dlg-body assistant-fields">
        <section>
          <h3>${ic('user-round')}助手资料</h3>
          <div><div class="assistant-avatar-actions"><div data-assistant-avatar>${assistantAvatarPreview()}</div>
            <button class="btn" data-act="assistant-avatar-file">${ic('folder-open', 'sm')}选择图片…</button>
            <button class="btn" data-act="assistant-avatar-reset" ${draft.avatarImage ? '' : 'hidden'}>恢复默认头像</button>
            <select class="field" id="assistant-tone" name="tone" aria-label="默认头像颜色" ${draft.avatarImage ? 'hidden' : ''}>
              ${Object.entries({ '': '按名称分配', ...ASSISTANT_COLORS }).map(([key, value]) => `<option value="${key}" ${draft.tone === key ? 'selected' : ''}>${value}</option>`).join('')}
            </select>
          </div><div class="hint">PNG、JPG 或 WebP，最多 8 MiB。</div></div>
          ${field('name', '助手名称', draft.name, '例如 部署助手')}
          ${field('role', '角色', draft.role, '例如 发布验证')}
          <div id="assistant-scope">${assistantScopeField()}</div>
          <div><label class="fl" for="assistant-desc">简介<small>可选</small></label>
            <textarea id="assistant-desc" class="ta" name="desc" placeholder="这个助手适合处理哪些工作？">${esc(draft.desc || '')}</textarea>
            ${draft.id ? '' : '<div class="hint">留空时优先从助手目录的 BOT.md 生成简介。</div>'}
          </div>
        </section>
        <section>
          <h3>${ic('square-terminal')}运行配置</h3>
          <div class="row2">
            ${select('where', '运行环境', ['本机', 'WSL · Ubuntu', 'db-staging', 'npu-01'])}
            <div><label class="fl" for="assistant-directory-mode">任务目标</label><select class="field lg" id="assistant-directory-mode" name="directoryMode">${Object.entries(directoryModes).map(([mode, label]) => `<option value="${mode}"${mode === draft.directoryMode ? ' selected' : ''}>${label}</option>`).join('')}</select></div>
          </div>
          <div id="assistant-directory-field">${assistantDirectoryField()}</div>
          <div class="row2">
            ${select('cli', 'CLI', ['Codex CLI', 'Claude Code', 'OpenCode', 'Pi', 'DeepSeek Harness', '自定义'])}
            <div id="assistant-access-field">${assistantAccessField()}</div>
          </div>
          ${field('executable', 'CLI 可执行文件', draft.executable, '留空使用默认程序')}
          <div><label class="fl" for="assistant-model">默认模型</label><div class="room-path">
            <label class="field lg"><input id="assistant-model" name="model" value="${esc(draft.model || '')}" placeholder="留空沿用 CLI 默认模型"></label>
            <button class="btn" data-act="assistant-models">选择模型…</button>
          </div></div>
        </section>
      </div>
      <div class="dlg-foot"><span class="sp"></span><button class="btn" data-act="dlg-close">取消</button><button class="btn primary" data-act="assistant-save" ${draft.name.trim() ? '' : 'disabled'}>${draft.id ? '保存' : '创建助手'}</button></div>
    </div>`;
  }

  function openAssistantForm(id, sample = false) {
    closeMenu();
    S.parentRoom = S.dlg === 'new' ? $('#layer .dialog') : null;
    S.assistantDraft = id ? { directoryMode: 'project', access: 'default', ...bots[id], dir: bots[id].cliDir || (bots[id].kind === 'local' ? `D:\\Bots\\${id}` : `/home/dev/bots/${id}`) } : {
      name: '', role: '', where: formProject().environment?.replace(/^SSH · /, '') || '本机', dir: '', directoryMode: 'project', cli: 'Codex CLI', model: '', access: 'default', tone: '', desc: ''
    };
    if (sample && id === 'opsdev') S.assistantDraft.avatarImage = '../icon/archive/captain-cap.png';
    S.dlg = 'assistant';
    renderLayer();
  }

  function updateAssistantPreview() {
    $$('[data-assistant-avatar]').forEach((el) => { el.innerHTML = assistantAvatarPreview(); });
    $('#assistant-tone').hidden = !!S.assistantDraft.avatarImage;
    $('[data-act="assistant-avatar-reset"]').hidden = !S.assistantDraft.avatarImage;
    $('[data-act="assistant-save"]').disabled = !S.assistantDraft.name.trim();
  }

  function revokeAvatar(src) { if (src?.startsWith('blob:')) URL.revokeObjectURL(src); }
  function updateAssistantAvatar(src) {
    const draft = S.assistantDraft;
    if (draft.avatarImage !== bots[draft.id]?.avatarImage) revokeAvatar(draft.avatarImage);
    draft.avatarImage = src;
    updateAssistantPreview();
  }

  function closeForm() {
    const draft = S.assistantDraft;
    if (S.dlg === 'assistant' && draft.avatarImage !== bots[draft.id]?.avatarImage) revokeAvatar(draft.avatarImage);
    S.assistantDraft = null;
    if (S.parentRoom) {
      $('#layer').replaceChildren(S.parentRoom);
      $('#layer').dataset.form = S.dlg = 'new';
      S.parentRoom = null;
      return;
    }
    S.dlg = null;
    renderLayer();
  }

  function pickAvatarImage(apply) {
    const input = document.createElement('input');
    input.type = 'file';
    input.accept = 'image/png,image/jpeg,image/webp';
    input.addEventListener('change', () => {
      const file = input.files[0];
      if (!file) return;
      if (!input.accept.split(',').includes(file.type) || file.size > 8 * 1024 * 1024) {
        toast('请选择 8 MiB 以内的 PNG、JPG 或 WebP 图片。');
        return;
      }
      const url = URL.createObjectURL(file);
      const image = new Image();
      image.onload = () => apply(url);
      image.onerror = () => { revokeAvatar(url); toast('无法读取头像图片。'); };
      image.src = url;
    }, { once: true });
    input.click();
  }

  function roomDirectoryPicker(trigger) {
    const input = $('#' + (trigger.dataset.directoryInput || 'room-directory'));
    const assistantEnvironment = S.assistantDraft?.where;
    const environment = $('#room-environment')?.value
      || (assistantEnvironment && assistantEnvironment !== '本机' && !assistantEnvironment.startsWith('WSL') ? 'SSH · ' + assistantEnvironment : assistantEnvironment)
      || room().environment || '本机';
    const paths = environment === '本机' ? ['C:\\Projects', 'C:\\Projects\\shop-api', 'C:\\Projects\\CapTerm']
      : environment.startsWith('SSH') ? ['/srv', '/srv/shop-api', '/opt/shop/migrations']
        : ['/home/dev/projects', '/home/dev/projects/shop-api', '/home/dev/projects/capterm'];
    const current = input.value.trim() || paths[0];
    S.directoryPicker = { input, trigger };
    $('.ng', $('#layer')).inert = true;
    $('#layer').insertAdjacentHTML('beforeend', `<div class="room-picker-layer"><div class="dialog room-picker ng" role="dialog" aria-modal="true" aria-labelledby="room-picker-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="room-picker-title">选择工作目录</div></div><button class="icon-btn" data-act="room-browse-close" title="关闭 (Esc)">${ic('x')}</button></div>
      <div class="dlg-body"><label class="field lg mono"><input id="room-picked-path" aria-label="当前目录" value="${esc(current)}"></label><div class="room-folder-list">${paths.map((path) => `<button class="btn ghost" data-act="room-pick-path" data-path="${esc(path)}">${ic('folder', 'sm')}${esc(path)}</button>`).join('')}</div></div>
      <div class="dlg-foot"><span class="sp"></span><button class="btn" data-act="room-browse-close">取消</button><button class="btn primary" data-act="room-browse-use">选择此目录</button></div>
    </div></div>`);
    $('#room-picked-path').focus();
  }

  function closeRoomDirectoryPicker() {
    $('.room-picker-layer').remove();
    $('.ng', $('#layer')).inert = false;
    S.directoryPicker.trigger.focus();
    S.directoryPicker = null;
  }

  function checkedDirectory(environment, p = project()) {
    const input = $('#room-directory');
    if (!input) return p.directory;
    const directory = input.value.trim();
    const isAbsolute = environment === '本机'
      ? directory.startsWith('/') || /^(?:[a-z]:[\\/]|\\\\)/i.test(directory)
      : directory.startsWith('/');
    if ((directory || input.required) && !isAbsolute) {
      $('#room-directory-error').hidden = false;
      input.focus();
      return null;
    }
    return directory;
  }

  function selectRoom(id, projectId = S.project) {
    S.file = null;
    S.pzoom = false;
    const draft = $('#cmp-input');
    if (draft && SCENE !== 'dm') S.drafts.set(S.room, draft.value);
    if (SCENE === 'dm') SCENE = 'done';
    const selected = convs.find((c) => c.id === id);
    S.project = selected?.project || projectId;
    S.openProjects.add(S.project);
    S.nsec.projects = true;
    if (selected) {
      if (selected.archived) S.archivedProjects.add(S.project);
      else S.archivedProjects.delete(S.project);
    }
    $('#composer').innerHTML = '';
    S.room = id;
    S.sel = null;
    S.tab = 'tasks';
    renderAll();
    const navTarget = selected
      ? `[data-act="conv"][data-conv="${selected.id}"]`
      : `[data-act="project-toggle"][data-project="${S.project}"]`;
    $(navTarget, $('#nav'))?.scrollIntoView({ block: 'nearest' });
    jumpLatest();
  }

  function savePrototypeProject() {
    const environment = $('#room-environment').value;
    const directory = checkedDirectory(environment);
    if (directory === null) return;
    const name = $('#project-name').value.trim() || directory.split(/[\\/]/).filter(Boolean).at(-1) || directory;
    const id = 'project-' + projects.length;
    projects.push({ id, name, environment, directory });
    S.dlg = null;
    S.search = '';
    selectRoom(null, id);
  }

  function savePrototypeMapping(clear = false) {
    const p = project(S.mappingProject);
    const environment = $('#room-environment').value;
    const directory = clear ? '' : checkedDirectory(environment, p);
    if (directory === null) return;
    p.mappings ||= {};
    if (clear) delete p.mappings[environment];
    else p.mappings[environment] = directory;
    closeForm();
    $('[data-act="project-mappings"][data-project="' + p.id + '"]')?.focus();
  }

  function savePrototypeRoom(create) {
    const p = project(create ? S.newProject : S.project);
    const environment = p.environment || $('#room-environment')?.value || room().environment || '本机';
    const directory = checkedDirectory(environment, p);
    if (directory === null) return;
    const prompt = $('#room-prompt').value;
    if (create) {
      const id = 'created-' + convs.length;
      const title = $('#room-title').value.trim() || '新会话';
      convs.unshift({ id, title, directory, prompt, project: p.id, archived: false,
        environment, cli: $('#room-cli').value,
        members: $$('.mpick-row[aria-checked="true"]').map((row) => row.dataset.bot),
        created: true, messages: [], preview: '暂无消息', time: '刚刚' });
      S.search = '';
      S.navOverlay = false;
      S.dlg = null;
      selectRoom(id);
      $('#cmp-input')?.focus();
    } else {
      Object.assign(room(), { directory, prompt });
      S.dlg = null;
      renderLayer();
      $('[data-act="room-settings"]').focus();
    }
  }
  function zoomDialog() {
    if (S.file) return `<div class="dialog pzoom" style="width:${Math.min(1120, innerWidth - 48)}px;height:${innerHeight - 96}px">${filePanel(true)}</div>`;
    const title = S.tab === 'members' ? '成员' : S.tab === 'detail' ? '详情' : '任务板 · 第 3 轮';
    const body = S.tab === 'members' && SCENE !== 'dm' ? membersTab() : S.tab === 'detail' ? detailTab() : tasksTab(true);
    return `<div class="dialog pzoom" style="width:${Math.min(1120, innerWidth - 48)}px;height:${innerHeight - 96}px"><div class="dlg-head"><div class="tt"><div class="dlg-title">${title}</div></div><button class="icon-btn" data-act="pzoom-close" title="关闭 (Esc)">${ic('x')}</button></div><div class="pzoom-body">${body}</div></div>`;
  }
  function renderLayer() {
    const layer = $('#layer');
    if (S.dlg) {
      if (layer.dataset.form === S.dlg) return;
      layer.dataset.form = S.dlg;
      layer.className = 'layer open';
      const dialog = S.dlg === 'settings' ? settingsDialog : S.dlg === 'assistant' ? assistantFormDialog
        : S.dlg === 'project' ? projectDialog : S.dlg === 'mapping' ? mappingDialog
        : S.dlg === 'composer-model' ? composerModelDialog : newDialog;
      layer.innerHTML = dialog();
      return;
    }
    delete layer.dataset.form;
    if (S.pzoom) { layer.className = 'layer open'; layer.innerHTML = zoomDialog(); $$('.gbody', layer).forEach(drawGraph); return; }
    layer.className = 'layer';
    layer.innerHTML = '';
  }

  function composerModelDialog() {
    const recipient = S.modelRecipient;
    const shared = recipient === 'multiple';
    const label = shared ? '多位助手' : recipient === 'coord' ? '主助手' : bots[recipient].name;
    const selected = composerModel(recipient);
    const catalog = shared ? [] : ['gpt-6.3-astra', 'gpt-6.2-sol', 'gpt-6.2-sol-mini', 'gpt-6.1'];
    const models = selected ? [selected, ...catalog.filter((model) => model !== selected)] : catalog;
    const item = (model, label) => `<button class="model-option" data-act="model-select" data-model="${esc(model)}" aria-pressed="${model === selected}">${model === selected ? ic('check', 'sm') : '<span></span>'}${esc(label)}</button>`;
    return `<section class="dialog model-dialog" role="dialog" aria-modal="true" aria-labelledby="model-title">
      <div class="dlg-head"><div class="tt"><div class="dlg-title" id="model-title">选择模型</div><div class="dlg-desc">${esc(label)} · 当前会话</div></div><button class="icon-btn" data-act="model-close" aria-label="关闭">${ic('x')}</button></div>
      <div class="dlg-body model-options">
        ${shared ? '' : `<div class="model-search"><input id="model-query" aria-label="搜索模型" placeholder="搜索模型名称"><button class="btn" data-act="model-refresh">刷新</button></div><div class="model-source">Codex 模型目录</div>`}
        ${item('', '使用默认模型')}
        <div class="model-catalog">${models.map((model) => item(model, model)).join('')}</div>
        <div class="model-source" id="model-empty" hidden>没有匹配的模型</div>
        <form class="model-manual" hidden><input id="model-manual" aria-label="模型标识" placeholder="输入 CLI 接受的模型标识"><button class="btn primary" type="submit">使用</button></form>
      </div>
      <div class="dlg-foot"><span class="sp"></span><button class="btn" data-act="model-manual">手动输入…</button></div>
    </section>`;
  }
  function openComposerModel() {
    closeMenu();
    const draft = $('#cmp-input');
    if (!draft || replyingToTask()) return;
    S.modelRecipient = modelRecipient(draft.value);
    S.dlg = 'composer-model';
    renderLayer();
    if (!STATIC) ($('#model-query') || $('[data-act="model-manual"]')).focus();
  }
  function closeComposerModel() {
    S.dlg = null;
    renderLayer();
    $('#cmp-input').focus();
  }
  function selectComposerModel(model) {
    const key = modelStorageKey(S.modelRecipient);
    if (model) localStorage.setItem(key, model);
    else localStorage.removeItem(key);
    updateComposerRouting($('#cmp-input').value);
    closeComposerModel();
  }

  /* ============ 菜单、提示 ============ */
  function openMenu(anchor, html, cls) {
    closeMenu();
    const m = document.createElement('div');
    m.className = 'menu' + (cls ? ' ' + cls : '');
    m.innerHTML = html;
    document.body.appendChild(m);
    const r = anchor.getBoundingClientRect(), mr = m.getBoundingClientRect();
    const above = r.top > innerHeight / 2;
    m.style.left = clamp(r.left, 8, innerWidth - mr.width - 8) + 'px';
    m.style.top = (above ? r.top - mr.height - 6 : r.bottom + 6) + 'px';
    S.menu = m;
  }
  function closeMenu() { if (S.menu) { S.menu.remove(); S.menu = null; } }
  const canArchive = (conversation) => conversation !== emptyRoom && !['running', 'waiting'].includes(conversation.status);
  const archiveAction = (conversation) => `<button data-act="archive-room" data-conv="${conversation.id}" ${canArchive(conversation) && SCENE !== 'dm' ? '' : 'disabled title="完成当前任务后可归档"'}>${ic('archive', 'sm')}归档</button>`;
  const copyRoomAction = (conversation) => `<button data-act="new" data-conv="${SCENE === 'dm' ? 'dm' : conversation.id}">${ic('copy', 'sm')}复制会话配置…</button>`;
  function assistantMenu(row, x, y) {
    const b = bots[row.dataset.bot];
    const canInvite = SCENE !== 'dm' && room() !== emptyRoom && !room().archived;
    const joined = canInvite && room().members.includes(b.id);
    const item = (action, icon, label, disabled = false) =>
      `<button data-act="${action}" data-bot="${b.id}" data-v="${esc(b.name)}" ${disabled ? 'disabled' : ''} ${action === 'assistant-remove' ? 'class="danger-text"' : ''}>${ic(icon, 'sm')}${label}</button>`;
    const groups = [
      item('bot', 'message-square', '私聊') + item('mention', 'at-sign', '提及', !canInvite)
        + item('assistant-invite', 'user-plus', joined ? '已在当前会话' : '邀请到当前会话', !canInvite || joined),
      item('assistant-edit', 'square-pen', '编辑助手') + item('assistant-summary', 'sparkle', '从助手目录生成简介')
        + item('assistant-copy', 'copy', '复制助手名称'),
      item('assistant-folder', 'square-terminal', '在终端中打开目录')
        + (b.kind === 'ssh' ? item('assistant-connect', 'plug', b.state === 'offline' ? '连接主机' : '断开主机') : ''),
      item('assistant-pin', 'pin', b.pinned ? '取消置顶' : '置顶')
        + item('assistant-hide', b.hidden ? 'eye' : 'eye-off', b.hidden ? '取消隐藏' : '隐藏'),
      item('assistant-remove', 'trash', '删除助手')
    ];
    openMenu(row, groups.join('<div class="sep"></div>'), 'assistant-menu');
    S.menu.style.left = clamp(x, 8, innerWidth - S.menu.offsetWidth - 8) + 'px';
    S.menu.style.top = clamp(y, 8, innerHeight - S.menu.offsetHeight - 8) + 'px';
  }
  function atMenu(anchor) {
    const mem = membersOf(room()).map((id) => bots[id]);
    const others = availableBots().filter((b) => !b.coordinator && !b.hidden && !room().members.includes(b.id));
    const item = (b, inv) => `<button data-act="mention" data-v="${esc(b.name)}">${av(b.id, 24, { pres: true })}<span class="am-t"><b>${esc(b.name)}</b><span>${esc(b.role)}</span></span><span class="am-s${b.state === 'waiting' ? ' caution-text' : ''}">${inv ? '发送后邀请' : esc(b.stateText.split(' · ')[0])}</span></button>`;
    openMenu(anchor, `<div class="am-g">成员</div>${mem.map((b) => item(b)).join('')}${others.length ? `<div class="am-g">其他助手</div>${others.map((b) => item(b, true)).join('')}` : ''}<div class="sep"></div><button data-act="mention" data-v="全体"><span class="av round me s24">${ic('users', 'sm')}</span><span class="am-t"><b>@全体</b><span>每个成员各自回应</span></span></button>`, 'atmenu');
  }
  function toast(text) {
    let box = $('.toasts');
    if (!box) { box = document.createElement('div'); box.className = 'toasts'; document.body.appendChild(box); }
    box.innerHTML = `<div class="toast"><span class="ic">${ic('info')}</span><div><b>原型</b><p>${esc(text)}</p></div><span></span></div>`;
    clearTimeout(toast.t);
    toast.t = setTimeout(() => (box.innerHTML = ''), 2600);
  }
  function tip(text, x, y) {
    const el = $('#size-tip');
    if (text == null) { el.hidden = true; return; }
    el.hidden = false;
    el.textContent = text;
    el.style.left = Math.min(x + 14, innerWidth - el.offsetWidth - 8) + 'px';
    el.style.top = Math.max(8, y - 30) + 'px';
  }
  function flash(el) {
    if (!el) return;
    el.scrollIntoView({ block: 'center', behavior: STATIC ? 'auto' : 'smooth' });
    el.classList.remove('flash');
    void el.offsetWidth;
    el.classList.add('flash');
    setTimeout(() => el.classList.remove('flash'), 2000);
  }
  function gotoAsk() {
    if (SCENE === 'dm') { flash($('#ask-30 .card.ask')); return; }
    if (!LIVE || S.answered) return;
    if (!waits.length) return;
    if (S.room !== featuredConversation.id) selectRoom(featuredConversation.id);
    if (!S.turns[3]) S.turns[3] = true;
    S.navOverlay = false;
    if (S.tier === 'xs' || S.tier === 's') S.panelOverlay = false;
    renderAll();
    flash($('#ask-21'));
  }
  function mention(name) {
    const ta = $('#cmp-input');
    if (!ta) return;
    const ins = '@' + name + ' ';
    let s = ta.selectionStart || ta.value.length;
    if (ta.value[s - 1] === '@') { ta.value = ta.value.slice(0, s - 1) + ta.value.slice(s); s--; } // 输入 @ 弹出的菜单：替换已输入的 @
    ta.value = ta.value.slice(0, s) + ins + ta.value.slice(s);
    ta.focus();
    ta.selectionStart = ta.selectionEnd = s + ins.length;
    updateComposerRouting(ta.value);
    sizeTextarea();
  }
  function answer(v) {
    S.answered = v;
    const t = tasks.find((x) => x.id === 21);
    if (v === '跳过迁移') {
      Object.assign(t, { status: 'cancelled', report: '你选择跳过迁移' });
      Object.assign(bots.db, { state: 'idle', stateText: '待命 · db-staging' });
    } else {
      const cmd = v === '现在执行' ? 'alembic upgrade 0041:0042' : 'python scripts/backfill.py --table orders --batch 5000';
      Object.assign(t, { status: 'running', activity: cmd, report: '助手报告：正在处理 · 已收到你的回答' });
      D.work[21] = { now: v === '现在执行' ? '执行迁移 0042' : '分批回填 orders', total: 7, lines: D.work[21].lines.slice(1).concat([{ k: 'cmd', text: cmd, st: 'run', dur: v === '现在执行' ? '00:02' : '0/241 批' }]) };
      Object.assign(bots.db, { state: 'working', stateText: '工作中 · #21 在 staging 执行迁移 0042' });
    }
    waits = [];
    Object.assign(featuredConversation, { status: 'running', preview: '数据库助手：收到，' + v });
    renderAll();
  }

  /* ============ 面板开关 ============ */
  function toggleLeft() {
    const t = S.tier;
    if (S.navOverlay) S.navOverlay = false;
    else if (t === 'xs') S.navOverlay = true;
    else if (t === 's') S.leftPref.s = S.L.left === 'rail' ? 'hidden' : 'rail';
    else S.leftPref[t] = S.L.left === 'hidden' ? 'open' : 'hidden';
    renderAll();
  }
  function openPanel(tab) {
    if (S.file) { S.file = null; applyLayout(); }
    if (tab) S.tab = tab;
    if (panelMode()) { renderAll(); return; }
    if (S.tier === 'xl' || S.tier === 'l') S.rightPref[S.tier] = 'docked';
    else S.panelOverlay = true;
    renderAll();
  }
  function closePanel() {
    if (S.file) { S.file = null; S.pzoom = false; renderAll(); return; }
    if (S.panelOverlay) S.panelOverlay = false;
    else if (panelMode() === 'docked') S.rightPref[S.tier] = S.tier === 'm' ? 'rail' : 'closed';
    renderAll();
  }
  const toggleRight = () => (panelMode() ? closePanel() : openPanel());
  function toggleTheme() {
    S.theme = S.theme === 'dark' ? 'light' : 'dark';
    root.dataset.theme = S.theme;
    renderTitlebar();
  }
  function closeTop() {
    if (S.menu) closeMenu();
    else if ($('.room-picker-layer')) closeRoomDirectoryPicker();
    else if (S.dlg === 'composer-model') closeComposerModel();
    else if (S.dlg) closeForm();
    else if (S.pzoom) { S.pzoom = false; renderLayer(); }
    else if (S.file) closePanel();
    else if (S.gfull) { S.gfull = false; renderGfull(); }
    else if (S.navOverlay || S.panelOverlay) { S.navOverlay = false; S.panelOverlay = false; renderAll(); }
  }

  /* ============ 点击 ============ */
  const anchorOf = (a) => { const m = a.closest('#thread > [data-key]'); return m ? m.dataset.key : null; };
  const ACT = {
    theme: toggleTheme,
    'toggle-left': toggleLeft,
    'toggle-right': toggleRight,
    'nav-expand': () => { if (S.tier === 's' || S.tier === 'xs') S.navOverlay = true; else S.leftPref[S.tier] = 'open'; renderAll(); },
    'nav-open': () => { S.navOverlay = true; renderAll(); },
    'nav-close': () => { S.navOverlay = false; renderAll(); },
    scrim: () => { if (S.file) return closePanel(); S.navOverlay = false; S.panelOverlay = false; renderAll(); },
    'preview-file': (a) => { S.file = a.dataset.file; S.navOverlay = false; renderAll(); },
    'file-terminal': () => { location.href = `index.html?scene=editor&theme=${S.theme}&file=${S.file}`; },
    'file-copy': async () => {
      const path = files.root + '/' + files.items[S.file].name;
      try { await navigator.clipboard.writeText(path); toast('已复制路径'); }
      catch { toast(path); }
    },
    sec: (a) => { S.nsec[a.dataset.key] = !S.nsec[a.dataset.key]; renderNav(); },
    conv: (a) => {
      S.navOverlay = false;
      selectRoom(a.dataset.conv);
    },
    bot: (a) => {
      const id = a.dataset.bot;
      if (id === 'opsdev' && SCENE !== 'dm') { location.search = `?scene=dm&theme=${S.theme}`; return; }
      if (bots[id].coordinator) {
        if (SCENE !== 'dm' && room() !== emptyRoom && !room().archived) ACT['room-settings']();
        return;
      }
      S.sel = { kind: 'bot', id };
      S.navOverlay = false;
      openPanel('detail');
    },
    wait: (a) => { if (+a.dataset.task === 30 && SCENE !== 'dm') { location.search = `?scene=dm&theme=${S.theme}`; return; } gotoAsk(); },
    strip: () => { S.strip = !stripOpen(); renderStrip(); },
    'strip-close': () => { S.stripGone = true; renderStrip(); },
    lane: (a) => {
      const id = +a.dataset.task;
      if (panelMode() === 'docked') { S.sel = { kind: 'task', id }; S.tab = 'detail'; S.dtab = 'activity'; renderAll(); return; }
      const key = { 21: 'm3', 22: 'm4', 25: 'm5', 26: 'm7' }[id];
      if (key) flash($(`#thread > [data-key="${key}"] .card`)); else openPanel('tasks');
    },
    'goto-ask': gotoAsk,
    'goto-synth': () => flash($('#synth')),
    board: () => openPanel(SCENE === 'dm' ? 'detail' : 'tasks'),
    turn: (a) => { const n = +a.dataset.turn, was = S.turns[n]; S.turns[n] = !was; renderThread({ anchor: anchorOf(a), after: was ? 'turn' + n : 'sep' + n }); },
    proc: (a) => { const n = +a.dataset.turn; S.proc[n] = !S.proc[n]; renderThread({ anchor: anchorOf(a) }); },
    'work-all': (a) => { const id = +a.dataset.task; S.work[id] = !S.work[id]; renderThread({ anchor: anchorOf(a) }); },
    'build-commands': (a) => {
      S.buildCommandsOpen = !S.buildCommandsOpen;
      a.closest('.inline-commands').outerHTML = buildCommandGroup();
      $('.command-head').focus({ preventScroll: true });
      $('.command-head').scrollIntoView({ block: 'nearest' });
      syncLatest();
    },
    'work-done': (a) => { const id = +a.dataset.task; S.workDone[id] = !S.workDone[id]; renderThread({ anchor: anchorOf(a) }); },
    handoff: (a) => { S.handoff = !S.handoff; renderThread({ anchor: anchorOf(a) }); },
    answer: (a) => answer(a.dataset.v),
    'answer-text': (a) => {
      const text = $('input', a.closest('.ask-reply')).value.trim();
      if (text) answer(text);
    },
    'task-logs': (a) => {
      S.sel = { kind: 'task', id: +a.dataset.task };
      S.dtab = 'log';
      openPanel('detail');
    },
    'retry-task': (a) => toast(`重新运行任务 #${a.dataset.task}`),
    'open-task': (a) => {
      const id = +a.dataset.task;
      S.sel = { kind: 'task', id };
      S.dtab = 'activity';
      S.pzoom = false;
      if (a.classList.contains('trow') && T(id).status === 'running') {
        S.turns[T(id).turn] = true;
        S.gfull = false;
        if (panelMode() === 'docked') S.tab = 'detail';
        S.panelOverlay = false;
        renderAll();
        flash($(`#thread [data-work="${id}"]`));
        return;
      }
      openPanel('detail');
    },
    'detail-back': () => { S.tab = 'tasks'; renderAll(); },
    tab: (a) => openPanel(a.dataset.tab),
    dtab: (a) => { S.dtab = a.dataset.v; renderPanel(); },
    graph: () => { S.graph = !graphOpen(); renderPanel(); },
    gz: (a) => {
      const body = a.closest('.gbody'), cur = +$('.gcanvas', body).dataset.z || 1;
      if (a.dataset.v === 'fit') { S.zoom = null; S.pan = { x: 0, y: 0 }; } else S.zoom = clamp(cur * (a.dataset.v === 'in' ? 1.2 : 1 / 1.2), 0.5, 2);
      $$('.gbody').forEach(fitGraph);
    },
    gfull: () => { S.gfull = true; renderGfull(); },
    'gfull-close': () => { S.gfull = false; renderGfull(); },
    tgroup: (a) => { const k = a.dataset.key; const cur = !a.parentElement.classList.contains('closed'); S.tgroup[k] = !cur; renderPanel(); },
    member: (a) => { const id = a.dataset.bot; S.members[id] = !S.members[id]; renderPanel(); },
    view: (a) => { S.view = a.dataset.v; renderPanel(); },
    'panel-close': closePanel,
    'panel-pin': () => { S.rightPref[S.tier] = 'docked'; S.panelOverlay = false; renderAll(); },
    prail: (a) => { const k = a.dataset.tab; if (!S.file && S.panelOverlay && S.tab === k) S.panelOverlay = false; else { S.file = null; S.tab = k; S.panelOverlay = true; } renderAll(); },
    pzoom: () => { S.pzoom = true; renderLayer(); },
    'pzoom-close': () => { S.pzoom = false; renderLayer(); },
    'cmp-big': () => { S.cmpBig = !S.cmpBig; renderComposer(); },
    'at-menu': (a) => atMenu(a),
    'plus-menu': (a) => openMenu(a, `<button data-act="at-menu-from-plus">${ic('at-sign', 'sm')}@ 成员</button>${replyingToTask() ? '' : `<button data-act="composer-model">${ic('sparkles', 'sm')}${esc(modelLabel($('#cmp-input').value))}</button>`}<button>${ic('paperclip', 'sm')}附件</button>`),
    'composer-model': openComposerModel,
    'model-close': closeComposerModel,
    'model-select': (a) => selectComposerModel(a.dataset.model),
    'model-refresh': () => toast('已刷新模型目录'),
    'model-manual': (a) => { a.hidden = true; $('.model-manual').hidden = false; $('#model-manual').focus(); },
    'at-menu-from-plus': () => atMenu($('[data-act="plus-menu"]')),
    'new-menu': (a) => openMenu(a, `<button data-act="new">${ic('messages-square', 'sm')}新建协作会话<span class="sub">Ctrl+Shift+N</span></button><button data-act="assistant-new">${ic('user-plus', 'sm')}新建助手</button><button>${ic('message-square', 'sm')}私聊…</button>`),
    'head-menu': (a) => openMenu(a, `<button>${ic('pencil', 'sm')}重命名</button>${copyRoomAction(room())}<button data-act="fold-all">${ic('chevrons-down-up', 'sm')}全部折叠 / 展开轮次</button><button>${ic('file-text', 'sm')}导出为 Markdown</button><div class="sep"></div>${archiveAction(room())}<button class="danger-text">${ic('trash', 'sm')}删除</button>`),
    'project-toggle': (a) => {
      const id = a.dataset.project;
      if (!S.openProjects.delete(id)) S.openProjects.add(id);
      renderNav();
      $(`[data-act="project-toggle"][data-project="${id}"]`)?.focus();
    },
    'project-new': () => { closeMenu(); S.dlg = 'project'; renderLayer(); $('#project-name').focus(); },
    'project-save': savePrototypeProject,
    'project-mappings': (a) => openMappingDialog(a.dataset.project),
    'mapping-save': () => savePrototypeMapping(),
    'mapping-clear': () => savePrototypeMapping(true),
    'continue-decision': () => {
      S.decisionResumed = true;
      Object.assign(featuredConversation, { status: 'done', preview: '主助手：冒烟测试 24 项通过' });
      renderAll();
      jumpLatest();
    },
    'archive-toggle': (a) => {
      const id = a.dataset.project;
      if (!S.archivedProjects.delete(id)) S.archivedProjects.add(id);
      S.openProjects.add(id);
      if (S.project === id && SCENE !== 'dm') selectRoom(projectRooms(id)[0]?.id, id);
      else renderNav();
    },
    'archive-room': (a) => {
      const conversation = convs.find((c) => c.id === a.dataset.conv);
      if (!conversation || !canArchive(conversation)) return;
      conversation.archived = true;
      if (conversation.id === S.room) selectRoom(projectRooms()[0]?.id);
      else renderNav();
    },
    restore: (a) => {
      const restored = convs.find((c) => c.id === a.dataset.conv);
      restored.archived = false;
      selectRoom(restored.id);
    },
    'jump-latest': jumpLatest,
    'fold-all': () => { const any = Object.values(S.turns).some(Boolean); [1, 2, 3].forEach((n) => (S.turns[n] = !any)); renderThread(); },
    mention: (a) => { closeMenu(); mention(a.dataset.v); },
    fill: (a) => fillDraft(a.dataset.v),
    send: () => send(),
    new: (a) => {
      closeMenu();
      const source = convs.find((c) => c.id === a?.dataset.conv);
      S.newProject = source?.project || a?.dataset.project || S.project;
      S.newMembers = a?.dataset.conv === 'dm' ? ['opsdev'] : source?.members || null;
      S.dlg = 'new';
      renderLayer();
      $('#room-title')?.focus();
    },
    'room-settings': () => { S.dlg = 'settings'; renderLayer(); ($('#room-directory') || $('#room-prompt')).focus(); },
    'room-browse': roomDirectoryPicker,
    'room-browse-close': closeRoomDirectoryPicker,
    'room-pick-path': (a) => { $('#room-picked-path').value = a.dataset.path; },
    'room-browse-use': () => {
      const { input } = S.directoryPicker;
      input.value = $('#room-picked-path').value.trim();
      input.dispatchEvent(new Event('input', { bubbles: true }));
      closeRoomDirectoryPicker();
    },
    'room-create': () => savePrototypeRoom(true),
    'room-save': () => savePrototypeRoom(false),
    'task-avatar-menu': (a) => openMenu(a, `<button data-act="task-avatar-file" data-task="${a.dataset.task}">${ic('folder-open', 'sm')}选择本地图片…</button><div class="sep"></div>` + Object.entries(TASK_AVATARS).map(([id, [label, symbol]]) => `<button data-act="task-avatar-set" data-task="${a.dataset.task}" data-avatar="${id}">${ic(symbol, 'sm')}${label}</button>`).join('') + `<button data-act="task-avatar-set" data-task="${a.dataset.task}">使用助手头像</button>`),
    'task-avatar-file': (a) => {
      const task = T(+a.dataset.task);
      closeMenu();
      pickAvatarImage((url) => { revokeAvatar(task.avatarImage); task.avatarImage = url; renderAll(); });
    },
    'task-avatar-set': (a) => {
      const task = T(+a.dataset.task);
      if (task.avatarImage) URL.revokeObjectURL(task.avatarImage);
      task.avatarImage = null;
      task.avatar = a.dataset.avatar;
      closeMenu();
      renderAll();
    },
    'task-takeover': (a) => {
      const id = +a.dataset.task;
      if (S.takeovers.delete(id)) { renderAll(); return; }
      if (T(id).status === 'running') { S.takeovers.add(id); renderAll(); }
      else toast('在助手的 CLI 启动目录中恢复原生会话。');
    },
    'assistant-invite': (a) => { room().members.push(a.dataset.bot); renderAll(); },
    'assistant-copy': (a) => navigator.clipboard.writeText(a.dataset.v).then(() => toast('已复制助手名称'), () => toast('无法访问剪贴板')),
    'assistant-folder': () => toast('在终端中打开助手的任务目录'),
    'assistant-summary': () => toast('从助手目录生成简介'),
    'assistant-connect': (a) => {
      const b = bots[a.dataset.bot];
      b.state = b.state === 'offline' ? 'idle' : 'offline';
      b.stateText = (b.state === 'idle' ? '待命' : '未连接') + ' · ' + b.where;
      renderAll();
    },
    'assistant-pin': (a) => { const b = bots[a.dataset.bot]; b.pinned = !b.pinned; renderNav(); },
    'assistant-hide': (a) => { const b = bots[a.dataset.bot]; b.hidden = !b.hidden; renderNav(); },
    'assistant-remove': () => toast('删除助手前需要再次确认。原型保留示例数据。'),
    'assistant-new': () => openAssistantForm(),
    'assistant-scope': (a) => {
      S.assistantDraft.projectId = a.dataset.project;
      $('#assistant-scope').innerHTML = assistantScopeField();
      $('#assistant-scope [aria-pressed="true"]').focus({ preventScroll: true });
    },
    'assistant-models': (a) => openMenu(a, ['', 'gpt-5.4', 'sonnet', 'lab/reviewer'].map((v) =>
      `<button data-act="assistant-model" data-v="${v}">${v || 'CLI 默认'}</button>`).join('')),
    'assistant-model': (a) => { $('#assistant-model').value = S.assistantDraft.model = a.dataset.v; },
    'assistant-edit': (a) => openAssistantForm(a.dataset.bot),
    'assistant-avatar-file': () => {
      const draft = S.assistantDraft;
      pickAvatarImage((url) => {
        if (S.assistantDraft === draft) updateAssistantAvatar(url);
        else revokeAvatar(url);
      });
    },
    'assistant-avatar-reset': () => updateAssistantAvatar(null),
    'assistant-save': () => {
      const draft = S.assistantDraft;
      if (draft.directoryMode === 'subdir' && !validProjectSubdirectory(draft.subdir || '')) {
        $('#assistant-dir-error').hidden = false;
        $('#assistant-subdir').focus();
        return;
      }
      const id = draft.id || `assistant-${Object.keys(bots).length}`;
      if (bots[id]?.avatarImage !== draft.avatarImage) revokeAvatar(bots[id]?.avatarImage);
      const kind = draft.where === '本机' ? 'local' : draft.where.startsWith('WSL') ? 'wsl' : 'ssh';
      const location = draft.where === bots[id]?.where ? {} : {
        kind, host: draft.where, route: ['本机', draft.where], state: kind === 'ssh' ? 'offline' : 'idle',
        stateText: (kind === 'ssh' ? '未连接' : '待命') + ' · ' + draft.where
      };
      bots[id] = { ...draft, ...location, id, cliDir: draft.dir, dir: bots[id]?.dir || formProject().directory || draft.dir,
        name: draft.name.trim(), initial: Array.from(draft.name.trim())[0] || '助' };
      draft.id = id;
      closeForm();
      if (S.dlg === 'new') {
        $('.mpick-list').insertAdjacentHTML('beforeend', memberChoice(bots[id], true));
        $('#room-member-count').textContent = $$('.mpick-row[aria-checked="true"]').length;
        $('#room-member-filter').dispatchEvent(new Event('input', { bubbles: true }));
      }
      renderAll();
    },
    'dlg-close': closeForm,
    'image-remove': (a) => {
      const images = S.draftImages.get(S.room);
      const [removed] = images.splice(Number(a.dataset.index), 1);
      if (removed.startsWith('blob:')) URL.revokeObjectURL(removed);
      renderComposer();
      $('#cmp-input').focus();
    },
    'image-open': (a) => {
      const dialog = document.createElement('dialog');
      dialog.className = 'image-preview';
      dialog.setAttribute('aria-label', '查看图片');
      dialog.innerHTML = `<form method="dialog"><button class="btn" autofocus>关闭</button></form><img src="${esc(a.dataset.image)}" alt="图片预览">`;
      dialog.addEventListener('close', () => dialog.remove(), { once: true });
      document.body.append(dialog);
      dialog.showModal();
    }
  };
  function send() {
    const ta = $('#cmp-input');
    if (!ta) return;
    const images = S.draftImages.get(S.room) || [];
    if (!ta.value.trim() && !images.length) { ta.focus(); return; }
    const current = room();
    if (SCENE !== 'dm' && current.messages) {
      const message = ta.value.trim();
      current.messages.push({ body: message, images });
      current.preview = message || '图片';
      renderNav();
      renderThread();
      jumpLatest();
    } else {
      toast('原型不发送消息。发送对象：' + $('.cmp-destination').textContent.trim());
    }
    ta.value = '';
    S.draftImages.delete(S.room);
    renderComposer();
    $('#cmp-input').focus();
  }
  document.addEventListener('paste', (e) => {
    if (e.target.id !== 'cmp-input') return;
    const files = [...(e.clipboardData?.files || [])].filter((f) => f.type.startsWith('image/'));
    if (!files.length) return;
    e.preventDefault();
    S.draftImages.set(S.room, [...(S.draftImages.get(S.room) || []), ...files.map((f) => URL.createObjectURL(f))]);
    renderComposer();
  });
  document.addEventListener('click', (e) => {
    hidePreview();
    const menuHit = S.menu && S.menu.contains(e.target) ? S.menu : null;
    if (S.menu && !menuHit && !e.target.closest('[data-act$="menu"]')) closeMenu();
    const a = e.target.closest('[data-act]');
    const f = a && !a.matches('[data-split]') ? ACT[a.dataset.act] : null;
    if (f) { e.preventDefault(); f(a, e); }
    if (menuHit && S.menu === menuHit && e.target.closest('button')) closeMenu();
  });
  document.addEventListener('contextmenu', (e) => {
    const assistant = e.target.closest('#nav [data-act="bot"]');
    if (assistant && !bots[assistant.dataset.bot].coordinator) {
      e.preventDefault();
      assistantMenu(assistant, e.clientX, e.clientY);
      return;
    }
    const row = e.target.closest('[data-act="conv"]');
    if (!row || SCENE === 'dm') return;
    const conversation = convs.find((c) => c.id === row.dataset.conv);
    if (!conversation) return;
    e.preventDefault();
    openMenu(row, copyRoomAction(conversation) + (conversation.archived
      ? `<button data-act="restore" data-conv="${conversation.id}">${ic('archive-restore', 'sm')}恢复会话</button>`
      : archiveAction(conversation)));
  });
  document.addEventListener('input', (e) => {
    if (e.target.id === 'model-query') {
      const query = e.target.value.trim().toLowerCase();
      const options = $$('.model-catalog .model-option');
      options.forEach((option) => { option.hidden = !option.dataset.model.toLowerCase().includes(query); });
      $('#model-empty').hidden = options.some((option) => !option.hidden);
    }
    const answerField = e.target.closest('.ask-reply input');
    if (answerField) {
      $('[data-act="answer-text"]', answerField.closest('.ask-reply')).disabled = !answerField.value.trim();
    }
    if (e.target.id === 'nav-query') {
      S.search = e.target.value;
      $('.nav-scroll', $('#nav')).innerHTML = navSections();
      return;
    }
    if (S.dlg === 'assistant' && e.target.closest('.assistant-fields') && e.target.name && e.target.name !== 'directoryMode') {
      S.assistantDraft[e.target.name] = e.target.value;
      if (e.target.name === 'subdir') {
        $('#assistant-dir-error').hidden = true;
        $('#assistant-path-hint').textContent = assistantTargetHint();
      }
      if (e.target.name === 'where') {
        S.assistantDraft.dir = '';
        $('#assistant-directory-field').innerHTML = assistantDirectoryField();
      }
      if (e.target.name === 'cli') {
        if (!/^codex(?: cli)?$/i.test(e.target.value.trim()) && S.assistantDraft.access === 'readOnly') S.assistantDraft.access = 'default';
        $('#assistant-access-field').innerHTML = assistantAccessField();
      }
      updateAssistantPreview();
    }
    if (e.target.id === 'room-directory') $('#room-directory-error').hidden = true;
    if (e.target.id === 'room-member-filter') {
      const query = e.target.value.trim().toLowerCase();
      $$('.mpick-row').forEach((row) => { row.hidden = !row.textContent.toLowerCase().includes(query); });
    }
    if (e.target.id !== 'cmp-input') return;
    updateComposerRouting(e.target.value);
    sizeTextarea();
    const v = e.target.value, p = e.target.selectionStart;
    if (v[p - 1] === '@') atMenu(e.target);
  });
  document.addEventListener('submit', (e) => {
    if (!e.target.matches('.model-manual')) return;
    e.preventDefault();
    const input = $('#model-manual');
    const model = input.value.trim();
    if (!/^(?!-)[^\s\x00-\x1f\x7f]{1,256}$/.test(model)) {
      input.setCustomValidity('请输入 CLI 接受的模型标识。');
      input.reportValidity();
      input.setCustomValidity('');
      return;
    }
    selectComposerModel(model);
  });
  document.addEventListener('change', (e) => {
    if (e.target.id === 'room-environment') {
      if (S.dlg === 'mapping') updateMappingDirectory();
      else {
        $('#room-directory').value = '';
        $('#room-directory-error').hidden = true;
      }
    }
    if (e.target.id === 'assistant-directory-mode') {
      S.assistantDraft.directoryMode = e.target.value;
      $('#assistant-directory-field').innerHTML = assistantDirectoryField();
    }
  });
  document.addEventListener('click', (e) => {
    const r = e.target.closest('.mpick-row');
    if (!r) return;
    const on = r.getAttribute('aria-checked') !== 'true';
    r.setAttribute('aria-checked', on);
    $('.check', r).setAttribute('aria-checked', on);
    $('#room-member-count').textContent = $$('.mpick-row[aria-checked="true"]').length;
  });

  /* ============ 键盘 ============ */
  document.addEventListener('keydown', (e) => {
    const k = e.key.toLowerCase();
    if (e.ctrlKey && e.shiftKey && k === 'e') { e.preventDefault(); toggleLeft(); }
    else if (e.ctrlKey && e.shiftKey && k === 'b') { e.preventDefault(); toggleRight(); }
    else if (e.ctrlKey && e.shiftKey && k === 'j') { e.preventDefault(); gotoAsk(); }
    else if (e.ctrlKey && e.shiftKey && k === 'l') { e.preventDefault(); toggleTheme(); }
    else if (e.ctrlKey && e.shiftKey && k === 'n') { e.preventDefault(); ACT.new(); }
    else if (e.ctrlKey && e.shiftKey && k === 'i') { e.preventDefault(); $('#cmp-input')?.focus(); }
    else if (e.key === 'Escape' && !$('.image-preview[open]')) {
      if (previewAnchor) hidePreview();
      else closeTop();
    }
    else if (e.target.id === 'cmp-input' && e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
    else if (e.target.matches && e.target.matches('[data-split]')) splitKey(e);
    else if (k === '0' && !/INPUT|TEXTAREA/.test(e.target.tagName) && $('.gbody')) { S.zoom = null; S.pan = { x: 0, y: 0 }; $$('.gbody').forEach(fitGraph); }
  });
  document.addEventListener('wheel', (e) => {
    const body = e.target.closest('.gbody');
    if (!body || !e.ctrlKey) return;
    e.preventDefault();
    const cur = +$('.gcanvas', body).dataset.z || 1;
    S.zoom = clamp(cur * (e.deltaY < 0 ? 1.1 : 1 / 1.1), 0.5, 2);
    $$('.gbody').forEach(fitGraph);
  }, { passive: false });

  /* ============ 拖动分隔线（第 8 节） ============ */
  function splitSpec(kind) {
    const L = S.L, W = innerWidth, d = DEF[S.tier];
    const lw = L.left === 'open' ? L.navW + 1 : L.left === 'rail' ? 57 : 0;
    const rw = panelMode() === 'docked' ? L.panelW + 1 : L.right === 'rail' ? 44 : 0;
    if (kind === 'nav') {
      return {
        label: '左栏', v0: L.left === 'open' ? L.navW : 56, min: 200, max: Math.max(200, Math.min(360, W - d.cmin - rw - 1)), def: d.navW, collapse: 168, collapseText: '松手收成头像栏', axis: 'x', sign: 1,
        apply: (v) => $('#ws').style.setProperty('--nav-col', (v < 168 ? 56 : v) + 'px'),
        commit: (v) => { if (v < 168) S.leftPref[S.tier] = 'rail'; else { S.leftPref[S.tier] = 'open'; S.navW = v; } renderAll(); },
        toggle: () => { S.leftPref[S.tier] = L.left === 'open' ? 'rail' : 'open'; renderAll(); }
      };
    }
    if (kind === 'panel') {
      return {
        label: '右栏', v0: L.panelW, min: 300, max: Math.max(300, Math.min(600, Math.floor(W * 0.45), W - d.cmin - lw - 1)), def: d.panelW, collapse: 240, collapseText: '松手收起右栏', axis: 'x', sign: -1,
        apply: (v) => $('#ws').style.setProperty('--panel-col', (v < 240 ? 0 : v) + 'px'),
        commit: (v) => { if (v < 240) return closePanel(); S.panelW = v; renderAll(); },
        toggle: closePanel
      };
    }
    if (kind === 'drawer') {
      const def = S.tier === 's' || S.tier === 'xs' ? Math.min(380, W - 56) : d.panelW;
      return {
        label: '浮层', v0: $('#panel').offsetWidth, min: 280, max: W - 56, def, axis: 'x', sign: -1,
        apply: (v) => $('#ws').style.setProperty('--overlay-panel-w', v + 'px'),
        commit: (v) => { S.panelW = v; renderAll(); }
      };
    }
    if (kind === 'graph') {
      const body = $('#panel .gbody');
      if (!body) return null;
      const def = S.htier === 'mid' ? 160 : 180;
      return {
        label: '调用图', v0: body.offsetHeight, min: 120, max: Math.max(120, Math.floor($('#panel').clientHeight * 0.6)), def, collapse: 96, collapseText: '松手收起为标题行', axis: 'y', sign: 1,
        apply: (v) => { body.style.setProperty('--graph-h', Math.max(v, 48) + 'px'); fitGraph(body); },
        commit: (v) => { if (v < 96) S.graph = false; else S.graphH = v; renderPanel(); },
        toggle: () => { S.graph = !graphOpen(); renderPanel(); }
      };
    }
    if (kind === 'cmp') {
      const ta = $('#cmp-input');
      return {
        label: '输入框', v0: ta.offsetHeight, min: 40, max: Math.max(40, Math.floor($('#flow').clientHeight * 0.5) - 84), def: null, axis: 'y', sign: -1,
        apply: (v) => { ta.style.maxHeight = 'none'; ta.style.height = v + 'px'; },
        commit: (v) => { S.cmpH = v; S.cmpBig = false; }
      };
    }
    return null;
  }
  const fmt = (sp, v) => (sp.collapse && v < sp.collapse ? sp.collapseText : `${sp.label} ${v} px${sp.def === v ? ' · 默认' : ''}`);
  // 调用图：按住空白处拖动平移；「适应区域」或 0 键复位
  document.addEventListener('pointerdown', (e) => {
    const body = e.target.closest('.gbody');
    if (!body || e.button !== 0 || e.target.closest('.gnode, .gzoom')) return;
    e.preventDefault();
    const x0 = e.clientX - S.pan.x, y0 = e.clientY - S.pan.y;
    body.classList.add('panning');
    const move = (ev) => { S.pan = { x: ev.clientX - x0, y: ev.clientY - y0 }; fitGraph(body); };
    const up = () => {
      body.classList.remove('panning');
      document.removeEventListener('pointermove', move);
      document.removeEventListener('pointerup', up);
      $$('.gbody').forEach(fitGraph);
    };
    document.addEventListener('pointermove', move);
    document.addEventListener('pointerup', up);
  });
  document.addEventListener('pointerdown', (e) => {
    const el = e.target.closest('[data-split]');
    if (!el || e.button !== 0 || el.hasAttribute('data-off')) return;
    const sp = splitSpec(el.dataset.split);
    if (!sp) return;
    e.preventDefault();
    const x0 = e.clientX, y0 = e.clientY;
    let v = sp.v0, moved = false;
    el.classList.add('dragging');
    $('#app').classList.add('dragging');
    document.body.style.cursor = sp.axis === 'x' ? 'col-resize' : 'row-resize';
    const move = (ev) => {
      const raw = Math.round(sp.v0 + sp.sign * (sp.axis === 'x' ? ev.clientX - x0 : ev.clientY - y0));
      if (Math.abs(raw - sp.v0) > 2) moved = true;
      if (sp.collapse && raw < sp.collapse) v = raw;
      else { v = clamp(raw, sp.min, sp.max); if (sp.def && Math.abs(v - sp.def) <= 8) v = sp.def; }
      sp.apply(v);
      tip(fmt(sp, v), ev.clientX, ev.clientY);
    };
    const up = () => {
      document.removeEventListener('pointermove', move);
      document.removeEventListener('pointerup', up);
      el.classList.remove('dragging');
      $('#app').classList.remove('dragging');
      document.body.style.cursor = '';
      tip(null);
      if (moved) sp.commit(v);
    };
    document.addEventListener('pointermove', move);
    document.addEventListener('pointerup', up);
  });
  document.addEventListener('dblclick', (e) => {
    const el = e.target.closest('[data-split]');
    if (!el) return;
    const kind = el.dataset.split;
    if (kind === 'nav') { S.navW = null; S.leftPref[S.tier] = 'open'; }
    if (kind === 'panel' || kind === 'drawer') S.panelW = null;
    if (kind === 'graph') S.graphH = null;
    if (kind === 'cmp') { S.cmpH = null; S.cmpBig = false; sizeTextarea(); return; }
    renderAll();
  });
  function splitKey(e) {
    const sp = splitSpec(e.target.dataset.split);
    if (!sp) return;
    const step = e.shiftKey ? 32 : 8;
    const grow = sp.axis === 'x' ? (sp.sign > 0 ? 'ArrowRight' : 'ArrowLeft') : (sp.sign > 0 ? 'ArrowDown' : 'ArrowUp');
    const shrink = { ArrowRight: 'ArrowLeft', ArrowLeft: 'ArrowRight', ArrowDown: 'ArrowUp', ArrowUp: 'ArrowDown' }[grow];
    let v = null;
    if (e.key === grow) v = sp.v0 + step;
    else if (e.key === shrink) v = sp.v0 - step;
    else if (e.key === 'Home') v = sp.min;
    else if (e.key === 'End') v = sp.max;
    else if (e.key === 'Enter' && sp.toggle) { e.preventDefault(); sp.toggle(); return; }
    if (v == null) return;
    e.preventDefault();
    const kind = e.target.dataset.split;
    sp.commit(clamp(v, sp.min, sp.max));
    const again = $(`[data-split="${kind}"]`);
    if (again) again.focus();
  }

  /* ============ 窗口尺寸 ============ */
  function renderAll() {
    hidePreview();
    root.dataset.theme = S.theme;
    applyLayout();
    renderTitlebar();
    renderNav();
    renderHead();
    renderStrip();
    renderComposer();
    renderPanel();
    renderPrail();
    renderThread();
    renderGfull();
    renderLayer();
    if (STATIC && P.get('hover') === 'result') previewResult();
  }
  window.addEventListener('resize', () => {
    const t = stepTier(TIERS, TMIN, S.tier, innerWidth);
    const h = stepTier(HTS, HMIN, S.htier, innerHeight);
    if (t !== S.tier) { S.navOverlay = false; S.panelOverlay = false; closeMenu(); }
    S.tier = t;
    S.htier = h;
    renderAll();
  });

  function init() {
    if (P.has('attachment') && room().created) {
      room().messages.push({ body: '这是桌面窄窗的截图。请检查会话导航。', images: ['../exports/16-bot-compact-light.png'] });
      S.draftImages.set(S.room, ['../exports/13-bot-task-dark.png']);
      S.drafts.set(S.room, '请也检查深色主题下的任务详情。');
    }

    S.tier = stepTier(TIERS, TMIN, null, innerWidth);
    S.htier = stepTier(HTS, HMIN, null, innerHeight);
    if (FL === 'open' && (S.tier === 's' || S.tier === 'xs')) S.navOverlay = true;
    $('#scrim').dataset.act = 'scrim';
    renderAll();
    if (P.get('dialog') === 'composer-model') openComposerModel();
    if (P.get('dialog') === 'new-assistant') openAssistantForm();
    if (P.get('dialog') === 'edit-assistant') openAssistantForm(bots[P.get('assistant')]?.id || 'opsdev', true);
    if (P.get('menu') === 'assistant') {
      const row = $('#nav [data-bot="opsdev"]');
      if (row) {
        row.scrollIntoView({ block: 'nearest' });
        const rect = row.getBoundingClientRect();
        assistantMenu(row, rect.right - 46, rect.top + 14);
      }
    }
    if (P.get('dialog') === 'project') ACT['project-new']();
    if (P.get('dialog') === 'mapping' && project()?.directory) openMappingDialog(S.project, 'SSH · db-staging');
    const sc = $('#thread-scroll');
    sc.addEventListener('scroll', syncLatest, { passive: true });
    sc.scrollTop = sc.scrollHeight;
    if (SCENE === 'task') {
      const m = $('#thread > [data-key="m7"]');
      if (m) sc.scrollTop = m.offsetTop - 12;
    }
    if (P.get('position') === 'history') sc.scrollTop = Math.max(0, sc.scrollHeight - sc.clientHeight - 180);
    if (P.has('commands')) $('#thread > [data-key="m4"]')?.scrollIntoView({ block: 'start' });
    if (approvalReview) $('#ask-21')?.scrollIntoView({ block: 'start' });
    if (P.get('hover') === 'result') {
      if (STATIC) previewResult();
      else setTimeout(previewResult, 500);
    }
    syncLatest();
  }
  init();
})();
