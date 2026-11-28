use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use cosmic_text::{AttrsList, BufferLine, LineEnding, Style, UnderlineStyle, Weight};
use glyphon::{
    Attrs, Buffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping, SwashCache,
    TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
};
use wgpu::{
    CommandEncoderDescriptor, CompositeAlphaMode, Device, DeviceDescriptor, Instance,
    InstanceDescriptor, LoadOp, MultisampleState, Operations, PresentMode,
    RenderPassColorAttachment, RenderPassDescriptor, RequestAdapterOptions, Surface,
    SurfaceConfiguration, TextureFormat, TextureUsages, TextureViewDescriptor,
};
use winit::{dpi::LogicalSize, window::Window};

use crate::config::NeotermConfig;
use crate::mouse;
use crate::tab::{CellRect, PaneId, RowContent};
use vte::ansi::CursorShape;

/// One pane's drawable content for a frame: grid rect (body-relative
/// cells) plus resolved rows. Built per frame in main from the tab layout.
pub struct PaneDraw {
    pub id: PaneId,
    pub rect: CellRect,
    pub rows: Vec<RowContent>,
    /// Cursor cell as (viewport row, grid column, cursor shape). `None`
    /// when hidden or scrolled away.
    pub cursor: Option<(usize, usize, CursorShape)>,
    /// This pane holds the keyboard focus (outlined; the others recede).
    pub focused: bool,
    /// Whether this pane is visible in the current viewport (lazy rendering).
    /// Invisible panes skip text shaping/upload.
    pub visible: bool,
}

/// Viewport scroll state driving the scrollbar (built per frame in main).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollState {
    /// Total scrollback history lines.
    pub history: usize,
    /// Lines scrolled up (0 = live view).
    pub offset: usize,
    /// Viewport height in rows.
    pub rows: usize,
    /// Active pane rect (grid cells): the track lives inside it.
    /// None falls back to the full body (should not happen in practice).
    pub pane: Option<CellRect>,
}

/// Max background rects per frame: selection + scrollbar + per-cell bg.
/// Rows clamp at 200 and vivid apps rarely exceed a few segments per row;
/// overflow is truncated (documented, never crashes).
const MAX_BG_RECTS: usize = 2048;
const SEL_VERTS_PER_RECT: usize = 6;
const SEL_FLOATS_PER_VERT: usize = 6;

/// Body padding in logical pixels at scale 1. Symmetric so the grid sits
/// in an even frame instead of hugging the window edges.
pub const PAD_X: f32 = 12.0;
pub const PAD_TOP: f32 = 10.0;
pub const PAD_BOTTOM: f32 = 10.0;
/// Tab strip: left inset and minimum height (logical px at scale 1).
/// The strip grows with the font so large zoom levels never clip labels.
pub const TAB_LEFT: f32 = 12.0;
pub const STRIP_MIN_H: f32 = 32.0;
/// Terminal line height as a multiple of the font size.
pub const LINE_HEIGHT: f32 = 1.35;

/// One colored 2D vertex for the selection-background pass. Alpha lets
/// chrome (selection, dividers, scrollbar) blend softly into the body
/// instead of stamping hard color blocks.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct SelVertex {
    pos: [f32; 2],
    col: [f32; 4],
}

/// Most command rows the palette will ever show, however tall the window is.
/// Beyond this the list scrolls instead of turning into a full-screen wall.
const PALETTE_MAX_ROWS: usize = 10;

/// Panel geometry for the command palette, computed once per frame so the
/// background quads and the shaped text agree. `capacity` is how many command
/// rows fit on this window; `drawn` is how many are actually shown (fewer when
/// the filter has fewer matches).
struct PaletteLayout {
    /// Panel rect in physical pixels: (x0, y0, x1, y1).
    panel: (f32, f32, f32, f32),
    pad: f32,
    line_h: f32,
    capacity: usize,
    drawn: usize,
}

impl PaletteLayout {
    /// Top edge of the label line for the `rel`-th visible row.
    fn item_top(&self, rel: usize) -> f32 {
        // Line 0 is the query, line 1 the separator; each item is
        // label + description + blank gap.
        self.panel.1 + self.pad + (2 + 3 * rel) as f32 * self.line_h
    }
}

const SEL_SHADER: &str = r#"
struct Vin {
    @location(0) pos: vec2<f32>,
    @location(1) col: vec4<f32>,
};
struct Vout {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
};
@vertex
fn vs(v: Vin) -> Vout {
    var o: Vout;
    o.pos = vec4<f32>(v.pos, 0.0, 1.0);
    o.col = v.col;
    return o;
}
@fragment
fn fs(@location(0) col: vec4<f32>) -> @location(0) vec4<f32> {
    return col;
}
"#;

pub struct Renderer {
    device: Device,
    queue: wgpu::Queue,
    surface: Surface<'static>,
    surface_config: SurfaceConfiguration,
    instance: Instance,
    font_system: FontSystem,
    swash_cache: SwashCache,
    viewport: Viewport,
    atlas: TextAtlas,
    text_renderer: TextRenderer,
    tab_buffer: Buffer,
    /// Toast label (copy / paste confirmation), drawn over the body.
    toast_buffer: Buffer,
    /// Search bar buffer (query + match count), drawn in the tab strip.
    search_buffer: Buffer,
    /// Command palette buffer (query + filtered commands), drawn as centered overlay.
    palette_buffer: Buffer,
    /// Context menu buffer, drawn at cursor position.
    context_menu_buffer: Buffer,
    /// HUD overlay stats (frame time, FPS, dirty pane count), drawn in corner.
    hud_buffer: Buffer,
    /// Text buffers + shaped-row caches per pane id (rebuilt on row-count
    /// change; pruned when panes close).
    pane_buffers: HashMap<PaneId, Vec<Buffer>>,
    pane_rows: HashMap<PaneId, Vec<RowContent>>,
    window: Arc<Window>,
    bg: wgpu::Color,
    /// Visual-bell clear color: the body background tinted toward the
    /// cursor color.
    flash_bg: wgpu::Color,
    /// Visual bell active for this frame.
    flash: bool,
    fg: Color,
    font_size: f32,
    /// Resolved font family; `None` = cosmic-text's generic `Monospace`.
    font_family: Option<String>,
    /// Cursor block color (0..1 RGB, linear).
    cursor_rgb: [f32; 3],
    /// Body background as a quad color (0..1 RGB, linear) — used for the
    /// scrim that recedes unfocused panes.
    bg_quad: [f32; 3],
    /// Theme quad colors (0..1 RGB): selection, scrollbar, tab strip,
    /// active-tab accent.
    sel_bg: [f32; 3],
    track_bg: [f32; 3],
    thumb_bg: [f32; 3],
    strip_bg: [f32; 3],
    tab_accent: [f32; 3],
    /// Tab-strip text colors: active / inactive / close mark / index badge.
    tab_active_fg: Color,
    tab_inactive_fg: Color,
    tab_close_fg: Color,
    tab_index_fg: Color,
    /// Body background as a glyph color (hides the close mark at rest).
    bg_glyph: Color,
    /// Hairline under the tab strip.
    tab_bar_border: [f32; 3],
    /// Active tab pill background (from theme `tab_active_bg`).
    tab_active_bg: [f32; 3],
    /// Surface of the copy/paste toast.
    toast_bg: [f32; 3],
    // Perf gate: skip cosmic-text shaping when content is unchanged.
    last_tab_text: String,
    /// Hovered tab (the close mark is revealed on it).
    last_hover: Option<usize>,
    /// Measured monospace advance in layout units (None until a non-empty
    /// row has been shaped; falls back to the 0.62 heuristic).
    measured_advance: Option<f32>,
    /// Solid-rect pipeline for backgrounds (cell bg, selection, scrollbar).
    bg_pipeline: wgpu::RenderPipeline,
    bg_buffer: wgpu::Buffer,
}

impl Renderer {
    pub async fn new(
        window: Arc<Window>,
        event_loop: &winit::event_loop::ActiveEventLoop,
        cfg: &NeotermConfig,
    ) -> Self {
        let physical_size = window.inner_size();

        let instance = Instance::new(InstanceDescriptor::new_with_display_handle(Box::new(
            event_loop.owned_display_handle(),
        )));
        let adapter = instance
            .request_adapter(&RequestAdapterOptions::default())
            .await
            .expect("no GPU adapter");
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor::default())
            .await
            .expect("request device");

        let surface = instance
            .create_surface(window.clone())
            .expect("create surface");
        let swapchain_format = TextureFormat::Bgra8UnormSrgb;

        // Query supported alpha modes and pick the best available.
        // PreMultiplied enables compositor blending (transparency), Opaque is fallback.
        let caps = surface.get_capabilities(&adapter);
        let alpha_mode = caps
            .alpha_modes
            .iter()
            .copied()
            .find(|m| *m == CompositeAlphaMode::PreMultiplied)
            .or_else(|| caps.alpha_modes.first().copied())
            .unwrap_or(CompositeAlphaMode::Opaque);

        let surface_config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: swapchain_format,
            width: physical_size.width.max(1),
            height: physical_size.height.max(1),
            present_mode: PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &surface_config);
        log::info!("Using alpha mode: {:?}", alpha_mode);

        // High-quality font system for proper ligatures, kerning, and international
        // text support. Ghostty-level text rendering.
        let mut font_system = FontSystem::new();
        let swash_cache = SwashCache::new();
        let cache = Cache::new(&device);
        let viewport = Viewport::new(&device, &cache);
        let mut atlas = TextAtlas::new(&device, &queue, &cache, swapchain_format);
        let text_renderer =
            TextRenderer::new(&mut atlas, &device, MultisampleState::default(), None);

        let font_family = resolve_family(&mut font_system, &cfg.font_family);
        let font_size = cfg.font_size;
        // Use a slightly taller line height (1.35) for better readability and cursor positioning
        let line_height = font_size * LINE_HEIGHT;
        let mut tab_buffer = Buffer::new(&mut font_system, Metrics::new(font_size, line_height));
        let toast_buffer = Buffer::new(&mut font_system, Metrics::new(font_size, line_height));
        let search_buffer = Buffer::new(&mut font_system, Metrics::new(font_size, line_height));
        let mut palette_buffer = Buffer::new(&mut font_system, Metrics::new(font_size, line_height));
        let mut context_menu_buffer = Buffer::new(&mut font_system, Metrics::new(font_size, line_height));
        let hud_buffer = Buffer::new(&mut font_system, Metrics::new(font_size, line_height));
        tab_buffer.set_size(Some(2000.0), Some(40.0));
        // The palette breaks its own lines, so it must never wrap: a fixed
        // buffer width would re-wrap labels on narrow panels or large fonts.
        palette_buffer.set_size(None, None);
        context_menu_buffer.set_size(None, None);

        // Solid-rect pipeline for selection backgrounds.
        let sel_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("neoterm-bg"),
            source: wgpu::ShaderSource::Wgsl(SEL_SHADER.into()),
        });
        let sel_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("neoterm-bg-layout"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let bg_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("neoterm-bg"),
            layout: Some(&sel_layout),
            vertex: wgpu::VertexState {
                module: &sel_shader,
                entry_point: Some("vs"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: (SEL_FLOATS_PER_VERT * 4) as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4],
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &sel_shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: swapchain_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let bg_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("neoterm-bg-verts"),
            size: (MAX_BG_RECTS * SEL_VERTS_PER_RECT * SEL_FLOATS_PER_VERT * 4) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut renderer = Self {
            device,
            queue,
            surface,
            surface_config,
            instance,
            font_system,
            swash_cache,
            viewport,
            atlas,
            text_renderer,
            tab_buffer,
            toast_buffer,
            search_buffer,
            palette_buffer,
            context_menu_buffer,
            hud_buffer,
            pane_buffers: HashMap::new(),
            pane_rows: HashMap::new(),
            window,
            bg: cfg.bg_wgpu(),
            flash_bg: flash_color(cfg),
            flash: false,
            fg: cfg.fg_glyphon(),
            font_size,
            font_family,
            cursor_rgb: cursor_color(cfg),
            bg_quad: bg_color(cfg),
            sel_bg: cfg.theme.selection_quad(),
            track_bg: cfg.theme.scrollbar_track_quad(),
            thumb_bg: cfg.theme.scrollbar_thumb_quad(),
            strip_bg: cfg.theme.tab_bar_bg_quad(),
            tab_accent: cfg.theme.tab_accent_quad(),
            tab_active_bg: cfg.theme.tab_active_bg_quad(),
            tab_active_fg: cfg.theme.tab_active_fg_glyphon(),
            tab_inactive_fg: cfg.theme.tab_inactive_fg_glyphon(),
            tab_close_fg: cfg.theme.tab_close_fg_glyphon(),
            tab_index_fg: cfg.theme.tab_index_fg_glyphon(),
            bg_glyph: cfg.theme.bg_glyphon(),
            tab_bar_border: cfg.theme.tab_bar_border_quad(),
            toast_bg: cfg.theme.tab_active_bg_quad(),
            last_tab_text: String::new(),
            last_hover: None,
            measured_advance: None,
            bg_pipeline,
            bg_buffer,
        };
        // Measure the real advance up front so the first grid estimate
        // already matches the font (and any configured family).
        renderer.measured_advance = renderer.probe_advance();
        renderer
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.device, &self.surface_config);
        // Force a re-shape next frame (scale may have changed).
        self.last_tab_text.clear();
        self.pane_rows.clear();
        self.window.request_redraw();
    }

    pub fn apply_config(&mut self, cfg: &NeotermConfig) {
        self.bg = cfg.bg_wgpu();
        self.flash_bg = flash_color(cfg);
        self.fg = cfg.fg_glyphon();
        self.cursor_rgb = cursor_color(cfg);
        self.bg_quad = bg_color(cfg);
        self.sel_bg = cfg.theme.selection_quad();
        self.track_bg = cfg.theme.scrollbar_track_quad();
        self.thumb_bg = cfg.theme.scrollbar_thumb_quad();
        self.strip_bg = cfg.theme.tab_bar_bg_quad();
        self.tab_accent = cfg.theme.tab_accent_quad();
        self.tab_active_bg = cfg.theme.tab_active_bg_quad();
        self.tab_active_fg = cfg.theme.tab_active_fg_glyphon();
        self.tab_inactive_fg = cfg.theme.tab_inactive_fg_glyphon();
        self.tab_close_fg = cfg.theme.tab_close_fg_glyphon();
        self.tab_index_fg = cfg.theme.tab_index_fg_glyphon();
        self.bg_glyph = cfg.theme.bg_glyphon();
        self.tab_bar_border = cfg.theme.tab_bar_border_quad();
        self.toast_bg = cfg.theme.tab_active_bg_quad();
        // Family is resolved against the installed fonts; a missing family
        // falls back to generic monospace instead of a proportional face.
        let family = resolve_family(&mut self.font_system, &cfg.font_family);
        let family_changed = family != self.font_family;
        self.font_family = family;
        // Any config change forces re-shape (colors/font may differ).
        self.last_tab_text.clear();
        self.pane_rows.clear();
        if family_changed || (cfg.font_size - self.font_size).abs() > f32::EPSILON {
            self.font_size = cfg.font_size;
            let m = Metrics::new(self.font_size, self.font_size * LINE_HEIGHT);
            for bufs in self.pane_buffers.values_mut() {
                for buf in bufs {
                    buf.set_metrics(m);
                }
            }
            let m2 = Metrics::new(self.font_size, self.font_size * 1.3);
            self.tab_buffer.set_metrics(m2);
            self.measured_advance = self.probe_advance();
        }
    }

    /// Visual bell: flash the body background for one frame.
    pub fn set_flash(&mut self, on: bool) {
        self.flash = on;
    }

    /// Runtime font zoom (session-only): retargets every text buffer and
    /// re-measures the advance so grid/hit-testing follow the new face.
    pub fn set_font_size(&mut self, size: f32) {
        let size = size.clamp(6.0, 48.0);
        if (size - self.font_size).abs() < 0.01 {
            return;
        }
        self.font_size = size;
        let m = Metrics::new(size, size * LINE_HEIGHT);
        for bufs in self.pane_buffers.values_mut() {
            for buf in bufs {
                buf.set_metrics(m);
            }
        }
        self.tab_buffer.set_metrics(Metrics::new(size, size * 1.3));
        // Overlays use the same metrics as the body, or they keep the font
        // size they were built with after a zoom.
        self.toast_buffer.set_metrics(m);
        self.search_buffer.set_metrics(m);
        self.palette_buffer.set_metrics(m);
        self.context_menu_buffer.set_metrics(m);
        self.hud_buffer.set_metrics(m);
        self.last_tab_text.clear();
        self.pane_rows.clear();
        self.measured_advance = self.probe_advance();
        log::info!("font size: {size:.1}pt");
        self.window.request_redraw();
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }
    
    /// Update theme colors from config.
    pub fn update_theme(&mut self, cfg: &crate::config::NeotermConfig) {
        self.bg = cfg.bg_wgpu();
        self.flash_bg = crate::renderer::flash_color(cfg);
        self.fg = cfg.fg_glyphon();
        self.font_size = cfg.font_size;
        self.font_family = crate::renderer::resolve_family(&mut self.font_system, &cfg.font_family);
        self.cursor_rgb = crate::renderer::cursor_color(cfg);
        self.bg_quad = crate::renderer::bg_color(cfg);
        self.sel_bg = cfg.theme.selection_quad();
        self.track_bg = cfg.theme.scrollbar_track_quad();
        self.thumb_bg = cfg.theme.scrollbar_thumb_quad();
        self.strip_bg = cfg.theme.tab_bar_bg_quad();
        self.tab_accent = cfg.theme.tab_accent_quad();
        self.tab_active_bg = cfg.theme.tab_active_bg_quad();
        self.tab_active_fg = cfg.theme.tab_active_fg_glyphon();
        self.tab_inactive_fg = cfg.theme.tab_inactive_fg_glyphon();
        self.tab_close_fg = cfg.theme.tab_close_fg_glyphon();
        self.tab_index_fg = cfg.theme.tab_index_fg_glyphon();
        self.bg_glyph = cfg.theme.bg_glyphon();
        self.tab_bar_border = cfg.theme.tab_bar_border_quad();
        self.toast_bg = cfg.theme.toast_bg_quad();
        // Force re-shape of tab bar with new colors
        self.last_tab_text.clear();
        self.window.request_redraw();
    }

    /// Shape a throwaway run to get the real advance for the current face.
    /// Falls back to `None` (0.62em heuristic) only if shaping yields one
    /// glyph or less.
    fn probe_advance(&mut self) -> Option<f32> {
        let family = match self.font_family.as_deref() {
            Some(name) => Family::Name(name),
            None => Family::Monospace,
        };
        let metrics = Metrics::new(self.font_size, self.font_size * LINE_HEIGHT);
        let mut buf = Buffer::new(&mut self.font_system, metrics);
        buf.set_size(Some(4000.0), Some(metrics.line_height));
        let attrs = Attrs::new().family(family).color(Color::rgb(255, 255, 255));
        buf.set_text("MMMMMMMMMMMMMMMMMMMM", &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.font_system, false);
        for run in buf.layout_runs() {
            if run.glyphs.len() >= 2 {
                let first = run.glyphs[0].x;
                let last = run.glyphs[run.glyphs.len() - 1].x;
                let adv = (last - first) / (run.glyphs.len() - 1) as f32;
                if adv > 0.0 {
                    return Some(adv);
                }
            }
        }
        None
    }

    /// Line height in physical pixels at the current scale.
    fn line_height(&self, scale: f32) -> f32 {
        self.font_size * LINE_HEIGHT * scale
    }

    /// Height of the tab strip in layout units: grows with the font so
    /// labels and the active-tab accent never clip at large zoom levels.
    fn strip_height(&self) -> f32 {
        (self.font_size * 1.3 + 16.0).max(STRIP_MIN_H)
    }

    /// Monospace advance in layout units: measured from shaped glyphs when
    /// available, otherwise the 0.62em heuristic.
    fn advance(&self) -> f32 {
        self.measured_advance.unwrap_or(self.font_size * 0.62)
    }

    /// Terminal body geometry in physical pixels: (cell_w, line_h, left, top).
    /// Must stay in sync with the TextArea placement in `draw`.
    /// `strip` = tab strip visible: hidden strips give the body the full
    /// window minus a small top padding.
    pub fn body_geometry(&self, scale: f32, strip: bool) -> (f32, f32, f32, f32) {
        (
            self.advance() * scale,
            self.line_height(scale),
            PAD_X * scale,
            if strip {
                self.strip_height() * scale
            } else {
                PAD_TOP * scale
            },
        )
    }

    /// Grid cells fitting in a window, using the same geometry as drawing
    /// and hit-testing. This is the single source of truth for reflows
    /// (window resize, font zoom, strip show/hide).
    pub fn grid_size(
        &self,
        width_px: u32,
        height_px: u32,
        scale: f32,
        strip: bool,
    ) -> (u16, u16) {
        let (cell_w, line_h, left, top) = self.body_geometry(scale, strip);
        let cols = ((width_px as f32 - 2.0 * left) / cell_w.max(1.0)).floor();
        let rows = ((height_px as f32 - top - PAD_BOTTOM * scale) / line_h.max(1.0)).floor();
        (
            (cols.max(20.0) as u16).min(400),
            (rows.max(5.0) as u16).min(200),
        )
    }

    /// Command-palette panel geometry. The panel is sized to the window and
    /// capped at [`PALETTE_MAX_ROWS`]: the old code sized it from the number
    /// of matches, so 32 commands asked for a panel taller than the screen
    /// and most of the list was clipped away.
    fn palette_layout(&self, w: f32, h: f32, scale: f32, matches: usize) -> PaletteLayout {
        let cell = self.advance() * scale;
        let line_h = self.font_size * LINE_HEIGHT * scale;
        let pad = 14.0 * scale;

        let margin = 24.0 * scale;
        let max_h = (h - margin * 2.0).max(line_h * 10.0);
        let max_w = (w - margin * 2.0).max(cell * 24.0);
        let panel_w = (45.0 * cell).max(150.0).min(max_w);

        // Line 0 is the query, line 1 the separator, then label +
        // description + gap for each row.
        let max_lines = (((max_h - pad * 2.0) / line_h).floor() as usize).max(4);
        let capacity = ((max_lines - 1) / 3).clamp(1, PALETTE_MAX_ROWS);
        let drawn = capacity.min(matches.max(1));
        let panel_h = pad * 2.0 + (3 * drawn + 1) as f32 * line_h;
        let x0 = (w - panel_w) / 2.0;
        let y0 = ((h - panel_h) / 2.0).max(margin * 0.5);

        PaletteLayout {
            panel: (x0, y0, x0 + panel_w, y0 + panel_h),
            pad,
            line_h,
            capacity,
            drawn,
        }
    }

    /// Build a cosmic-text attrs list for one row: default fg + per-span
    /// overrides (color, bold, italic, underline) in the configured family.
    fn row_attrs(defaults: &Attrs, family: Family<'_>, row: &RowContent) -> AttrsList {        let mut list = AttrsList::new(defaults);
        for (range, style) in &row.spans {
            let (r, g, b) = style.fg;
            let mut attrs = Attrs::new().family(family).color(Color::rgb(r, g, b));
            if style.bold {
                attrs = attrs.weight(Weight::BOLD);
            }
            if style.italic {
                attrs = attrs.style(Style::Italic);
            }
            if style.underline {
                attrs = attrs.underline(UnderlineStyle::Single);
            }
            if style.hyperlink.is_some() {
                attrs = attrs.underline(UnderlineStyle::Single);
            }
            list.add_span(range.clone(), &attrs);
        }
        list
    }

    pub fn draw(
        &mut self,
        titles: &[String],
        active: usize,
        hover: Option<usize>,
        toast: Option<&str>,
        panes: &[PaneDraw],
        dividers: &[CellRect],
        scroll: ScrollState,
        strip: bool,
        // (query, match_count, current_match_1based, active option markers)
        search: Option<(&str, usize, usize, &str)>,
        mut palette: Option<&mut crate::palette::PaletteState>,
        // Context menu: (x, y, items, selected_index)
        context_menu: Option<&crate::ContextMenuState>,
        hud: Option<&crate::HudStats>,
    ) {
        let scale = self.window.scale_factor() as f32;
        let w = self.surface_config.width;
        let h = self.surface_config.height;

        self.viewport.update(
            &self.queue,
            Resolution {
                width: w,
                height: h,
            },
        );

        // Tab bar text (single source of truth shared with hit-testing),
        // styled in pieces: active segment bold + accent, close marks and
        // the `+` mark muted, everything else dimmed inactive.
        let family = match self.font_family.as_deref() {
            Some(name) => Family::Name(name),
            None => Family::Monospace,
        };
        let mut tab_text = mouse::tab_bar_text(titles);
        if tab_text.is_empty() {
            tab_text = " NeoTerm ".to_string();
        }
        // The hover state is part of the cache key: it changes the styling
        // of the close marks, so the strip is re-shaped when it changes.
        if tab_text != self.last_tab_text || hover != self.last_hover {
            let spans_info = mouse::tab_spans(titles);
            let active_range = mouse::active_title_range(titles, active);
            // Inactive tabs: muted color, normal weight
            let base = Attrs::new().family(family).color(self.tab_inactive_fg);
            // Active tab: bright white for contrast against pill background
            let active_attrs = Attrs::new()
                .family(family)
                .color(Color::rgb(255, 255, 255))
                .weight(Weight::BOLD);
            // Hovered inactive tab: slightly brighter than base
            let hover_attrs = Attrs::new()
                .family(family)
                .color(self.tab_active_fg)
                .weight(Weight::NORMAL);
            let close_attrs = Attrs::new().family(family).color(self.tab_close_fg);
            // The close mark is invisible until its tab is hovered: it is
            // drawn in the background color, but the cell is always there,
            // so the hit target never moves.
            let hidden_attrs = Attrs::new().family(family).color(self.bg_glyph);
            let index_attrs = Attrs::new().family(family).color(self.tab_index_fg);
            // Partition the text at every span edge; each piece takes the
            // innermost style (close mark, then index badge, then active).
            let mut cuts = vec![
                0,
                tab_text.len(),
                active_range.start,
                active_range.end,
                spans_info.plus.start,
                spans_info.plus.end,
            ];
            for xr in spans_info.indices.iter().chain(spans_info.closes.iter()) {
                cuts.push(xr.start);
                cuts.push(xr.end);
            }
            cuts.sort_unstable();
            cuts.dedup();
            let spans: Vec<(&str, Attrs)> = cuts
                .windows(2)
                .filter_map(|w| {
                    let (a, b) = (w[0], w[1]);
                    if a >= b {
                        return None;
                    }
                    let piece = tab_text.get(a..b)?;
                    let in_active = active_range.start < active_range.end
                        && a >= active_range.start
                        && b <= active_range.end;
                    let is_plus = spans_info.plus.start < spans_info.plus.end
                        && a >= spans_info.plus.start
                        && b <= spans_info.plus.end;
                    let close_idx = spans_info.closes.iter().position(|xr| {
                        xr.start <= a && b <= xr.end
                    });
                    let is_index = spans_info
                        .indices
                        .iter()
                        .any(|xr| xr.start <= a && b <= xr.end);
                    // Check if this piece belongs to the hovered inactive tab
                    let is_hovered_inactive = hover.is_some()
                        && hover != Some(active)
                        && spans_info.indices.iter().enumerate().any(|(i, xr)| {
                            Some(i) == hover && xr.start <= a && b <= xr.end
                        });
                    let attrs = if is_plus {
                        close_attrs.clone()
                    } else if let Some(i) = close_idx {
                        if Some(i) == hover {
                            close_attrs.clone()
                        } else {
                            hidden_attrs.clone()
                        }
                    } else if is_index {
                        index_attrs.clone()
                    } else if in_active {
                        active_attrs.clone()
                    } else if is_hovered_inactive {
                        hover_attrs.clone()
                    } else {
                        base.clone()
                    };
                    Some((piece, attrs))
                })
                .collect();
            self.tab_buffer.set_rich_text(spans, &base, Shaping::Advanced, None);
            self.tab_buffer.shape_until_scroll(&mut self.font_system, false);
            self.last_tab_text = tab_text.clone();
            self.last_hover = hover;
        }
        
        // Palette: shape query + the visible window of commands when the
        // palette is active. The panel size is computed first so the text and
        // the background quads below use the same geometry.
        let mut palette_layout: Option<PaletteLayout> = None;
        if let Some(p) = palette.as_deref_mut() {
            if p.visible {
                let layout = self.palette_layout(w as f32, h as f32, scale, p.filtered.len());
                p.set_visible_rows(layout.capacity);
                palette_layout = Some(layout);
            }
        }

        if let (Some(palette), Some(layout)) = (palette.as_deref(), palette_layout.as_ref()) {
            if palette.visible {
                let family = match self.font_family.as_deref() {
                    Some(name) => Family::Name(name),
                    None => Family::Monospace,
                };
                let base = Attrs::new().family(family).color(self.tab_active_fg);
                let cell = self.advance() * scale;
                let inner_cols =
                    (((layout.panel.2 - layout.panel.0) - layout.pad * 2.0) / cell).floor().max(10.0)
                        as usize;

                let query_attrs = Attrs::new()
                    .family(family)
                    .color(Color::rgb(255, 255, 255))
                    .weight(Weight::BOLD);
                let selected_attrs = Attrs::new()
                    .family(family)
                    .color(Color::rgb(255, 255, 255))
                    .weight(Weight::BOLD);
                let desc_attrs = Attrs::new().family(family).color(Color::rgb(140, 140, 140));

                let total = palette.filtered.len();
                let mut lines: Vec<(String, Attrs)> = Vec::new();

                // Query bar: " > query" with a right-aligned "selected/total"
                // counter, which doubles as the scroll position indicator.
                let counter = if total == 0 {
                    String::new()
                } else {
                    format!("{}/{}", palette.selected.min(total - 1) + 1, total)
                };
                let query_line = format!(" > {}", palette.query);
                let spaces = inner_cols
                    .saturating_sub(query_line.chars().count() + counter.chars().count())
                    .max(1);
                lines.push((
                    format!("{}{}{}", query_line, " ".repeat(spaces), counter),
                    query_attrs,
                ));
                lines.push((String::new(), base.clone()));

                // Only the visible window is shaped: a 30-command list used
                // to be laid out in full every frame.
                let visible = palette.visible_range();
                for list_pos in visible.clone() {
                    let cmd = &palette.commands[palette.filtered[list_pos]];
                    let is_selected = list_pos == palette.selected;

                    let label = format!(
                        "{}{}",
                        if is_selected { "▸ " } else { "  " },
                        cmd.label
                    );
                    let label_line = if cmd.keybinds.is_empty() {
                        label
                    } else {
                        let gap = inner_cols
                            .saturating_sub(label.chars().count() + cmd.keybinds.chars().count())
                            .max(2);
                        format!("{}{}{}", label, " ".repeat(gap), cmd.keybinds)
                    };
                    lines.push((
                        truncate_chars(&label_line, inner_cols),
                        if is_selected {
                            selected_attrs.clone()
                        } else {
                            base.clone()
                        },
                    ));
                    lines.push((
                        truncate_chars(&format!("      {}", cmd.description), inner_cols),
                        desc_attrs.clone(),
                    ));
                    if list_pos + 1 < visible.end {
                        lines.push((String::new(), base.clone()));
                    }
                }

                // "No results" when the filter matches nothing.
                if total == 0 && !palette.query.is_empty() {
                    lines.push(("  No results".to_string(), desc_attrs));
                }

                // One shaped string, one span per line. cosmic-text joins the
                // span *texts*, so the newline has to live inside a span: a
                // '\n' pushed between spans is dropped and every row collapses
                // onto one wrapped line.
                let mut text = String::new();
                let mut spans: Vec<(std::ops::Range<usize>, Attrs)> =
                    Vec::with_capacity(lines.len());
                let last = lines.len().saturating_sub(1);
                for (i, (line, attrs)) in lines.iter().enumerate() {
                    let start = text.len();
                    text.push_str(line);
                    if i < last {
                        text.push('\n');
                    }
                    spans.push((start..text.len(), attrs.clone()));
                }
                let rich: Vec<(&str, Attrs)> = spans
                    .iter()
                    .map(|(range, attrs)| (&text[range.clone()], attrs.clone()))
                    .collect();

                self.palette_buffer.set_rich_text(rich, &base, Shaping::Advanced, None);
                self.palette_buffer.shape_until_scroll(&mut self.font_system, false);
            }
        }
        
        // Per-pane row buffers: reshape only rows whose content changed
        // (text, spans, selection range, or background). Caches are keyed
        // by pane id and pruned when panes close.
        self.pane_buffers.retain(|id, _| panes.iter().any(|p| p.id == *id));
        self.pane_rows.retain(|id, _| panes.iter().any(|p| p.id == *id));
        let defaults = Attrs::new().family(family).color(self.fg);
        let m = Metrics::new(self.font_size, self.font_size * LINE_HEIGHT);
        for pane in panes {
            // Lazy rendering: skip text shaping for invisible panes.
            if !pane.visible {
                continue;
            }
            let bufs = self.pane_buffers.entry(pane.id).or_default();
            while bufs.len() < pane.rows.len() {
                let mut buf = Buffer::new(&mut self.font_system, m);
                buf.set_size(Some(4000.0), Some(m.line_height));
                bufs.push(buf);
            }
            bufs.truncate(pane.rows.len());
            let cached = self.pane_rows.entry(pane.id).or_default();
            if cached.len() != pane.rows.len() {
                *cached = vec![RowContent::empty(); pane.rows.len()];
            }
            for (i, row) in pane.rows.iter().enumerate() {
                if cached[i] == *row {
                    continue;
                }
                let attrs = Self::row_attrs(&defaults, family, row);
                let buf = &mut bufs[i];
                if buf.lines.is_empty() {
                    buf.lines.push(BufferLine::new(
                        row.text.clone(),
                        LineEnding::None,
                        attrs,
                        Shaping::Advanced,
                    ));
                } else {
                    buf.lines[0].set_text(row.text.clone(), LineEnding::None, attrs);
                    buf.lines.truncate(1);
                }
                buf.shape_until_scroll(&mut self.font_system, false);
                cached[i] = row.clone();
            }
        }

        // Measure the real monospace advance from shaped glyphs (drives
        // mouse->cell mapping). Falls back to the heuristic until a row
        // with at least two glyphs has been shaped.
        if self.measured_advance.is_none() {
            'outer: for bufs in self.pane_buffers.values() {
                for buf in bufs {
                    for run in buf.layout_runs() {
                        if run.glyphs.len() >= 2 {
                            let first = run.glyphs[0].x;
                            let last = run.glyphs[run.glyphs.len() - 1].x;
                            let adv = (last - first) / (run.glyphs.len() - 1) as f32;
                            if adv > 0.0 {
                                self.measured_advance = Some(adv);
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }

        let (cell_w, line_h, body_left, body_top) = self.body_geometry(scale, strip);
        // Center the strip label in its band; grows with the font.
        let tab_top = ((body_top - self.font_size * 1.3 * scale) / 2.0).max(2.0);
        let tab_left = TAB_LEFT * scale;

        // Background rects in physical pixels, drawn under the text in order:
        // tab strip first (skipped when hidden), then per-cell backgrounds,
        // selection, scrollbar.
        let mut bg_verts: Vec<SelVertex> = Vec::new();
        // Ghostty-style tab strip: subtle background, pill for active tab,
        // subtle hover for inactive tabs.
        if strip {
            // Full strip background (slightly different from body for depth)
            push_quad(
                &mut bg_verts,
                0.0,
                0.0,
                w as f32,
                body_top,
                w as f32,
                h as f32,
                with_alpha(self.strip_bg, 1.0),
            );
            // Hairline separator at bottom of strip
            let hair = scale.max(1.0);
            push_quad(
                &mut bg_verts,
                0.0,
                body_top - hair,
                w as f32,
                body_top,
                w as f32,
                h as f32,
                with_alpha(self.tab_bar_border, 1.0),
            );

            // Compute tab regions for pill/hover rendering
            let regions = mouse::tab_regions(titles, self.advance(), tab_left, scale);

            // Render inactive tab hover backgrounds first (behind active pill)
            if let Some(hover_idx) = hover {
                if hover_idx < titles.len() && hover_idx != active {
                    if let Some(&(x0, x1)) = regions.get(hover_idx) {
                        let pill_h = (body_top * 0.65).max(self.font_size * 1.1 * scale);
                        let pill_y = (body_top - pill_h) / 2.0;
                        let _radius = (pill_h / 2.0).min(8.0 * scale);
                        // Draw rounded pill using multiple quads (simulated)
                        let pad = 4.0 * scale;
                        push_quad(
                            &mut bg_verts,
                            x0 + pad,
                            pill_y,
                            x1 - pad,
                            pill_y + pill_h,
                            w as f32,
                            h as f32,
                            with_alpha(self.tab_active_bg, 0.15),
                        );
                    }
                }
            }

            // Active tab pill (Ghostty-style filled rounded background)
            if !titles.is_empty() && active < titles.len() {
                if let Some(&(x0, x1)) = regions.get(active) {
                    let pill_h = (body_top * 0.7).max(self.font_size * 1.2 * scale);
                    let pill_y = (body_top - pill_h) / 2.0;
                    let pad = 4.0 * scale;
                    // Main pill body
                    push_quad(
                        &mut bg_verts,
                        x0 + pad,
                        pill_y,
                        x1 - pad,
                        pill_y + pill_h,
                        w as f32,
                        h as f32,
                        with_alpha(self.tab_active_bg, 1.0),
                    );
                    // Accent underline (thinner, at bottom of pill)
                    push_quad(
                        &mut bg_verts,
                        x0 + pad + 2.0 * scale,
                        pill_y + pill_h - 2.0 * scale,
                        x1 - pad - 2.0 * scale,
                        pill_y + pill_h,
                        w as f32,
                        h as f32,
                        with_alpha(self.tab_accent, 1.0),
                    );
                }
            }
        }
        // Dividers own a full grid cell for layout/hit-testing, but are
        // painted as a hairline centered in that cell: the gap reads as a
        // seam, not a painted bar.
        let seam = (1.0 * scale).max(1.0);
        for d in dividers {
            let x0 = body_left + d.col as f32 * cell_w;
            let y0 = body_top + d.row as f32 * line_h;
            let cw = d.cols.max(1) as f32 * cell_w;
            let ch = d.rows.max(1) as f32 * line_h;
            let (sx0, sx1, sy0, sy1) = if d.cols <= d.rows {
                // Vertical seam (1 column wide).
                let x = x0 + (cw - seam) / 2.0;
                (x, x + seam, y0, y0 + ch)
            } else {
                // Horizontal seam (1 row tall).
                let y = y0 + (ch - seam) / 2.0;
                (x0, x0 + cw, y, y + seam)
            };
            push_quad(
                &mut bg_verts,
                sx0,
                sy0,
                sx1,
                sy1,
                w as f32,
                h as f32,
                with_alpha(self.thumb_bg, 0.7),
            );
        }
        for pane in panes {
            let ox = body_left + pane.rect.col as f32 * cell_w;
            let oy = body_top + pane.rect.row as f32 * line_h;
            // Cursor: drawn before the text, so the glyph sits on top
            // of it (inverse video) and stays readable. Different shapes:
            // Block fills the cell, Underline draws a bottom bar, Beam draws
            // a thin vertical bar, HollowBlock draws the cell outline,
            // Hidden draws nothing.
            if let Some((row, col, shape)) = pane.cursor {
                match shape {
                    CursorShape::Block => {
                        let x0 = ox + col as f32 * cell_w;
                        let y0 = oy + row as f32 * line_h;
                        push_quad(
                            &mut bg_verts,
                            x0,
                            y0,
                            x0 + cell_w,
                            y0 + line_h,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                    }
                    CursorShape::Underline => {
                        let underline_h = (line_h * 0.2).max(2.0);
                        let x0 = ox + col as f32 * cell_w;
                        let y0 = oy + (row as f32 + 1.0) * line_h - underline_h;
                        push_quad(
                            &mut bg_verts,
                            x0,
                            y0,
                            x0 + cell_w,
                            y0 + underline_h,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                    }
                    CursorShape::Beam => {
                        let beam_w = (cell_w * 0.2).max(1.0);
                        let x0 = ox + col as f32 * cell_w;
                        let y0 = oy + row as f32 * line_h;
                        push_quad(
                            &mut bg_verts,
                            x0,
                            y0,
                            x0 + beam_w,
                            y0 + line_h,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                    }
                    CursorShape::HollowBlock => {
                        let border = (cell_w * 0.1).max(1.0);
                        let x0 = ox + col as f32 * cell_w;
                        let y0 = oy + row as f32 * line_h;
                        let x1 = x0 + cell_w;
                        let y1 = y0 + line_h;
                        // Top, bottom, left, right borders.
                        push_quad(
                            &mut bg_verts,
                            x0,
                            y0,
                            x1,
                            y0 + border,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                        push_quad(
                            &mut bg_verts,
                            x0,
                            y1 - border,
                            x1,
                            y1,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                        push_quad(
                            &mut bg_verts,
                            x0,
                            y0,
                            x0 + border,
                            y1,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                        push_quad(
                            &mut bg_verts,
                            x1 - border,
                            y0,
                            x1,
                            y1,
                            w as f32,
                            h as f32,
                            with_alpha(self.cursor_rgb, 1.0),
                        );
                    }
                    CursorShape::Hidden => {}
                }
            }
            for (i, row) in pane.rows.iter().enumerate() {
                let y0 = oy + i as f32 * line_h;
                let y1 = y0 + line_h;
                for (lo, hi, (r, g, b)) in &row.bg_rects {
                    push_quad(
                        &mut bg_verts,
                        ox + *lo as f32 * cell_w,
                        y0,
                        ox + (*hi + 1) as f32 * cell_w,
                        y1,
                        w as f32,
                        h as f32,
                        [
                            crate::config::NeotermConfig::srgb8_to_linear(*r),
                            crate::config::NeotermConfig::srgb8_to_linear(*g),
                            crate::config::NeotermConfig::srgb8_to_linear(*b),
                            1.0,
                        ],
                    );
                }
            }
        }
        for pane in panes {
            let ox = body_left + pane.rect.col as f32 * cell_w;
            let oy = body_top + pane.rect.row as f32 * line_h;
            for (i, row) in pane.rows.iter().enumerate() {
                let Some((lo, hi)) = row.sel_cols else {
                    continue;
                };
                let x0 = ox + lo as f32 * cell_w;
                let x1 = ox + (hi + 1) as f32 * cell_w;
                let y0 = oy + i as f32 * line_h;
                let y1 = y0 + line_h;
                push_quad(
                    &mut bg_verts,
                    x0,
                    y0,
                    x1,
                    y1,
                    w as f32,
                    h as f32,
                    with_alpha(self.sel_bg, 0.72),
                );
            }
        }
        // Scrollbar: hidden without history. Thumb at bottom = live view.
        // The track lives inside the active pane (never over a neighbor).
        let bar_w = mouse::BAR_W * scale;
        let (track_top, track_h, track_x) = match scroll.pane {
            Some(r) => (
                body_top + r.row as f32 * line_h,
                (r.rows as f32 * line_h - 4.0 * scale).max(0.0),
                body_left + (r.col + r.cols) as f32 * cell_w - bar_w - mouse::BAR_MARGIN * scale,
            ),
            None => (
                body_top,
                (h as f32 - body_top - 4.0 * scale).max(0.0),
                w as f32 - bar_w - mouse::BAR_MARGIN * scale,
            ),
        };
        let sbar = mouse::scrollbar(track_top, track_h, scale, scroll.history, scroll.offset, scroll.rows);
        if let Some((thumb_y, thumb_h)) = sbar.thumb {
            push_quad(
                &mut bg_verts,
                track_x,
                track_top,
                track_x + bar_w,
                track_top + track_h,
                w as f32,
                h as f32,
                with_alpha(self.track_bg, 0.35),
            );
            push_quad(
                &mut bg_verts,
                track_x,
                thumb_y,
                track_x + bar_w,
                thumb_y + thumb_h,
                w as f32,
                h as f32,
                with_alpha(self.thumb_bg, 0.85),
            );
        }
        // Toast: a pill in the body's bottom-right corner. Transient
        // feedback belongs over the content, not in the tab strip (which
        // is often full of long titles).
        let mut toast_rect: Option<(f32, f32, f32, f32)> = None;
        if let Some(msg) = toast {
            let cell = self.advance() * scale;
            let line_h = self.font_size * 1.3 * scale;
            let text_w = msg.chars().count() as f32 * cell;
            let pad = 8.0 * scale;
            let pill_w = text_w + pad * 2.0;
            let pill_h = line_h + pad;
            let x1 = w as f32 - PAD_X * scale;
            let y1 = h as f32 - PAD_BOTTOM * scale;
            let (x0, y0) = (x1 - pill_w, y1 - pill_h);
            push_quad(
                &mut bg_verts,
                x0,
                y0,
                x1,
                y1,
                w as f32,
                h as f32,
                with_alpha(self.toast_bg, 1.0),
            );
            toast_rect = Some((x0, y0, x1, y1));
        }

        // Focus treatment (only meaningful with more than one pane):
        // the focused pane gets a hairline outline, the others recede
        // behind a scrim drawn over their text in the last pass.
        let mut scrim_verts: Vec<SelVertex> = Vec::new();
        if panes.len() > 1 {
            let hair = scale.max(1.0);
            for pane in panes {
                let x0 = body_left + pane.rect.col as f32 * cell_w;
                let y0 = body_top + pane.rect.row as f32 * line_h;
                let x1 = x0 + pane.rect.cols as f32 * cell_w;
                let y1 = y0 + pane.rect.rows as f32 * line_h;
                if pane.focused {
                    // Outline, inset by one pixel so it never touches text.
                    let a = with_alpha(self.tab_accent, 0.38);
                    for (rx0, ry0, rx1, ry1) in [
                        (x0 + hair, y0 + hair, x1 - hair, y0 + hair * 2.0),
                        (x0 + hair, y1 - hair * 2.0, x1 - hair, y1 - hair),
                        (x0 + hair, y0 + hair, x0 + hair * 2.0, y1 - hair),
                        (x1 - hair * 2.0, y0 + hair, x1 - hair, y1 - hair),
                    ] {
                        push_quad(
                            &mut bg_verts,
                            rx0,
                            ry0,
                            rx1,
                            ry1,
                            w as f32,
                            h as f32,
                            a,
                        );
                    }
                } else {
                    // Scrim: the pane fades toward the background.
                    push_quad(
                        &mut scrim_verts,
                        x0,
                        y0,
                        x1,
                        y1,
                        w as f32,
                        h as f32,
                        with_alpha(self.bg_quad, 0.38),
                    );
                }
            }
        }

        // Command palette panel: background quads must be pushed BEFORE the
        // upload below or they never reach the GPU. The matching TextArea is
        // pushed after the pane rows so the text sits on top.
        let mut palette_rect: Option<(f32, f32, f32, f32)> = None;
        if let Some(layout) = palette_layout.as_ref() {
            let (x0, y0, x1, y1) = layout.panel;

            // Panel background (linearized for the sRGB swapchain)
            let hair = scale.max(1.0);
            let panel_bg = crate::config::NeotermConfig::srgb8_to_linear(24);
            push_quad(
                &mut bg_verts,
                x0,
                y0,
                x1,
                y1,
                w as f32,
                h as f32,
                [panel_bg, panel_bg, panel_bg * 1.06, 0.95],
            );
            // Border
            let border = crate::config::NeotermConfig::srgb8_to_linear(90);
            for (rx0, ry0, rx1, ry1) in [
                (x0, y0, x1, y0 + hair),
                (x0, y1 - hair, x1, y1),
                (x0, y0, x0 + hair, y1),
                (x1 - hair, y0, x1, y1),
            ] {
                push_quad(
                    &mut bg_verts,
                    rx0,
                    ry0,
                    rx1,
                    ry1,
                    w as f32,
                    h as f32,
                    [border, border, border, 1.0],
                );
            }

            // Highlight behind the selected row (label + description).
            if let Some(palette) = palette.as_deref() {
                if !palette.filtered.is_empty() {
                    let rel = palette.selected.saturating_sub(palette.scroll);
                    if rel < layout.drawn {
                        let item_y = layout.item_top(rel);
                        let highlight_h = layout.line_h * 2.0;
                        let hl_color = crate::config::NeotermConfig::srgb8_to_linear(60);
                        push_quad(
                            &mut bg_verts,
                            x0 + layout.pad,
                            item_y,
                            x1 - layout.pad,
                            item_y + highlight_h,
                            w as f32,
                            h as f32,
                            [hl_color, hl_color, hl_color, 0.8],
                        );
                    }
                }
            }

            palette_rect = Some((x0 + layout.pad, y0 + layout.pad, x1 - layout.pad, y1 - layout.pad));
        }

        // Context menu panel: small popup at cursor position.
        let mut context_menu_rect: Option<(f32, f32, f32, f32)> = None;
        if let Some(menu) = context_menu {
            if !menu.items.is_empty() {
                let cell = self.advance() * scale;
                let line_h = self.font_size * 1.3 * scale;
                let pad = 8.0 * scale;
                let item_h = line_h + 4.0 * scale;
                
                let menu_w = cell * 24.0; // wide enough for longest label
                let menu_h = item_h * menu.items.len() as f32 + pad * 2.0;
                
                let cx = menu.pos.0 as f32;
                let cy = menu.pos.1 as f32;
                
                // Keep menu on screen
                let x0 = cx.min(w as f32 - menu_w - pad);
                let y0 = cy.min(h as f32 - menu_h - pad);
                let x1 = x0 + menu_w;
                let y1 = y0 + menu_h;

                // Panel background
                let panel_bg = crate::config::NeotermConfig::srgb8_to_linear(24);
                push_quad(
                    &mut bg_verts,
                    x0,
                    y0,
                    x1,
                    y1,
                    w as f32,
                    h as f32,
                    [panel_bg, panel_bg, panel_bg * 1.06, 0.95],
                );
                // Border
                let hair = scale.max(1.0);
                let border = crate::config::NeotermConfig::srgb8_to_linear(90);
                for (rx0, ry0, rx1, ry1) in [
                    (x0, y0, x1, y0 + hair),
                    (x0, y1 - hair, x1, y1),
                    (x0, y0, x0 + hair, y1),
                    (x1 - hair, y0, x1, y1),
                ] {
                    push_quad(
                        &mut bg_verts,
                        rx0,
                        ry0,
                        rx1,
                        ry1,
                        w as f32,
                        h as f32,
                        [border, border, border, 1.0],
                    );
                }

                // Highlight behind the selected row
                let rel = menu.selected;
                let item_y = y0 + pad + rel as f32 * item_h;
                let hl_color = crate::config::NeotermConfig::srgb8_to_linear(60);
                push_quad(
                    &mut bg_verts,
                    x0 + pad,
                    item_y,
                    x1 - pad,
                    item_y + item_h,
                    w as f32,
                    h as f32,
                    [hl_color, hl_color, hl_color, 0.8],
                );

                context_menu_rect = Some((x0 + pad, y0 + pad, x1 - pad, y1 - pad));
            }
        }

        // Upload capped at the preallocated vertex buffer.
        bg_verts.truncate(MAX_BG_RECTS * SEL_VERTS_PER_RECT);
        let bg_count = bg_verts.len() as u32;
        let scrim_start = bg_count;
        let scrim_count = scrim_verts.len() as u32;
        bg_verts.extend_from_slice(&scrim_verts);
        if bg_count + scrim_count > 0 {
            self.queue.write_buffer(
                &self.bg_buffer,
                0,
                bytemuck::cast_slice(&bg_verts),
            );
        }

        // Toast label: shaped into its own buffer, drawn over the pill.
        let mut toast_label: Option<(f32, f32)> = None;
        if let (Some(msg), Some((x0, y0, _, _))) = (toast, toast_rect) {
            let attrs = Attrs::new().family(Family::Monospace).color(self.fg);
            self.toast_buffer.set_text(msg, &attrs, Shaping::Advanced, None);
            self.toast_buffer.shape_until_scroll(&mut self.font_system, false);
            let pad = 8.0 * scale;
            toast_label = Some((x0 + pad, y0 + pad));
        }

        // One text area per pane row, clipped to the pane rect so wide
        // glyphs never bleed across dividers.
        let mut total_rows = 0;
        for pane in panes {
            total_rows += pane.rows.len();
        }
        let mut areas = Vec::with_capacity(total_rows + 2);
        if strip {
            areas.push(TextArea {
                buffer: &self.tab_buffer,
                left: tab_left,
                top: tab_top,
                scale,
                bounds: TextBounds {
                    left: 0,
                    top: 0,
                    right: w as i32,
                    bottom: (body_top as i32).max(10),
                },
                default_color: self.tab_inactive_fg,
                custom_glyphs: &[],
            });
        }
        
        // Search bar: compact floating pill at top-right corner.
        // Shows magnifying glass icon, query text, and current/total match count.
        // Always rendered when search is active, regardless of tab strip visibility.
        let mut search_rect: Option<(f32, f32, f32, f32)> = None;
        if let Some((query, match_count, _current, flags)) = search {
            let line_h = self.font_size * 1.3 * scale;
            let pad = 10.0 * scale;
            let cell = self.advance() * scale;

            // Compact box size — not full width
            let icon_w = cell;                       // space for magnifying glass
            let query_w = cell * 14.0;               // room for ~14 chars of query
            let count_w = cell * 8.0;                // room for " 9/99 "
            let box_w = icon_w + query_w + count_w + pad * 4.0;
            let box_h = line_h + pad * 0.8;

            // Position at top-right corner, inside the body area
            let box_x1 = w as f32 - PAD_X * scale;
            let box_x0 = box_x1 - box_w;
            let box_y0 = 8.0 * scale;
            let box_y1 = box_y0 + box_h;

            // Background pill
            push_quad(
                &mut bg_verts,
                box_x0,
                box_y0,
                box_x1,
                box_y1,
                w as f32,
                h as f32,
                with_alpha(self.tab_active_bg, 0.95),
            );

            // Border hairline around the box
            let hair = scale.max(1.0);
            push_quad(
                &mut bg_verts,
                box_x0,
                box_y0,
                box_x1,
                box_y0 + hair,
                w as f32,
                h as f32,
                with_alpha(self.tab_bar_border, 1.0),
            );
            push_quad(
                &mut bg_verts,
                box_x0,
                box_y1 - hair,
                box_x1,
                box_y1,
                w as f32,
                h as f32,
                with_alpha(self.tab_bar_border, 1.0),
            );
            push_quad(
                &mut bg_verts,
                box_x0,
                box_y0,
                box_x0 + hair,
                box_y1,
                w as f32,
                h as f32,
                with_alpha(self.tab_bar_border, 1.0),
            );
            push_quad(
                &mut bg_verts,
                box_x1 - hair,
                box_y0,
                box_x1,
                box_y1,
                w as f32,
                h as f32,
                with_alpha(self.tab_bar_border, 1.0),
            );

            search_rect = Some((box_x0, box_y0, box_x1, box_y1));

            // Shape search label: icon + query + match count
            let base = Attrs::new().family(family).color(self.tab_active_fg);
            let query_attrs = Attrs::new()
                .family(family)
                .color(Color::rgb(255, 255, 255))
                .weight(Weight::BOLD);
            let count = format!(" ({})", match_count);
            let mut spans: Vec<(&str, Attrs)> = vec![
                ("🔍 ", base.clone()),
                (query, query_attrs),
            ];
            // Lit option markers: `.*` regex, `ab|` whole word, `Aa` case.
            if !flags.is_empty() {
                let flag_attrs = Attrs::new()
                    .family(family)
                    .color(Color::rgb(130, 190, 255))
                    .weight(Weight::BOLD);
                spans.push((flags, flag_attrs));
            }
            spans.push((count.as_str(), base.clone()));
            self.search_buffer.set_rich_text(spans, &base, Shaping::Advanced, None);
            self.search_buffer.shape_until_scroll(&mut self.font_system, false);
        }

        // Draw the search label on top of the background pill
        if let Some((x0, y0, x1, y1)) = search_rect {
            let pad = 10.0 * scale;
            areas.push(TextArea {
                buffer: &self.search_buffer,
                left: x0 + pad,
                top: y0 + pad * 0.3,
                scale,
                bounds: TextBounds {
                    left: x0 as i32,
                    top: y0 as i32,
                    right: x1 as i32,
                    bottom: y1 as i32,
                },
                default_color: self.tab_active_fg,
                custom_glyphs: &[],
            });
        }

        // Performance HUD: corner overlay with frame time, FPS, dirty pane count.
        if let Some(stats) = hud {
            let cell = self.advance() * scale;
            let line_h = self.font_size * 1.3 * scale;
            let pad = 8.0 * scale;

            // HUD panel at bottom-right corner
            let lines = 4;
            let hud_w = cell * 32.0; // wide enough for longest label + value
            let hud_h = line_h * lines as f32 + pad * 2.0;
            let x0 = w as f32 - hud_w - pad;
            let y0 = h as f32 - hud_h - pad;

            // Background panel (semi-transparent)
            push_quad(
                &mut bg_verts,
                x0,
                y0,
                x0 + hud_w,
                y0 + hud_h,
                w as f32,
                h as f32,
                [0.0, 0.0, 0.0, 0.7],
            );
            // Border
            let hair = scale.max(1.0);
            push_quad(
                &mut bg_verts,
                x0,
                y0,
                x0 + hud_w,
                y0 + hair,
                w as f32,
                h as f32,
                [0.5, 0.5, 0.5, 1.0],
            );

            // Shape HUD text lines
            let mut hud_lines: Vec<(String, Attrs)> = Vec::new();
            let title_attrs = Attrs::new()
                .family(family)
                .color(Color::rgb(255, 255, 255))
                .weight(Weight::BOLD);
            let value_attrs = Attrs::new()
                .family(family)
                .color(Color::rgb(180, 180, 180));

            hud_lines.push((" Performance HUD".to_string(), title_attrs.clone()));
            hud_lines.push((
                format!(" Frame time: {:.1} ms", stats.frame_time_ms()),
                value_attrs.clone(),
            ));
            hud_lines.push((
                format!(" FPS: {:.0}", stats.fps()),
                value_attrs.clone(),
            ));
            hud_lines.push((
                format!(" Dirty panes: {}", stats.dirty_pane_count),
                value_attrs.clone(),
            ));

            let mut spans: Vec<(&str, Attrs)> = Vec::new();
            // cosmic-text joins span texts, so each row must carry its own
            // newline or the whole HUD becomes one wrapped line.
            let last = hud_lines.len().saturating_sub(1);
            for (i, line) in hud_lines.iter_mut().enumerate() {
                if i < last {
                    line.0.push('\n');
                }
            }
            for line in hud_lines.iter() {
                spans.push((line.0.as_str(), line.1.clone()));
            }

            self.hud_buffer.set_rich_text(spans, &value_attrs, Shaping::Advanced, None);
            self.hud_buffer
                .shape_until_scroll(&mut self.font_system, false);

            areas.push(TextArea {
                buffer: &self.hud_buffer,
                left: x0 + pad,
                top: y0 + pad,
                scale,
                bounds: TextBounds {
                    left: x0 as i32,
                    top: y0 as i32,
                    right: (x0 + hud_w) as i32,
                    bottom: (y0 + hud_h) as i32,
                },
                default_color: self.tab_active_fg,
                custom_glyphs: &[],
            });
        }
        
        for pane in panes {
            let bufs = self.pane_buffers.get(&pane.id);
            let Some(bufs) = bufs else {
                continue;
            };
            let px0 = body_left + pane.rect.col as f32 * cell_w;
            let py0 = body_top + pane.rect.row as f32 * line_h;
            let px1 = px0 + pane.rect.cols as f32 * cell_w;
            let py1 = py0 + pane.rect.rows as f32 * line_h;
            for (i, buf) in bufs.iter().enumerate() {
                let top = py0 + i as f32 * line_h;
                areas.push(TextArea {
                    buffer: buf,
                    left: px0,
                    top,
                    scale,
                    bounds: TextBounds {
                        left: px0 as i32,
                        top: py0 as i32,
                        right: px1 as i32,
                        bottom: py1 as i32,
                    },
                    default_color: self.fg,
                    custom_glyphs: &[],
                });
            }
        }

        // Command palette text: pushed AFTER the pane rows so it renders on
        // top of the terminal text (its panel background quads are in
        // `bg_verts` before the upload above).
        if let Some((px0, py0, px1, py1)) = palette_rect {
            areas.push(TextArea {
                buffer: &self.palette_buffer,
                left: px0,
                top: py0,
                scale,
                bounds: TextBounds {
                    left: px0 as i32,
                    top: py0 as i32,
                    right: px1 as i32,
                    bottom: py1 as i32,
                },
                default_color: self.tab_active_fg,
                custom_glyphs: &[],
            });
        }

        // Context menu text: drawn on top of its panel background.
        if let Some((cx0, cy0, cx1, cy1)) = context_menu_rect {
            if let Some(menu) = context_menu {
                // Shape the menu items
                let base = Attrs::new().family(family).color(self.tab_active_fg);
                let sel_attrs = Attrs::new()
                    .family(family)
                    .color(Color::rgb(255, 255, 255))
                    .weight(Weight::BOLD);
                let mut text = String::new();
                let mut spans: Vec<(&str, Attrs)> = Vec::with_capacity(menu.items.len());
                let last = menu.items.len().saturating_sub(1);
                for (i, (label, _)) in menu.items.iter().enumerate() {
                    text.push_str(label);
                    if i < last {
                        text.push('\n');
                    }
                    let attrs = if i == menu.selected { sel_attrs.clone() } else { base.clone() };
                    spans.push((label.as_str(), attrs));
                }
                self.context_menu_buffer.set_rich_text(spans, &base, Shaping::Advanced, None);
                self.context_menu_buffer.shape_until_scroll(&mut self.font_system, false);

                areas.push(TextArea {
                    buffer: &self.context_menu_buffer,
                    left: cx0,
                    top: cy0,
                    scale,
                    bounds: TextBounds {
                        left: cx0 as i32,
                        top: cy0 as i32,
                        right: cx1 as i32,
                        bottom: cy1 as i32,
                    },
                    default_color: self.tab_active_fg,
                    custom_glyphs: &[],
                });
            }
        }

        // The toast label rides over the body.
        if let Some((tx, ty)) = toast_label {
            areas.push(TextArea {
                buffer: &self.toast_buffer,
                left: tx,
                top: ty,
                scale,
                bounds: TextBounds {
                    left: 0,
                    top: 0,
                    right: w as i32,
                    bottom: h as i32,
                },
                default_color: self.fg,
                custom_glyphs: &[],
            });
        }

        if self
            .text_renderer
            .prepare(
                &self.device,
                &self.queue,
                &mut self.font_system,
                &mut self.atlas,
                &self.viewport,
                areas,
                &mut self.swash_cache,
            )
            .is_err()
        {
            return;
        }

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) => f,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                self.window.request_redraw();
                return;
            }
            wgpu::CurrentSurfaceTexture::Outdated
            | wgpu::CurrentSurfaceTexture::Suboptimal(_) => {
                self.surface.configure(&self.device, &self.surface_config);
                self.window.request_redraw();
                return;
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                let surf = self.instance.create_surface(self.window.clone()).unwrap();
                self.surface = surf;
                self.surface.configure(&self.device, &self.surface_config);
                self.window.request_redraw();
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => return,
        };
        let view = frame.texture.create_view(&TextureViewDescriptor::default());
        let mut encoder =
            self.device
                .create_command_encoder(&CommandEncoderDescriptor { label: None });
        {
            // Pass 1: clear + backgrounds (cell bg, selection, scrollbar).
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("neoterm-bg"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(if self.flash { self.flash_bg } else { self.bg }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if bg_count > 0 {
                pass.set_pipeline(&self.bg_pipeline);
                pass.set_vertex_buffer(0, self.bg_buffer.slice(..));
                pass.draw(0..bg_count, 0..1);
            }
        }
        {
            // Pass 2: text over the backgrounds.
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("neoterm-text"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let _ = self.text_renderer.render(&self.atlas, &self.viewport, &mut pass);
        }
        if scrim_count > 0 {
            // Pass 3: unfocused panes recede behind a scrim.
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("neoterm-scrim"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.bg_pipeline);
            pass.set_vertex_buffer(0, self.bg_buffer.slice(..));
            pass.draw(scrim_start..scrim_start + scrim_count, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        self.atlas.trim();
    }

    pub fn window_logical_size() -> LogicalSize<f64> {
        LogicalSize::new(960.0, 600.0)
    }
}

/// Resolve a comma-separated family preference list to the first installed
/// family. `None` means the generic `Family::Monospace` (also the fallback
/// when nothing in the list is installed, so a typo never silently turns
/// the terminal proportional).
fn resolve_family(font_system: &mut FontSystem, spec: &str) -> Option<String> {
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("monospace") {
        return None;
    }
    // Family name -> any installed face monospaced?
    let mut installed: Vec<(String, bool)> = Vec::new();
    for face in font_system.db_mut().faces() {
        for (name, _) in &face.families {
            installed.push((name.clone(), face.monospaced));
        }
    }
    for name in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if name.eq_ignore_ascii_case("monospace") {
            return None;
        }
        let hit = installed
            .iter()
            .find(|(f, _)| f.eq_ignore_ascii_case(name))
            .map(|(_, mono)| *mono);
        if let Some(mono) = hit {
            if !mono {
                log::warn!("font family {name:?} is not monospaced; the cell grid may drift");
            }
            log::info!("font family: {name:?}");
            return Some(name.to_string());
        }
    }
    log::warn!("font_family {spec:?} not installed; using monospace");
    None
}

/// RGBA quad color from a theme RGB triplet.
fn with_alpha(col: [f32; 3], a: f32) -> [f32; 4] {
    [col[0], col[1], col[2], a]
}

/// Visual-bell clear color: the body background tinted toward the cursor
/// color. Built in linear space (the swapchain is an sRGB target).
fn flash_color(cfg: &NeotermConfig) -> wgpu::Color {
    let bg = cfg.bg_wgpu();
    let (r, g, b) = cfg.theme.cursor_rgb();
    let mix = |base: f64, to: u8| {
        let to = NeotermConfig::srgb8_to_linear(to) as f64;
        base + (to - base) * 0.22
    };
    wgpu::Color {
        r: mix(bg.r, r),
        g: mix(bg.g, g),
        b: mix(bg.b, b),
        a: 1.0,
    }
}

/// Body background as a linear RGB triple (the swapchain is an sRGB target).
fn bg_color(cfg: &NeotermConfig) -> [f32; 3] {
    let (r, g, b) = cfg.theme.background_rgb();
    [
        NeotermConfig::srgb8_to_linear(r),
        NeotermConfig::srgb8_to_linear(g),
        NeotermConfig::srgb8_to_linear(b),
    ]
}

/// Cursor block color in linear RGB (the swapchain is an sRGB target).
fn cursor_color(cfg: &NeotermConfig) -> [f32; 3] {
    let (r, g, b) = cfg.theme.cursor_rgb();
    [
        NeotermConfig::srgb8_to_linear(r),
        NeotermConfig::srgb8_to_linear(g),
        NeotermConfig::srgb8_to_linear(b),
    ]
}

/// Append a solid-color quad (two triangles) in NDC coordinates.
/// Physical pixels in, y-down; NDC y-up out. Degenerate rects are skipped.
fn push_quad(
    out: &mut Vec<SelVertex>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    w: f32,
    h: f32,
    col: [f32; 4],
) {
    if w <= 0.0 || h <= 0.0 || x1 <= x0 || y1 <= y0 {
        return;
    }
    let nx = |x: f32| x / w * 2.0 - 1.0;
    let ny = |y: f32| 1.0 - y / h * 2.0;
    let (ax, ay) = (nx(x0), ny(y0));
    let (bx, by) = (nx(x1), ny(y1));
    // Triangle 1: TL, TR, BR. Triangle 2: TL, BR, BL.
    for (px, py) in [
        (ax, ay),
        (bx, ay),
        (bx, by),
        (ax, ay),
        (bx, by),
        (ax, by),
    ] {
        out.push(SelVertex {
            pos: [px, py],
            col,
        });
    }
}

/// Clamp a palette line to `max` characters, adding an ellipsis when it does
/// not fit. Counts chars, not bytes, so multi-byte text is never cut through
/// the middle of a codepoint.
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

