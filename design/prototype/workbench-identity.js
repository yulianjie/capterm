// Shared title-bar contents for the terminal and Bot prototypes.
customElements.define('capterm-identity', class extends HTMLElement {
  connectedCallback() {
    const bot = this.getAttribute('mode') === 'bot';
    const button = (label, glyph, active) =>
      `<button type="button" aria-pressed="${active}" aria-label="${label}模式" title="${label}">
        <svg class="i sm" aria-hidden="true"><use href="#i-${glyph}"/></svg><span class="ml">${label}</span>
      </button>`;
    this.innerHTML = `<img class="logo" src="../icon/capterm.svg" alt="">
      <span class="app-name">CapTerm</span>
      <div class="seg-ctl mode-switch" role="group" aria-label="工作模式">
        ${button('终端', 'square-terminal', !bot)}${button('Bot', 'bot', bot)}
      </div>`;
    this.querySelector('[aria-pressed="false"]').onclick = () => {
      const page = bot ? 'index.html' : 'bot.html';
      location.href = `${page}?theme=${document.documentElement.dataset.theme}`;
    };
  }
});
