(function (id, css, url, web, expected, inline) {
  function matchesPage() {
    // CDP can retain the creation URL after a popup adopts the client URL.
    if (location.href !== expected) {
      return !web && expected.startsWith('about:blank?createflags=') &&
        self.origin === 'https://steamloopback.host' &&
        location.origin === self.origin && location.pathname === '/index.html';
    }
    return location.protocol !== 'about:' || self.origin === 'null' ||
      self.origin === 'https://steamloopback.host' || self.origin === 'http://steamloopback.host';
  }
  if (!matchesPage()) return;
  // Each CDP evaluation is a fresh closure. Supersede its predecessor even
  // if the head appeared in the meantime and this call can run immediately.
  const pending = Symbol.for('SteamyInjector.pending.' + id);
  if (document[pending]) {
    removeEventListener('DOMContentLoaded', document[pending]);
    delete document[pending];
  }
  function inject() {
    delete document[pending];
    if (!document.head || !matchesPage()) return;
    const existing = document.getElementById(id);
    const tag = css ? (inline !== undefined ? 'style' : 'link') : 'script';
    if (existing) {
      if (css ? !['STYLE', 'LINK'].includes(existing.tagName) : existing.tagName !== 'SCRIPT') return;
      const sameKind = existing.tagName === tag.toUpperCase() && (css || existing.type === 'module');
      const sameSource = inline !== undefined
        ? (css || !existing.src) && existing.textContent === inline
        : (css ? existing.rel === 'stylesheet' && existing.href === url : existing.src === url);
      if (sameKind && sameSource) return;
      existing.remove();
    }
    const el = document.createElement(tag);
    el.id = id;
    if (!css) el.type = 'module';
    if (inline !== undefined) {
      el.textContent = inline;
    } else if (css) {
      el.rel = 'stylesheet'; el.type = 'text/css'; el.href = url;
    } else el.src = url;
    // Steam's resource server may lag its debug port. A failed link or
    // module must not suppress the next startup pass or manual re-injection.
    el.onerror = () => el.remove();
    document.head.append(el);
    if (inline === undefined && web && typeof SteamClient !== 'undefined' && SteamClient.BrowserView &&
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
  if (document.readyState === 'loading' && (web || !document.head)) {
    document[pending] = inject;
    addEventListener('DOMContentLoaded', inject, {once: true});
  } else inject();
})
