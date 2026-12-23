// Both workspaces use the same geometry and control order. Each page owns its actions.
customElements.define('capterm-titlebar', class extends HTMLElement {
  connectedCallback() {
    const bot = this.getAttribute('mode') === 'bot';
    const search = bot ? '搜索会话、助手、任务和消息' : '搜索会话、命令，或输入 user@host / telnet://host';
    const icon = (glyph, size = '') =>
      `<svg class="i ${size}" aria-hidden="true"><use href="#i-${glyph}"/></svg>`;
    const button = (label, glyph, active) =>
      `<button type="button" aria-pressed="${active}" aria-label="${label}模式" title="${label}">
        ${icon(glyph, 'sm')}<span class="ml">${label}</span>
      </button>`;
    this.innerHTML = `
      <div class="tb-left">
        <img class="logo" src="../icon/capterm.svg" alt="">
        <span class="app-name">CapTerm</span>
        <div class="seg-ctl mode-switch" role="group" aria-label="工作模式">
          ${button('终端', 'square-terminal', !bot)}${button('Bot', 'bot', bot)}
        </div>
      </div>
      <button class="quick" id="quick" title="${search} (Ctrl+Shift+P)" aria-label="${search}">
        ${icon('search', 'sm')}<span class="quick-text">${search}</span>
        <span class="kbds"><kbd>Ctrl</kbd><kbd>Shift</kbd><kbd>P</kbd></span>
      </button>
      <div class="tb-right">
        <button class="icon-btn" data-act="toggle-left" title="${bot ? '导航栏' : '文件面板'} (Ctrl+Shift+E)">${icon('panel-left')}</button>
        <button class="icon-btn" data-act="toggle-right" title="${bot ? '右栏' : '会话与监控'} (Ctrl+Shift+B)">${icon('panel-right')}</button>
        <span class="divider-v"></span>
        <button class="icon-btn" id="theme-toggle" data-act="theme" title="切换主题 (Ctrl+Shift+L)">${icon('sun')}</button>
        <button class="icon-btn" id="open-notify" title="通知">${icon('bell')}<span class="badge-dot" hidden></span></button>
        <button class="icon-btn" id="open-settings" title="设置 (Ctrl+,)">${icon('settings')}</button>
        <div class="win-ctl" aria-hidden="true">
          <span>${icon('minus')}</span><span>${icon('square')}</span><span class="close">${icon('x')}</span>
        </div>
      </div>`;
    this.querySelector('.mode-switch [aria-pressed="false"]').onclick = () => {
      const page = bot ? 'index.html' : 'bot.html';
      location.href = `${page}?theme=${document.documentElement.dataset.theme}`;
    };
  }

  update({ theme, left, right, unread = false }) {
    this.querySelector('[data-act="toggle-left"]').setAttribute('aria-pressed', left);
    this.querySelector('[data-act="toggle-right"]').setAttribute('aria-pressed', right);
    const toggle = this.querySelector('#theme-toggle');
    toggle.querySelector('use').setAttribute('href', theme === 'dark' ? '#i-sun' : '#i-moon');
    toggle.title = `切换到${theme === 'dark' ? '浅色' : '深色'}主题 (Ctrl+Shift+L)`;
    this.querySelector('#open-notify .badge-dot').hidden = !unread;
  }
});
