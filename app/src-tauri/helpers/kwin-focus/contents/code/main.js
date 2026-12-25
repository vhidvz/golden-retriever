// KWin script: sends only the active window's application class/name and pid to the Golden
// Retriever app over the session bus. The window title and contents are never read or sent.

function sendFocus() {
  const win = workspace.activeWindow;
  if (!win) {
    return;
  }
  let app = '';
  try {
    app = win.resourceClass || win.resourceName || win.desktopFileName || '';
  } catch (_) {
    app = '';
  }
  if (!app) {
    return;
  }
  let pid = 0;
  try {
    pid = win.pid || 0;
  } catch (_) {
    pid = 0;
  }
  callDBus('org.goldenretriever.Focus', '/org/goldenretriever/Focus', 'org.goldenretriever.Focus', 'Update', String(app), Number(pid) || 0);
}

if (workspace.windowActivated) {
  workspace.windowActivated.connect(sendFocus);
} else if (workspace.clientActivated) {
  workspace.clientActivated.connect(sendFocus);
}
sendFocus();
