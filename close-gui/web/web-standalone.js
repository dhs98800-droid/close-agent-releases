/* v3.2 close web: standalone browser-shell companion.
 * Loaded AFTER the five app slices on both the desktop shell and the browser
 * (close web). In a browser it exposes a small status line + window.CloseWeb
 * API (backend origin, /healthz, /api/web/info) without touching the chat UI.
 * Every DOM access is guarded so the file is harmless in the desktop WebView
 * and in the headless JS acceptance runner.
 *
 * v4.0.1: the old fixed dark pill (bottom-right, #close-web-badge with its own
 * <style>) covered the AI-generated notice and ignored the light/dark tokens.
 * The metadata now renders into the sidebar footer's .app-meta slot: in flow,
 * monochrome tokens, ellipsis on narrow widths, hidden with the sidebar on
 * narrow windows (version stays available in the command-palette Help panel). */
(function () {
  'use strict';
  var inDesktop = !!(window.__TAURI__ || window.__TAURI_INTERNALS__ || window.__CLOSE_DESKTOP__);
  var api = {
    mode: inDesktop ? 'desktop' : 'web',
    backend: (window.location && window.location.origin) || '',
    health: null,
    info: null,
    online: typeof navigator === 'undefined' ? true : navigator.onLine !== false,
    lastError: null
  };
  function token() {
    try {
      if (window.__API_TOKEN__) return window.__API_TOKEN__;
      var h = (window.location && window.location.hash) || '';
      var m = h.match(/token=([^&]+)/);
      return m ? decodeURIComponent(m[1]) : '';
    } catch (e) { return ''; }
  }
  function getJson(path, auth) {
    if (typeof fetch !== 'function') return Promise.reject(new Error('fetch unavailable'));
    var opts = { method: 'GET', cache: 'no-store', headers: {} };
    if (auth) {
      var t = token();
      if (t) opts.headers['Authorization'] = 'Bearer ' + t;
    }
    return fetch(path, opts).then(function (r) {
      if (!r.ok) throw new Error(path + ' -> HTTP ' + r.status);
      return r.json();
    });
  }
  function refreshHealth() {
    return getJson('/healthz', false).then(function (h) {
      api.health = h; api.lastError = null; render();
      return h;
    }).catch(function (e) { api.lastError = String(e && e.message || e); render(); throw e; });
  }
  function refreshInfo() {
    return getJson('/api/web/info', true).then(function (i) {
      api.info = i; render();
      return i;
    }).catch(function (e) { api.lastError = String(e && e.message || e); render(); throw e; });
  }
  function ensureMeta() {
    var el = document.getElementById('close-web-badge');
    if (!el) {
      el = document.createElement('div');
      el.id = 'close-web-badge';
      el.className = 'app-meta';
      if (document.body) document.body.appendChild(el);
    }
    if (!el.querySelector || !el.querySelector('.label')) {
      el.innerHTML = '<span class="dot" aria-hidden="true"></span><span class="label"></span>';
    }
    return el;
  }
  function render() {
    try {
      if (!document || !document.body) return;
      var el = ensureMeta();
      if (!el) return;
      el.classList.toggle('offline', !api.online);
      el.classList.toggle('secure', window.location && window.location.protocol === 'https:');
      var version = (api.info && api.info.version) ? 'v' + api.info.version : '';
      var text = '';
      if (api.mode === 'desktop') {
        text = version || 'Close Agent';
      } else {
        text = (api.info && api.info.tls) ? 'Web · TLS' : 'Web';
        if (version) text += ' · ' + version;
      }
      var health = api.health && api.health.status ? String(api.health.status) : '';
      if (!api.online) text += ' · offline';
      else if (health && health !== 'ok') text += ' · ' + health;
      var label = el.querySelector('.label');
      if (label) label.textContent = text;
      var title = api.mode === 'desktop' ? 'Close Agent' : 'Close Web';
      if (version) title += ' · ' + version;
      if (!api.online) title += ' · offline';
      else if (health) title += ' · ' + health;
      el.title = title;
      el.setAttribute('data-close-mode', api.mode);
      document.documentElement.setAttribute('data-close-mode', api.mode);
    } catch (e) { /* decorative only */ }
  }
  function start() {
    try {
      render();
      refreshHealth().catch(function () {});
      refreshInfo().catch(function () {});
      if (typeof window.addEventListener === 'function') {
        window.addEventListener('online', function () { api.online = true; render(); refreshHealth().catch(function () {}); });
        window.addEventListener('offline', function () { api.online = false; render(); });
      }
      if (typeof setInterval === 'function') {
        setInterval(function () { refreshHealth().catch(function () {}); }, 30000);
      }
    } catch (e) { /* never break the app shell */ }
  }
  window.CloseWeb = {
    mode: api.mode,
    endpoint: api.backend,
    state: api,
    token: token,
    refreshHealth: refreshHealth,
    refreshInfo: refreshInfo,
    render: render
  };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start);
  } else {
    start();
  }
})();
