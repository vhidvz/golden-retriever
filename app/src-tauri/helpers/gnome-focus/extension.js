// Sends the focused application's name and pid to the Golden Retriever app over the session
// bus. It never sends the window title or any contents, and does nothing when the app is not
// running. Only the desktop focus sense, when the person turns it on, reads the value.

import { Extension } from 'resource:///org/gnome/shell/extensions/extension.js';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const BUS_NAME = 'org.goldenretriever.Focus';
const OBJECT_PATH = '/org/goldenretriever/Focus';
const IFACE = 'org.goldenretriever.Focus';

export default class GoldenRetrieverFocusExtension extends Extension {
  enable() {
    this._focusId = global.display.connect('notify::focus-window', () => this._update());
    this._update();
  }

  disable() {
    if (this._focusId) {
      global.display.disconnect(this._focusId);
      this._focusId = 0;
    }
  }

  _update() {
    const win = global.display.focus_window;
    let app = '';
    let pid = 0;
    if (win) {
      try {
        app = win.get_wm_class_instance?.() || win.get_wm_class?.() || '';
      } catch (_) {
        app = '';
      }
      if (!app) {
        try {
          app = win.get_gtk_application_id?.() || '';
        } catch (_) {
          app = '';
        }
      }
      try {
        pid = win.get_pid?.() ?? 0;
      } catch (_) {
        pid = 0;
      }
    }
    try {
      Gio.DBus.session.call(
        BUS_NAME,
        OBJECT_PATH,
        IFACE,
        'Update',
        new GLib.Variant('(su)', [String(app || ''), Number(pid) || 0]),
        null,
        Gio.DBusCallFlags.NONE,
        200,
        null,
        null,
      );
    } catch (_) {
      // The app is not running or the bus is unavailable; no retry and no stored history.
    }
  }
}
