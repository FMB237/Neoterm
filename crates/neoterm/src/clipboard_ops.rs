use arboard::Clipboard;
#[cfg(target_os = "linux")]
use arboard::{GetExtLinux, LinuxClipboardKind, SetExtLinux};

use crate::state::{App, WindowState};

impl App {
fn do_copy(&mut self, ws: &mut WindowState) {
        let text = match ws.tabs.active().and_then(|t| t.copy_text()) {
            Some(s) => s,
            None => return,
        };
        let chars = text.chars().count();
        match self.clipboard() {
            Some(cb) => {
                if let Err(e) = cb.set_text(text) {
                    log::error!("copy failed: {e}");
                    return;
                }
                self.set_toast(ws, format!("copied \u{00b7} {chars} chars"));
            }
            None => log::error!("copy failed: no clipboard"),
        }
    }
    
    pub(super) fn do_paste(&mut self, ws: &mut WindowState) {
        let text = match self.clipboard() {
            Some(cb) => match cb.get_text() {
                Ok(s) => s,
                Err(e) => {
                    log::error!("paste failed: {e}");
                    return;
                }
            },
            None => return,
        };
        let chars = text.chars().count();
        self.write_paste(ws, text);
        self.set_toast(ws, format!("pasted \u{00b7} {chars} chars"));
    }
    
    #[cfg(target_os = "linux")]
    /// X11 middle-click: paste the PRIMARY selection buffer.
    pub(super) fn do_paste_primary(&mut self, ws: &mut WindowState) {
        let text = match self.clipboard() {
            Some(cb) => match cb.get().clipboard(LinuxClipboardKind::Primary).text() {
                Ok(s) => s,
                Err(e) => {
                    log::error!("primary paste failed: {e}");
                    return;
                }
            },
            None => return,
        };
        let chars = text.chars().count();
        self.write_paste(ws, text);
        self.set_toast(ws, format!("pasted \u{00b7} {chars} chars"));
    }
    
    #[cfg(target_os = "linux")]
    /// X11 select-to-copy: mirror the active selection into PRIMARY.
    pub(super) fn copy_primary(&mut self, ws: &mut WindowState) {
        let has_sel = ws
            .tabs
            .active()
            .map(|t| t.has_selection())
            .unwrap_or(false);
        if !has_sel {
            return;
        }
        let text = match ws.tabs.active().and_then(|t| t.copy_text()) {
            Some(s) => s,
            None => return,
        };
        if let Some(cb) = self.clipboard() {
            if let Err(e) = cb.set().clipboard(LinuxClipboardKind::Primary).text(text) {
                log::error!("primary copy failed: {e}");
            }
        }
    }
    
    /// Shared paste core: normalize newlines, honor bracketed paste.
    pub(super) fn write_paste(&mut self, ws: &mut WindowState, text: String) {
        if text.is_empty() {
            return;
        }
        let Some(tab) = ws.tabs.active() else {
            return;
        };
        let body = text.replace("\r\n", "\r").replace('\n', "\r");
        if tab.bracketed_paste() {
            tab.write(b"\x1b[200~");
            tab.write(body.as_bytes());
            tab.write(b"\x1b[201~");
        } else {
            tab.write(body.as_bytes());
        }
    }
}
