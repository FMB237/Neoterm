use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::config::NeotermConfig;

#[derive(Parser, Debug)]
#[command(name = "neoterm", version, about = "NeoTerm v0.4 - GPU terminal")]
pub struct Args {
    /// Command / shell to run (overrides config)
    #[arg(short = 'e', long)]
    pub command: Option<String>,

    /// Directory to start the shell in (default: $HOME)
    #[arg(short = 'w', long, value_name = "DIR")]
    pub working_directory: Option<PathBuf>,

    #[command(subcommand)]
    pub cmd: Option<CliCmd>,
}

#[derive(Subcommand, Debug)]
pub enum SessionCmd {
    /// Save current session to a file
    Save {
        /// Session name (default: auto)
        name: Option<String>,
    },
    /// Load a saved session
    Load {
        /// Session name to load
        name: String,
    },
    /// List saved sessions
    List,
    /// Delete a saved session
    Delete {
        /// Session name to delete
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum ThemeCmd {
    /// List available built-in theme presets
    List,
    /// Set the theme preset
    Set {
        /// Preset name (tokyo-night, catppuccin-mocha, dracula, gruvbox-dark, or custom)
        preset: String,
    },
    /// Show current theme configuration
    Show,
}

#[derive(Subcommand, Debug)]
pub enum CliCmd {
    /// Session management
    #[command(subcommand)]
    Session(SessionCmd),
    /// Theme management
    #[command(subcommand)]
    Theme(ThemeCmd),
}

/// Handle session management CLI commands.
pub fn handle_session_cmd(cmd: &SessionCmd) -> Result<()> {
    use crate::session::*;

    match cmd {
        SessionCmd::Save { name } => {
            ensure_sessions_dir()?;
            // We can't build session state without running the app,
            // so we save a placeholder. The actual session is saved on exit.
            // This command mainly creates the sessions directory.
            let session_name = name.as_deref().unwrap_or("default");
            let path = named_session_path(session_name);
            // Write empty session as placeholder (real save happens on exit)
            let empty = SessionState::new();
            empty.save(&path)?;
            println!("Session directory ready at {:?}", sessions_dir());
            println!("Session will be saved on exit as '{}'", session_name);
        }
        SessionCmd::Load { name } => {
            let path = named_session_path(name);
            if !path.exists() {
                anyhow::bail!("Session '{}' not found at {:?}", name, path);
            }
            // Copy to default session file for auto-restore on next launch
            let default = session_file_path();
            if let Some(parent) = default.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&path, &default)?;
            println!("Session '{}' loaded. Will restore on next launch.", name);
        }
        SessionCmd::List => {
            let sessions = list_sessions()?;
            if sessions.is_empty() {
                println!("No saved sessions.");
            } else {
                println!("Saved sessions:");
                for s in sessions {
                    println!("  {}", s);
                }
            }
        }
        SessionCmd::Delete { name } => {
            delete_session(name)?;
            println!("Session '{}' deleted.", name);
        }
    }
    Ok(())
}

/// Handle theme CLI commands.
pub fn handle_theme_cmd(cmd: &ThemeCmd) -> Result<()> {
    use crate::config::Theme;

    match cmd {
        ThemeCmd::List => {
            println!("Built-in theme presets:");
            println!("  tokyo-night      (default)");
            println!("  catppuccin-mocha");
            println!("  dracula");
            println!("  gruvbox-dark");
            println!("\nOr use 'custom' to use the custom colors from your config file.");
        }
        ThemeCmd::Set { preset } => {
            let mut cfg = NeotermConfig::load();
            if preset == "custom" {
                cfg.theme.preset = None;
                println!("Theme set to custom (using config file colors).");
            } else if Theme::preset(preset).is_some() {
                cfg.theme.preset = Some(preset.clone());
                println!("Theme preset set to '{}'.", preset);
            } else {
                anyhow::bail!("Unknown theme preset '{}'. Run 'neoterm theme list' for available presets.", preset);
            }
            cfg.save()?;
            println!("Config saved. Restart neoterm to apply.");
        }
        ThemeCmd::Show => {
            let cfg = NeotermConfig::load();
            if let Some(p) = &cfg.theme.preset {
                println!("Theme preset: {}", p);
            } else {
                println!("Theme preset: custom");
            }
            println!("  background:      {}", cfg.theme.background);
            println!("  foreground:      {}", cfg.theme.foreground);
            println!("  cursor:          {}", cfg.theme.cursor);
            println!("  selection:       {}", cfg.theme.selection);
            println!("  tab_active_bg:   {}", cfg.theme.tab_active_bg);
            println!("  tab_active_fg:   {}", cfg.theme.tab_active_fg);
            println!("  tab_accent:      {}", cfg.theme.tab_accent);
            println!("  tab_bar_border:  {}", cfg.theme.tab_bar_border);
            println!("  tab_bar_bg:      {}", cfg.theme.tab_bar_bg.as_deref().unwrap_or("auto (follows body)"));
            println!("  tab_inactive_fg: {}", cfg.theme.tab_inactive_fg);
            println!("  tab_close_fg:    {}", cfg.theme.tab_close_fg);
            println!("  tab_index_fg:    {}", cfg.theme.tab_index_fg);
            println!("  scrollbar_track: {}", cfg.theme.scrollbar_track);
            println!("  scrollbar_thumb: {}", cfg.theme.scrollbar_thumb);
            println!("  palette:");
            for (i, c) in cfg.theme.palette.iter().enumerate() {
                print!("    [{}] {}", i, c);
                if i % 4 == 3 {
                    println!();
                }
            }
        }
    }
    Ok(())
}

/// Resolve the directory shells start in: `--working-directory` when given
/// (must exist and be a directory), otherwise the user's home.
pub fn resolve_cwd(dir: Option<PathBuf>) -> Result<PathBuf> {
    let Some(dir) = dir else {
        return Ok(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")));
    };
    let path = dir
        .canonicalize()
        .with_context(|| format!("--working-directory: {}", dir.display()))?;
    if !path.is_dir() {
        anyhow::bail!("--working-directory is not a directory: {}", path.display());
    }
    Ok(path)
}
