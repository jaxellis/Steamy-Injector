(function (id, css, url, web, expected, inline) {
  function inject() {
    if (!document.head) return;
    // CDP retains the popup creation URL after Steam adopts the opener's document URL.
    if (location.href !== expected && !(
        !web && expected.startsWith('about:blank?createflags=') &&
        self.origin === 'https://steamloopback.host' &&
        location.origin === self.origin && location.pathname === '/index.html'
    )) return;
    if (location.protocol === 'about:' && self.origin !== 'null' &&
        self.origin !== 'https://steamloopback.host' && self.origin !== 'http://steamloopback.host') return;
    const existing = document.getElementById(id);
    if (existing) {
      if (inline !== undefined
          ? existing.tagName === (css ? 'STYLE' : 'SCRIPT') && existing.textContent === inline
          : (css ? existing.href : existing.src) === url) return;
      existing.remove();
    }
    if (inline !== undefined) {
      const el = document.createElement(css ? 'style' : 'script');
      el.id = id;
      if (!css) el.type = 'module';
      el.textContent = inline;
      document.head.append(el);
      return;
    }
    const el = document.createElement(css ? 'link' : 'script');
    el.id = id;
    if (css) { el.rel = 'stylesheet'; el.type = 'text/css'; el.href = url; }
    else { el.type = 'module'; el.src = url; }
    // Steam's resource server may lag its debug port. A failed link or
    // module must not suppress the next startup pass or manual re-injection.
    el.onerror = () => el.remove();
    document.head.append(el);
    if (web && typeof SteamClient !== 'undefined' && SteamClient.BrowserView &&
        typeof SteamClient.BrowserView.RegisterForMessageFromParent !== 'undefined' &&
        performance.getEntriesByType('navigation')[0]?.type !== 'reload' &&
        !document.head.dataset.steamyInjectorChecked) {
      document.head.dataset.steamyInjectorChecked = '1';
      fetch('https://steamloopback.host', { signal: AbortSignal.timeout(3000), mode: 'no-cors' })
        .catch(function (err) {
          if (err.name === 'TypeError' && location.href === expected) location.reload();
        });
    }
  }
  if (document.readyState === 'loading' && (web || !document.head))
    addEventListener('DOMContentLoaded', inject, {once: true});
  else inject();
})
