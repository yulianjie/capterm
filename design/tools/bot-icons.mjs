// 生成 Bot 原型补充图标 design/prototype/bot-icons.js。
// 图标取自 gpui-kit-assets 0.9.0 的 Lucide 目录（与应用 IconName 同源），只收 icons.js 里没有的。
// 用法：node design/tools/bot-icons.mjs [gpui-kit-assets 目录]
// 不带参数时在 ~/.cargo/registry/src/*/gpui-kit-assets-0.9.0 里查找。
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const out = resolve(here, '..', 'prototype', 'bot-icons.js');

const names = [
  'users', 'user-plus', 'user-round', 'star', 'list-checks', 'message-square', 'message-square-plus',
  'messages-square', 'at-sign', 'reply', 'arrow-right-left', 'arrow-right', 'arrow-left', 'chevron-left',
  'hand', 'circle', 'circle-pause', 'circle-stop', 'circle-dashed', 'circle-slash', 'circle-ellipsis',
  'panel-right-open', 'panel-left-open', 'workflow', 'git-fork', 'pin', 'chevrons-down-up', 'inbox',
  'bot-message-square', 'corner-down-right', 'scan-eye', 'grip-horizontal', 'expand', 'shrink', 'menu',
  'layers', 'split', 'forward', 'clipboard-list', 'file-diff', 'rocket', 'book-open-text', 'rotate-ccw',
  'square-pen', 'zoom-in', 'zoom-out', 'scan', 'locate-fixed', 'sliders-horizontal', 'paperclip', 'ban',
  'plug', 'external-link', 'check-check', 'list', 'database', 'package', 'shield-alert', 'square-arrow-out-up-right',
  'text-quote', 'sparkle', 'clock-3', 'archive', 'archive-restore'
];

function findAssets() {
  if (process.argv[2]) return resolve(process.argv[2]);
  const reg = join(homedir(), '.cargo', 'registry', 'src');
  if (!existsSync(reg)) return null;
  for (const idx of readdirSync(reg)) {
    const p = join(reg, idx, 'gpui-kit-assets-0.9.0');
    if (existsSync(p)) return p;
  }
  return null;
}

const assets = findAssets();
if (!assets) {
  console.error('找不到 gpui-kit-assets-0.9.0，请把目录作为参数传入。');
  process.exit(1);
}
const iconsDir = join(assets, 'assets', 'icons');
const existing = readFileSync(resolve(here, '..', 'prototype', 'icons.js'), 'utf8');

const symbols = [];
const missing = [];
for (const name of names) {
  if (existing.includes(`id=\\"i-${name}\\"`)) continue;
  const file = join(iconsDir, `${name}.svg`);
  if (!existsSync(file)) { missing.push(name); continue; }
  const svg = readFileSync(file, 'utf8');
  const inner = svg.replace(/^[\s\S]*?<svg[^>]*>/, '').replace(/<\/svg>\s*$/, '').replace(/\s*\n\s*/g, '');
  symbols.push(`<symbol id="i-${name}" viewBox="0 0 24 24">${inner}</symbol>`);
}

const body = `/* Lucide icons (ISC License, https://lucide.dev), copied from gpui-kit-assets 0.9.0 —
   Bot 原型的补充图标，与应用的 IconName 同源。由 design/tools/bot-icons.mjs 生成：${symbols.length} symbols. */
(function () {
  var sprite = '<svg xmlns="http://www.w3.org/2000/svg" style="display:none" aria-hidden="true">' +
    ${JSON.stringify(symbols.join(''))} + '</svg>';
  document.addEventListener('DOMContentLoaded', function () {
    document.body.insertAdjacentHTML('afterbegin', sprite);
  });
})();
`;
writeFileSync(out, body);
console.log(`bot-icons.js  ${symbols.length} 个图标${missing.length ? `，缺少：${missing.join(', ')}` : ''}`);
