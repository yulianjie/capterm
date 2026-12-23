// 用无头 Chrome / Edge 把原型的各个场景导出为 PNG 画板（2 倍分辨率）。
// 用法：node design/tools/export.mjs [场景名…]，例如 `bot` 只导出 Bot 画板。
// 不带参数时导出全部画板到 design/exports/。画板默认取 prototype/index.html，page 字段可指定其他原型页。
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const designDir = resolve(here, '..');
const outDir = join(designDir, 'exports');
const pageUrl = (name) => pathToFileURL(join(designDir, 'prototype', name)).href;

export const boards = [
  { file: '01-workbench-dark', query: 'scene=workbench&theme=dark&hover=cpu:40' },
  { file: '02-workbench-light-search', query: 'scene=search&theme=light' },
  { file: '03-agent-cli-dark', query: 'scene=agent&theme=dark' },
  { file: '04-fullscreen-tui-light', query: 'scene=tui&theme=light' },
  { file: '05-file-editor-light', query: 'scene=editor&theme=light' },
  { file: '06-drag-upload-dark', query: 'scene=upload&theme=dark' },
  { file: '07-session-jump-dark', query: 'scene=session&theme=dark' },
  { file: '08-import-ssh-config-light', query: 'scene=import&theme=light' },
  { file: '09-first-connect-dark', query: 'scene=connect&theme=dark' },
  { file: '10-settings-light', query: 'scene=settings&theme=light' },
  { file: '11-compact-dark', query: 'scene=workbench&theme=dark', size: [1120, 760] },
  // Bot 协作工作台（design/bot.md 第 14 节）
  { file: '12-bot-group-light', page: 'bot.html', query: 'scene=group&theme=light' },
  { file: '13-bot-task-dark', page: 'bot.html', query: 'scene=task&theme=dark&context=low' },
  { file: '14-bot-dm-light', page: 'bot.html', query: 'scene=dm&theme=light' },
  { file: '15-bot-done-standard-dark', page: 'bot.html', query: 'scene=done&theme=dark&tab=members', size: [1280, 800] },
  { file: '16-bot-compact-light', page: 'bot.html', query: 'scene=group&theme=light', size: [1024, 720] },
  { file: '17-bot-narrow-dark', page: 'bot.html', query: 'scene=group&theme=dark&right=overlay', size: [820, 640] },
  { file: '18-bot-minimal-light', page: 'bot.html', query: 'scene=group&theme=light', size: [560, 760] },
  { file: '19-bot-new-dark', page: 'bot.html', query: 'scene=new&theme=dark&project=shop-api' },
  { file: '20-bot-conversation-settings-light', page: 'bot.html', query: 'scene=group&theme=light&dialog=settings', size: [1024, 720] },
  { file: '21-bot-new-assistant-light', page: 'bot.html', query: 'scene=group&theme=light&dialog=new-assistant', size: [1200, 800] },
  { file: '22-bot-edit-assistant-dark', page: 'bot.html', query: 'scene=dm&theme=dark&dialog=edit-assistant', size: [560, 720] },
  { file: '23-bot-history-light', page: 'bot.html', query: 'scene=group&theme=light&position=history', size: [1024, 720] },
  { file: '24-startup-mode-dark', page: 'startup.html', query: 'theme=dark', size: [1024, 640] },
  { file: '25-bot-project-dark', page: 'bot.html', query: 'scene=group&theme=dark&dialog=project&environment=ssh', size: [1024, 720] },
  { file: '26-bot-archive-light', page: 'bot.html', query: 'scene=done&theme=light&archive=1&projects=expanded', size: [1024, 720] },
  { file: '27-bot-project-folders-light', page: 'bot.html', query: 'scene=done&theme=light&projects=expanded', size: [1280, 820] },
  { file: '28-bot-image-attachments-light', page: 'bot.html', query: 'scene=done&theme=light&project=capterm&attachment=1', size: [1280, 820] },
  { file: '29-bot-command-preview', page: 'bot.html', query: 'scene=group&commands=preview&strip=closed', size: [1024, 720] },
  { file: '30-bot-command-details', page: 'bot.html', query: 'scene=group&commands=open&strip=closed', size: [1024, 720] },
  { file: '31-bot-interrupted-summary-dark', page: 'bot.html', query: 'scene=done&review=interrupted&theme=dark&right=closed', size: [1200, 820] },
  { file: '32-bot-approval-narrow-light', page: 'bot.html', query: 'scene=group&review=approval&theme=light&strip=open', size: [520, 760] },
  { file: '33-bot-interrupted-task-dark', page: 'bot.html', query: 'scene=done&review=interrupted&theme=dark&tab=detail&right=docked', size: [1200, 800] },
  { file: '34-bot-summary-hover-light', page: 'bot.html', query: 'scene=done&review=interrupted&theme=light&hover=result', size: [520, 760] },
  { file: '35-bot-workspace-mapping-dark', page: 'bot.html', query: 'scene=done&theme=dark&project=shop-api&dialog=mapping', size: [1024, 720] },
  { file: '36-bot-decision-paused-light', page: 'bot.html', query: 'scene=done&theme=light&review=decision', size: [960, 720] },
  { file: '37-bot-assistant-project-light', page: 'bot.html', query: 'scene=done&project=shop-api&dialog=edit-assistant&assistant=db', size: [1200, 800] },
  { file: '38-bot-assistant-menu-light', page: 'bot.html', query: 'scene=done&project=shop-api&menu=assistant', size: [1100, 800] },
  { file: '39-bot-conversation-model-light', page: 'bot.html', query: 'scene=done&dialog=composer-model', size: [1100, 800] },
  { file: '40-bot-file-preview-light', page: 'bot.html', query: 'scene=done&theme=light&file=report' },
  { file: '41-bot-file-drawer-dark', page: 'bot.html', query: 'scene=done&theme=dark&file=log', size: [820, 700] },
  { file: '42-bot-file-terminal-light', query: 'scene=editor&theme=light&file=log' }
];

const candidates = [
  process.env.CHROME,
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome',
  '/usr/bin/chromium'
].filter(Boolean);
const browser = candidates.find((p) => existsSync(p));
if (!browser) {
  console.error('找不到 Chrome 或 Edge，请用 CHROME 环境变量指定浏览器路径。');
  process.exit(1);
}

mkdirSync(outDir, { recursive: true });
const only = process.argv.slice(2);
for (const b of boards.filter((x) => !only.length || only.some((o) => x.file.includes(o)))) {
  const [w, h] = b.size || [1440, 900];
  const out = join(outDir, `${b.file}.png`);
  execFileSync(browser, [
    '--headless=new', '--disable-gpu', ...(b.page === 'bot.html' ? [] : ['--hide-scrollbars']),
    '--force-device-scale-factor=2', `--window-size=${w},${h}`,
    '--virtual-time-budget=4000', `--screenshot=${out}`,
    `${pageUrl(b.page || 'index.html')}?${b.query}&static=1`
  ], { stdio: 'ignore' });
  console.log(`${b.file}.png  ${Math.round(statSync(out).size / 1024)} KB`);
}
