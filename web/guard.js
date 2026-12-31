// Paints the last used theme before the app itself has loaded, so the window never flashes.
try {
  const theme = localStorage.getItem('tinta-theme');
  if (theme) document.documentElement.dataset.theme = theme;
} catch {}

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

// Windows has no title bar of its own here, so its buttons are drawn in the top bar. They do not
// depend on the app: a window can always be closed, also under a dialog or after a failed start.
if (navigator.userAgent.includes('Windows')) {
  const { invoke, metadata } = window.__TAURI_INTERNALS__ ?? {};
  const call = (cmd) => invoke?.(`plugin:window|${cmd}`, { label: metadata.currentWindow.label });
  const bar = document.createElement('div');
  bar.id = 'window-buttons';
  const add = (cmd, label, path) => {
    const button = document.createElement('button');
    button.className = `window-${cmd}`;
    button.tabIndex = -1; // as in other apps, the keyboard has Alt+F4 and Win+arrows
    button.title = label;
    button.setAttribute('aria-label', label);
    button.innerHTML = `<svg viewBox="0 0 10 10" aria-hidden="true"><path d="${path}"/></svg>`;
    button.addEventListener('mousedown', (ev) => ev.preventDefault()); // the editor keeps the focus
    button.addEventListener('click', () => call(cmd)?.catch((err) => report('window button', err)));
    bar.append(button);
    return button;
  };
  add('minimize', 'Minimize', 'M0 5h10');
  const size = add('toggle_maximize', 'Maximize', 'M.5.5h9v9h-9z');
  add('close', 'Close window', 'm0 0 10 10M10 0 0 10');
  const noteSize = async () => {
    const full = (await call('is_maximized')?.catch(() => false)) === true;
    size.title = full ? 'Restore' : 'Maximize';
    size.setAttribute('aria-label', size.title);
    size.querySelector('path').setAttribute('d', full ? 'M.5 2.5h7v7h-7zM2.5 2.5v-2h7v7h-2' : 'M.5.5h9v9h-9z');
  };
  noteSize();
  window.addEventListener('resize', noteSize);
  window.addEventListener('focus', () => bar.classList.remove('inactive'));
  window.addEventListener('blur', () => bar.classList.add('inactive'));
  // Tauri starts a drag at the press. A quick tap is over by then, which leaves the window believing
  // it is still being dragged, and no later drag works. So here a drag starts once the pointer moves.
  let pressed = null;
  window.addEventListener('mousedown', (ev) => {
    pressed = null;
    if (ev.button !== 0 || !ev.target.hasAttribute?.('data-tauri-drag-region')) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (ev.detail === 2) call('toggle_maximize')?.catch(() => {});
    else pressed = { x: ev.screenX, y: ev.screenY };
  }, true);
  window.addEventListener('mousemove', (ev) => {
    if (!pressed) return;
    if (!(ev.buttons & 1)) pressed = null;
    else if (Math.hypot(ev.screenX - pressed.x, ev.screenY - pressed.y) > 3) {
      pressed = null;
      call('start_dragging')?.catch(() => {});
    }
  }, true);
  window.addEventListener('mouseup', () => { pressed = null; }, true);
  document.documentElement.classList.add('own-window-buttons');
  document.body.append(bar);
}
