# NeoTerm Keybindings

Auto-generated from `crates/neoterm/src/input.rs`.

## Tab & Window Management

| Keys | Action |
|------|--------|
| `Ctrl+Shift+T` | New tab |
| `Ctrl+Shift+W` | Close pane (last pane closes tab) |
| `Ctrl+Shift+N` | New window |
| `Ctrl+Tab` | Next tab |
| `Ctrl+Shift+Tab` | Previous tab |
| `Ctrl+1 … Ctrl+9` | Select tab number 1–9 |

## Splits & Focus

| Keys | Action |
|------|--------|
| `Ctrl+Shift+E` | Split vertically (side-by-side) |
| `Ctrl+Shift+O` | Split horizontally (stacked) |
| `Alt+↑ / ↓ / ← / →` | Move focus to neighboring pane |
| `Ctrl+Shift+Z` | Toggle pane zoom (fullscreen/restore) |

## Clipboard

| Keys | Action |
|------|--------|
| `Ctrl+Shift+C` | Copy selection to system clipboard |
| `Ctrl+Shift+V` | Paste from system clipboard |

## Font Size (session-only)

| Keys | Action |
|------|--------|
| `Ctrl+Shift++` | Increase font size |
| `Ctrl+Shift+-` | Decrease font size |
| `Ctrl+Shift+0` | Reset font size to configured default |

## Tab Title

| Keys | Action |
|------|--------|
| `Ctrl+Shift+R` | Rename active tab (Enter commits, Ctrl+U clears, Esc cancels) |
| `Ctrl+Shift+U` | Release pinned title back to live OSC title |

## Search

| Keys | Action |
|------|--------|
| `Ctrl+Shift+F` | Open search overlay (type to filter, Enter next match, Shift+Enter previous, Esc closes) |
| `Alt+R` | Toggle regex mode (the query is a regular expression) |
| `Alt+W` | Toggle whole-word mode (`\b` boundaries around the query) |
| `Alt+C` | Toggle case-sensitive matching |

The active options light up as markers inside the search pill: `.*` (regex),
`ab|` (whole word), `Aa` (case-sensitive). `bad-regex` appears in red when the
pattern does not compile, and the overlay reports zero matches instead of
highlighting garbage.

## Command Palette

| Keys | Action |
|------|--------|
| `Ctrl+Shift+P` | Open fuzzy-searchable command palette (arrows navigate, Enter selects, Esc closes) |

## Copy Mode (Vi-style)

| Keys | Action |
|------|--------|
| `Ctrl+Shift+Space` | Toggle copy mode |
| `↑` / `K` | Move cursor up |
| `↓` / `J` | Move cursor down |
| `←` / `H` | Move cursor left |
| `→` / `L` | Move cursor right |
| `PageUp` | Page up |
| `PageDown` | Page down |
| `Home` | Move to start |
| `End` | Move to end |
| `v` | Start character selection |
| `V` | Start line selection |
| `y` | Copy selection and exit |
| `Esc` / `q` / `Ctrl+C` | Exit without copying |

## Performance HUD

| Keys | Action |
|------|--------|
| `Ctrl+Shift+Alt+F` | Toggle performance HUD overlay (frame time, FPS, dirty panes) |

## Context Menu

| Keys | Action |
|------|--------|
| Right-click / `Shift+F10` | Open context menu at cursor position |
| `↑` / `↓` | Navigate menu items |
| `Enter` | Execute selected action |
| `Esc` | Close menu |

The context menu adapts to what's under the cursor:
- **Tab bar**: Close Tab
- **Terminal body with selection**: Copy, Search for Selection, Clear Selection
- **Terminal body (always)**: Paste (if clipboard has text), Split Vertically, Split Horizontally, Close Pane (if >1 pane)

