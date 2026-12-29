// Boot diagnostics: surface early frontend errors to stderr/log file in debug and release.
function report(kind, detail) {
  try {
    const payload = `${new Date().toISOString()} ${kind}: ${detail}`;
    if (window.__TAURI_INTERNALS__?.invoke) {
      window.__TAURI_INTERNALS__.invoke('frontend_log', { message: payload }).catch(() => {});
    }
    console.error(payload);
  } catch {}
}
window.addEventListener('error', (ev) => {
  report('error', `${ev.message || ev.error || 'unknown'} @ ${ev.filename || ''}:${ev.lineno || 0}:${ev.colno || 0}\n${ev.error?.stack || ''}`);
});
window.addEventListener('unhandledrejection', (ev) => {
  report('unhandledrejection', `${ev.reason?.message || ev.reason}\n${ev.reason?.stack || ''}`);
});
