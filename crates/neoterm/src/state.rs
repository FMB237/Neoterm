use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use arboard::Clipboard;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::event::Modifiers;
use winit::event_loop::EventLoopProxy;
use winit::window::{CursorIcon, Window, WindowId};

use crate::config::NeotermConfig;
use crate::hud::HudStats;
use crate::palette::PaletteState;
use crate::renderer::Renderer;
use crate::search::SearchState;
use crate::tab::{CellRect, PaneId, SplitDir};
use crate::tabs::Tabs;
use crate::session::SessionState;

/// Per-window state for multiple window support.
pub(super) struct WindowState {
    pub(super) window: Arc<Window>,
    pub(super) renderer: Renderer,
    pub(super) tabs: Tabs,
    // Per-window UI state
    pub(super) last_titles: Vec<String>,
    pub(super) last_active: usize,
    pub(super) blink_timer: Instant,
    pub(super) blink_on: bool,
    pub(super) last_blink_state: bool,
    pub(super) force_draw: bool,
    pub(super) last_strip: bool,
    pub(super) bell_flash_until: Option<Instant>,
    pub(super) toast: Option<(String, Instant)>,
    pub(super) rename: Option<RenameState>,
    pub(super) search: Option<SearchState>,
    pub(super) copymode: Option<CopymodeState>,
    pub(super) broadcast: bool,
    pub(super) palette: Option<PaletteState>,
    /// Right-click context menu.
    pub(super) context_menu: Option<ContextMenuState>,
    // Mouse state
    pub(super) cursor_pos: Option<PhysicalPosition<f64>>,
    pub(super) selecting: bool,
    pub(super) left_held: bool,
    pub(super) press_app_mouse: bool,
    pub(super) anchor: Option<(PaneId, i32, usize)>,
    pub(super) click_count: u32,
    pub(super) last_click_at: Instant,
    pub(super) scroll_drag: Option<f32>,
    pub(super) press_app_middle: bool,
    pub(super) press_pane: Option<PaneId>,
    pub(super) press_local: Option<(usize, usize)>,
    pub(super) split_drag: Option<SplitDrag>,
    pub(super) tab_drag: Option<usize>,
    pub(super) pane_drag: Option<(usize, PaneId)>,
    pub(super) split_cursor: Option<CursorIcon>,
    // Performance HUD state (D6)
    pub(super) hud_visible: bool,
    pub(super) hud_stats: Option<HudStats>,
    pub(super) last_frame_time: Option<Instant>,
}

pub(super) struct App {
    pub(super) windows: HashMap<WindowId, WindowState>,
    pub(super) cfg: NeotermConfig,
    /// Directory every shell starts in (from `--working-directory`, else
    /// `$HOME`). Launch-time only: a config reload never moves the shell.
    pub(super) cwd: PathBuf,
    /// Session-only font zoom override; `None` follows `cfg.font_size`.
    /// Config reloads keep an active zoom instead of snapping back.
    pub(super) font_override: Option<f32>,
    pub(super) mods: Modifiers,
    pub(super) config_rx: Option<std::sync::mpsc::Receiver<()>>,
    pub(super) _watcher: Option<notify::RecommendedWatcher>,
    pub(super) proxy: EventLoopProxy<()>,
    /// Long-lived clipboard handle. On X11 the clipboard content is hosted
    /// by our process, so this is kept alive for the whole session instead
    /// of opening/closing per operation.
    pub(super) clipboard: Option<Clipboard>,
    /// Whether a session was loaded and should be saved on exit.
    pub(super) session_loaded: bool,
    /// Loaded session state to restore in `resumed`.
    pub(super) pending_session: Option<SessionState>,
}

/// Divider drag state. The parent rect never changes under ratio changes,
/// so drag math needs no re-layout.
pub(super) struct SplitDrag {
    pub(super) tab: usize,
    pub(super) path: Vec<bool>,
    pub(super) dir: SplitDir,
    pub(super) parent: CellRect,
}

/// Live tab rename: which tab is being edited and the text so far.
pub(super) struct RenameState {
    pub(super) tab: usize,
    pub(super) text: String,
    /// The prefilled title is still untouched: the first keystroke
    /// replaces it (like selected text in a rename field).
    pub(super) fresh: bool,
}

/// Vi-style copy mode state.
pub(super) struct CopymodeState {
    /// Origin pane and cursor position when entering copymode.
    pub(super) pane: PaneId,
    /// Cursor position within the grid (row from top of viewport, col).
    pub(super) cursor: (usize, usize),
    /// Selection anchor (row, col) if selecting, else None.
    pub(super) anchor: Option<(usize, usize)>,
    /// Whether we're in line selection mode (V).
    pub(super) line_mode: bool,
    /// Scroll offset from top of history (0 = viewport bottom).
    pub(super) scroll_offset: usize,
}

/// Right-click context menu state.
pub(super) struct ContextMenuState {
    /// Screen position (physical pixels) where the menu opened.
    pub(super) pos: (f64, f64),
    /// Which pane and cell the menu belongs to.
    pub(super) pane: PaneId,
    pub(super) cell: (usize, usize),
    /// Menu items: (label, action id). The action id maps to handlers.
    pub(super) items: Vec<(String, ContextMenuAction)>,
    /// Currently highlighted item index.
    pub(super) selected: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContextMenuAction {
    Copy,
    Paste,
    OpenUrl,
    SearchSelection,
    ClearSelection,
    SplitV,
    SplitH,
    ClosePane,
}

