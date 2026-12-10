/* Bot 原型的示例数据。主机、路径、提交全部虚构（*.example.test）。
 * 场景时间：12-07 09:18:12，第 3 轮进行中（09:15:00 开始）。
 * done 场景是同一会话 09:29:08 第 3 轮结束时；dm 场景是 10:05 与 ops-dev 的私聊。 */
window.BOT_DATA = (function () {
  const bots = {
    coord: {
      id: 'coord', name: '主助手', coordinator: true, role: '拆解、分派与汇总',
      where: '本机', cli: 'Codex CLI', cliMode: '自动', model: '默认模型', state: 'idle', stateText: '待命 · 本机 · Codex CLI'
    },
    deploy: {
      id: 'deploy', name: '部署助手', initial: '部', tone: 'sea', role: '构建镜像、部署与回滚',
      kind: 'local', where: '本机', host: '本机', dir: 'D:\\Work\\shop-api', cli: 'Codex CLI', model: 'gpt-5.4',
      route: ['本机'], state: 'idle', stateText: '待命 · 本机',
      desc: '负责构建镜像、推送仓库、部署到各环境和回滚；部署前会核对迁移和镜像是否就绪。'
    },
    verify: {
      id: 'verify', name: '验证助手', initial: '验', tone: 'violet', role: '上线验证与回归测试',
      kind: 'ssh', where: 'qa-01', host: 'qa@qa-01.example.test', dir: '/srv/shop/checks', cli: 'OpenCode', model: 'lab/reviewer',
      route: ['本机', 'qa-01'], state: 'working', stateText: '工作中 · #26 镜像安全扫描',
      desc: '负责镜像安全扫描、冒烟测试和回归测试，结果写回任务板。'
    },
    db: {
      id: 'db', name: '数据库助手', initial: '库', tone: 'sand', role: '迁移脚本与数据核对',
      kind: 'ssh', where: 'db-staging', host: 'dba@db-staging.example.test', dir: '/opt/shop/migrations', cli: 'Claude Code', model: 'sonnet',
      route: ['本机', 'edge-bastion', 'db-staging'], state: 'waiting', stateText: '等待你 · 确认迁移方式',
      desc: '负责迁移脚本的编写、演练和执行，以及迁移前后的数据核对。涉及锁表或删数据时先问你。'
    },
    docs: {
      id: 'docs', name: '文档助手', initial: '文', tone: 'coral', role: '发布说明与变更记录',
      kind: 'wsl', where: 'WSL', host: 'WSL · Ubuntu-24.04', dir: '~/shop-docs', cli: 'Claude Code', model: 'haiku',
      route: ['本机', 'WSL'], state: 'working', stateText: '工作中 · #25 起草发布说明',
      desc: '负责发布说明、变更记录和周报，按提交记录整理并标出需要人工确认的条目。'
    },
    opsdev: {
      id: 'opsdev', name: 'ops-dev', initial: 'OD', tone: 'indigo', role: 'Ascend C 算子开发',
      kind: 'ssh', where: 'npu-01', host: 'dev@npu-01.example.test', dir: '/home/dev/ops-registry', cli: 'Codex CLI', model: '默认模型',
      route: ['本机', 'npu-01'], state: 'offline', stateText: '未连接 · npu-01',
      desc: '负责 Ascend C 自定义算子开发：需求与规格、设计与实现、测试与排障、上库准备，可以只处理其中一个环节。'
    },
    perf: {
      id: 'perf', name: '性能分析', initial: '性', tone: 'slate', role: '基准测试与性能剖析', hidden: true,
      kind: 'ssh', where: 'npu-02', host: 'perf@npu-02.example.test', dir: '/data/bench', cli: 'OpenCode', model: '默认模型',
      route: ['本机', 'npu-02'], state: 'offline', stateText: '未连接 · npu-02'
    }
  };

  const conversations = [
    { id: 'c1', title: '发布 shop-api v0.2.2', members: ['deploy', 'verify', 'db', 'docs'], status: 'waiting', time: '09:18', preview: '数据库助手：迁移 0042 预计锁表 35–40 秒…', pinned: true,
      directory: 'C:\\Projects\\shop-api', prompt: '先核对迁移和回滚计划。\n最后列出验收结果和剩余风险。' },
    { id: 'c2', title: '算子 bf16 支持', members: ['opsdev', 'verify'], status: 'done', time: '昨天', preview: 'ops-dev：精度比对 36 组全部通过' },
    { id: 'c3', title: '迁移脚本评审', members: ['db', 'docs'], status: 'failed', time: '周五', preview: '数据库助手：连接 db-staging 超时' },
    { id: 'c4', title: '周报整理', members: ['docs'], status: 'done', time: '12-01', preview: '文档助手：周报已写入 weekly/2026-48.md' }
  ];

  // 第 3 轮任务（group 场景）。elapsed 为 09:18:12 时的用时；deps 是主助手声明的依赖。
  const tasks = [
    { id: 21, turn: 3, title: '在 staging 执行迁移 0042', owner: 'db', caller: 'coord', status: 'waiting', start: '09:15:20', elapsed: '02:52',
      activity: '等待你：确认迁移方式', report: '助手报告：受阻 · 等待你确认迁移方式' },
    { id: 22, turn: 3, title: '构建并推送镜像 shop-api:0.2.2', owner: 'deploy', caller: 'coord', status: 'done', start: '09:15:25', elapsed: '1:48',
      report: '助手报告：已完成 · 128 项单测通过' },
    { id: 23, turn: 3, title: '部署到 staging', owner: 'deploy', caller: 'coord', status: 'queued', deps: [21, 22], dep: '等待 #21、#22', activity: '等待 #21、#22' },
    { id: 24, turn: 3, title: '上线验证与冒烟测试', owner: 'verify', caller: 'coord', status: 'queued', deps: [23], dep: '等待 #23', activity: '等待 #23' },
    { id: 25, turn: 3, title: '起草 v0.2.2 发布说明', owner: 'docs', caller: 'coord', status: 'running', start: '09:15:30', elapsed: '02:42',
      activity: '编辑 docs/releases/v0.2.2.md', report: '助手报告：正在处理 ·「新增」一节已完成' },
    { id: 26, turn: 3, title: '镜像安全扫描', owner: 'verify', caller: 'deploy', parent: 22, status: 'running', start: '09:17:31', elapsed: '00:41',
      activity: 'trivy image --severity HIGH,CRITICAL registry.example.test/shop/api:0.2.2', report: '助手报告：正在处理 · 镜像已拉取，开始扫描 OS 包' }
  ];
  const earlierTasks = [
    { id: 18, turn: 1, title: '整理 v0.2.1..HEAD 的变更范围', owner: 'docs', caller: 'coord', status: 'done', elapsed: '1:05' },
    { id: 19, turn: 1, title: '评估发布风险', owner: 'verify', caller: 'coord', status: 'done', elapsed: '2:10' },
    { id: 20, turn: 2, title: '准备迁移 0042 并本地演练', owner: 'db', caller: 'coord', status: 'done', elapsed: '3:20' }
  ];

  // done 场景：09:29:08 第 3 轮结束
  const doneTasks = {
    21: { status: 'done', elapsed: '8:41', report: '助手报告：已完成 · 分批回填 6 分 12 秒，未锁表' },
    22: { status: 'done', elapsed: '1:48' },
    23: { status: 'done', elapsed: '2:31', report: '助手报告：已完成 · 3/3 副本健康' },
    24: { status: 'done', elapsed: '2:20', report: '助手报告：已完成 · 冒烟测试 24 项通过' },
    25: { status: 'done', elapsed: '4:40', report: '助手报告：已完成 · 草稿 docs/releases/v0.2.2.md' },
    26: { status: 'done', elapsed: '1:52', report: '助手报告：已完成 · 无高危漏洞，2 个中危已记录' }
  };

  // 工作卡的现场动态。lines 是卡片上的最近 3 条，all 是任务详情「动态」页的完整时间线。
  const work = {
    21: { now: '等待你回答', total: 6, lines: [
      { k: 'cmd', text: 'alembic upgrade 0041:0042 --sql | wc -l', st: 'ok', dur: '86 行' },
      { k: 'cmd', text: 'psql -c "SELECT count(*) FROM orders"', st: 'ok', dur: '1,204,331' },
      { k: 'cmd', text: 'psql -c "SELECT count(*) FROM pg_stat_activity WHERE state = \'active\'"', st: 'ok', dur: '37' }
    ] },
    22: { summary: '用时 1 分 48 秒 · 5 条命令 · 未修改文件', total: 5, lines: [
      { k: 'cmd', text: 'docker build -t registry.example.test/shop/api:0.2.2 .', st: 'ok', dur: '1 分 12 秒' },
      { k: 'cmd', text: 'docker run --rm shop/api:0.2.2 pytest -q', st: 'ok', dur: '128 passed' },
      { k: 'cmd', text: 'docker push registry.example.test/shop/api:0.2.2', st: 'ok', dur: '21 秒' }
    ] },
    25: { now: '起草「修复」一节', total: 4, lines: [
      { k: 'cmd', text: 'git log --oneline v0.2.1..HEAD', st: 'ok', dur: '17 个提交' },
      { k: 'read', text: '读取 CHANGELOG.md', st: 'ok' },
      { k: 'edit', text: '编辑 docs/releases/v0.2.2.md', st: 'run', dur: '+38 行' }
    ] },
    26: { now: '扫描 OS 包', total: 9, lines: [
      { k: 'cmd', text: 'trivy --version', st: 'ok', dur: '0.3 秒' },
      { k: 'note', text: '下载漏洞库 54 MB', st: 'ok', dur: '13 秒' },
      { k: 'cmd', text: 'trivy image --severity HIGH,CRITICAL registry.example.test/shop/api:0.2.2', st: 'run', dur: '00:38' }
    ], all: [
      { time: '09:17:13', k: 'handoff', text: '收到交接：部署助手 · #22 构建并推送镜像', st: 'ok' },
      { time: '09:17:14', k: 'note', text: '连接 qa-01（本机 → qa-01）', st: 'ok', dur: '17 秒' },
      { time: '09:17:31', k: 'note', text: '启动 OpenCode · lab/reviewer', st: 'ok' },
      { time: '09:17:33', k: 'cmd', text: 'trivy --version', st: 'ok', dur: '0.3 秒' },
      { time: '09:17:34', k: 'cmd', text: 'trivy image --severity HIGH,CRITICAL registry.example.test/shop/api:0.2.2', st: 'run', dur: '00:38' },
      { time: '09:17:52', k: 'note', text: '下载漏洞库 54 MB', st: 'ok', dur: '13 秒' },
      { time: '09:18:05', k: 'note', text: '拉取镜像 212 MB', st: 'ok' },
      { time: '09:18:09', k: 'report', text: '助手报告：正在处理 · 镜像已拉取，开始扫描 OS 包', st: 'report' },
      { time: '09:18:12', k: 'note', text: '扫描 OS 包 143 个', st: 'run' }
    ] }
  };

  const buildCommands = [
    { time: '09:15:25', k: 'cmd', text: 'git rev-parse --short HEAD', dur: '0.1 秒' },
    { time: '09:15:26', k: 'cmd', text: 'docker version', dur: '0.3 秒' },
    { time: '09:15:27', k: 'cmd', text: 'docker build -t registry.example.test/shop/api:0.2.2 .', dur: '1 分 12 秒' },
    { time: '09:16:39', k: 'cmd', text: 'docker run --rm registry.example.test/shop/api:0.2.2 \\\n  pytest -q tests/orders tests/payments', dur: '11 秒' },
    { time: '09:16:50', k: 'cmd', text: 'docker push registry.example.test/shop/api:0.2.2', dur: '21 秒' }
  ];
  return { bots, conversations, tasks, earlierTasks, doneTasks, work, buildCommands, now: '09:18:12' };
})();
