use crate::config::NeotermConfig;

#[cfg(target_os = "windows")]
use winit::platform::windows::WindowAttributesExtWindows;
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesExtMacOS;

/// Apply transparency and blur settings to window attributes.
pub(crate) fn apply_window_effects(attrs: winit::window::WindowAttributes, cfg: &NeotermConfig) -> winit::window::WindowAttributes {
    let mut attrs = attrs;
    
    // Apply transparency (0.0 = opaque, >0 = transparent)
    if cfg.transparency > 0.0 {
        attrs = attrs.with_transparent(true);
    }
    
    // Apply blur effect based on platform and config
    if cfg.blur != "none" {
        #[cfg(target_os = "windows")]
        {
            if cfg.blur == "acrylic" || cfg.blur == "auto" {
                // Windows 11 acrylic blur
                attrs = attrs.with_blur(true);
            }
        }
        #[cfg(target_os = "macos")]
        {
            if cfg.blur == "acrylic" || cfg.blur == "auto" {
                // macOS vibrancy/blur
                attrs = attrs.with_titlebar_transparent(true);
                // Note: Full window vibrancy requires additional NSView setup
            }
        }
    }
    
    attrs
}
