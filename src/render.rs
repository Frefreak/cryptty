use anyhow::Result;
use swash::scale::image::{Content as ImageContent, Image};
use unicode_width::UnicodeWidthChar;

use crate::terminal::{Content, CursorShape, FontStyle, Terminal};
use decoration::{cursor_layout, cursor_rects, decorations, vim_frame};

#[cfg(target_os = "macos")]
#[path = "render/native.rs"]
mod font;
#[cfg(not(target_os = "macos"))]
#[path = "render/swash.rs"]
mod font;

mod agents;
mod atlas;
mod compositing;
mod decoration;
mod document;
mod generated;
mod glyph_cache;
mod glyph_fit;
pub mod gpu;
#[cfg(test)]
mod gpu_tests;
mod images;
mod linear;
mod markers;
#[cfg(target_os = "macos")]
mod native_fallback;
#[cfg(target_os = "macos")]
mod native_family;
mod painter;
mod scene;
#[cfg(all(test, target_os = "macos"))]
#[path = "render/swash.rs"]
mod swash_tests;
mod tooltip;

const CACHE_LIMIT: usize = 4096;

pub struct Renderer {
    rasterizer: font::Rasterizer,
    glyphs: glyph_cache::GlyphCache<Option<Image>>,
    coverage: compositing::CoverageCache,
    padding: (usize, usize),
    pub cell_width: usize,
    pub cell_height: usize,
    baseline: i32,
    width: usize,
    height: usize,
    pub pixels: Vec<u32>,
    opacity: crate::config::Opacity,
    previous: std::collections::VecDeque<crate::terminal::Row>,
    color_revision: u64,
    image_revision: u64,
    text_blink_phase: u8,
    old_cursor: Option<(usize, usize)>,
    old_preedit_row: Option<usize>,
    old_vim_mode: bool,
    tooltip: Option<tooltip::Tooltip>,
    notice: Option<String>,
    picker: Option<std::sync::Arc<agents::Panel>>,
    markers: markers::Markers,
}

impl Renderer {
    pub fn new(size: f32) -> Result<Self> {
        Self::with_options(
            size,
            (0, 0),
            false,
            &crate::config::Font::default().family,
            &[],
            &[],
            Default::default(),
        )
    }

    pub fn with_options(
        size: f32,
        padding: (u32, u32),
        hinting: bool,
        family: &str,
        mappings: &[crate::config::FontMapping],
        fallbacks: &[String],
        embolden: crate::config::FontEmbolden,
    ) -> Result<Self> {
        let rasterizer = font::Rasterizer::new(
            size, hinting, family, mappings, fallbacks, embolden,
        )?;
        Ok(Self {
            cell_width: rasterizer.cell_width,
            cell_height: rasterizer.cell_height,
            baseline: rasterizer.baseline,
            rasterizer,
            glyphs: Default::default(),
            coverage: Default::default(),
            padding: (padding.0 as usize, padding.1 as usize),
            width: 0,
            height: 0,
            pixels: Vec::new(),
            opacity: Default::default(),
            previous: std::collections::VecDeque::new(),
            color_revision: 0,
            image_revision: 0,
            text_blink_phase: 0,
            old_cursor: None,
            old_preedit_row: None,
            old_vim_mode: false,
            tooltip: None,
            notice: None,
            picker: None,
            markers: markers::Markers::default(),
        })
    }

    pub fn grid_size(&self, width: u32, height: u32) -> (usize, usize) {
        (
            ((width as usize).saturating_sub(2 * self.padding.0)
                / self.cell_width)
                .max(2),
            ((height as usize).saturating_sub(2 * self.padding.1)
                / self.cell_height)
                .max(1),
        )
    }

    pub fn cell_origin(&self, x: usize, y: usize) -> (usize, usize) {
        (
            self.padding.0 + x * self.cell_width,
            self.padding.1 + y * self.cell_height,
        )
    }

    fn content_end(&self) -> (usize, usize) {
        (
            self.width.saturating_sub(self.padding.0),
            self.height.saturating_sub(self.padding.1),
        )
    }

    pub fn invalidate(&mut self) {
        self.previous.clear();
    }

    pub fn set_opacity(&mut self, opacity: crate::config::Opacity) {
        if self.opacity != opacity {
            self.opacity = opacity;
            self.invalidate();
        }
    }

    pub fn draw(
        &mut self,
        terminal: &Terminal,
        width: u32,
        height: u32,
        preedit: &str,
    ) {
        let (width, height) = (width as usize, height as usize);
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.pixels = vec![terminal.theme().background; width * height];
            self.invalidate();
        }
        if self.image_revision != terminal.graphics.revision {
            self.image_revision = terminal.graphics.revision;
            self.invalidate();
        }
        if self.color_revision != terminal.color_revision
            || self.text_blink_phase != terminal.text_blink_phase
        {
            self.color_revision = terminal.color_revision;
            self.text_blink_phase = terminal.text_blink_phase;
            self.invalidate();
        }
        if self.old_vim_mode != terminal.vim_mode {
            self.invalidate();
        }
        if terminal.document.is_some()
            || self.tooltip.is_some()
            || self.notice.is_some()
            || self.picker.is_some()
            || !self.markers.is_empty()
        {
            self.invalidate();
        }
        if self.previous.is_empty() {
            let background = self.background(terminal.theme().background);
            self.pixels.fill(background);
        }
        let cursor = terminal.cursor_drawn().then_some(terminal.cursor);
        let preedit_row = (!preedit.is_empty()).then_some(terminal.cursor.1);
        self.previous.truncate(terminal.rows.len());
        for (y, row) in terminal.rows.iter().enumerate() {
            let cursor_row = cursor.map(|c| c.1) == Some(y)
                || self.old_cursor.map(|c| c.1) == Some(y)
                || preedit_row == Some(y)
                || self.old_preedit_row == Some(y);
            if let Some(previous) = self.previous.get_mut(y) {
                if *previous != *row {
                    previous.clone_from(row);
                } else if !cursor_row {
                    continue;
                }
            } else {
                self.previous.push_back(row.clone());
            }
            self.draw_row(y, terminal);
        }
        self.draw_document(terminal);
        if !preedit.is_empty() {
            let (mut x, y) = terminal.cursor;
            for ch in preedit.chars() {
                if x >= terminal.cols() {
                    break;
                }
                let columns = ch.width().unwrap_or(1).max(1);
                self.paint_char(
                    ch,
                    FontStyle::default(),
                    x,
                    y,
                    columns,
                    terminal.theme().palette[2],
                );
                x += columns;
            }
        }
        if cursor.is_some() {
            let (x, y, columns, shape) = cursor_layout(terminal, preedit);
            let (left, top) = self.cell_origin(x, y);
            for [dx, dy, w, h] in cursor_rects(
                shape,
                self.cell_width,
                self.cell_height,
                columns,
                terminal.vim_mode && preedit.is_empty(),
            ) {
                self.solid(left + dx, top + dy, w, h, terminal.theme().cursor);
            }
            let cell = &terminal.rows[y][x];
            if !terminal.vim_mode
                && !terminal.preview_columns(y).any(|span| span.contains(&x))
                && shape == CursorShape::Block
                && terminal.text_visible(cell.style())
                && let Content::Text { text } = &cell.content
            {
                let (_, bg) = terminal.colors(cell.style());
                for ch in text.chars().filter(|c| *c != ' ') {
                    if text.chars().next() == Some(crate::graphics::MARKER) {
                        break;
                    }
                    self.paint_char(
                        ch,
                        cell.style().font(),
                        x,
                        y,
                        text.columns(),
                        bg,
                    );
                }
            }
        }
        if terminal.vim_mode {
            for [x, y, w, h] in
                vim_frame((width, height), self.padding, self.cell_height)
            {
                self.solid(x, y, w, h, terminal.theme().palette[5]);
            }
        }
        for rect in self.marker_rects((width, height)) {
            let [x, y, w, h] = rect.bounds;
            self.solid_alpha(x, y, w, h, rect.color, rect.alpha);
        }
        if let Some(panel) = self.overlay_panel(terminal) {
            for rect in &panel.rects {
                let [x, y, w, h] = rect.bounds;
                self.solid_alpha(x, y, w, h, rect.color, rect.alpha);
            }
            for &(ch, col, row, columns, color) in &panel.glyphs {
                self.paint_char(
                    ch,
                    FontStyle::default(),
                    col,
                    row,
                    columns,
                    color,
                );
            }
        } else if let Some(layout) = self.overlay_layout((width, height)) {
            let (left, top) = self.cell_origin(layout.col, layout.row);
            let w = layout.cols * self.cell_width;
            let h = layout.rows * self.cell_height;
            self.solid(left, top, w, h, terminal.theme().foreground);
            self.solid(
                left + 1,
                top + 1,
                w.saturating_sub(2),
                h.saturating_sub(2),
                terminal.theme().background,
            );
            for (ch, col, row, columns) in layout.glyphs {
                self.paint_char(
                    ch,
                    FontStyle::default(),
                    col,
                    row,
                    columns,
                    terminal.theme().foreground,
                );
            }
        }
        self.old_vim_mode = terminal.vim_mode;
        self.old_cursor = cursor;
        self.old_preedit_row = preedit_row;
    }

    fn solid(&mut self, x: usize, y: usize, w: usize, h: usize, rgb: u32) {
        self.solid_alpha(x, y, w, h, rgb, 255);
    }

    fn solid_alpha(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        rgb: u32,
        alpha: u8,
    ) {
        let (right, bottom) = self.content_end();
        for py in y..(y + h).min(bottom) {
            let start = py * self.width + x.min(right);
            let end = py * self.width + (x + w).min(right);
            if alpha == 255 {
                let alpha = if self.opacity.transparent() {
                    0xff000000
                } else {
                    0
                };
                self.pixels[start..end].fill(rgb | alpha);
            } else {
                for pixel in &mut self.pixels[start..end] {
                    *pixel = compositing::blend(
                        *pixel,
                        rgb,
                        alpha,
                        self.opacity.transparent(),
                    );
                }
            }
        }
    }

    fn draw_row(&mut self, y: usize, terminal: &Terminal) {
        let row = &terminal.rows[y];
        let (_, top) = self.cell_origin(0, y);
        let tiles = images::tiles(
            terminal,
            row,
            y,
            (self.cell_width, self.cell_height),
            self.cell_origin(0, y),
            self.content_end(),
        );
        let (left, _) = self.cell_origin(0, y);
        let background = self.background(terminal.theme().background);
        let (right, bottom) = self.content_end();
        for py in top..(top + self.cell_height).min(bottom) {
            let start = py * self.width + left.min(right);
            let end = py * self.width
                + (left + row.len() * self.cell_width).min(right);
            self.pixels[start..end].fill(background);
        }
        for tile in tiles.iter().filter(|t| t.z < -1_073_741_824) {
            self.paint_image(tile);
        }
        for x in 0..row.len() {
            if let Some(bg) = cell_background(terminal, x, y) {
                let (left, _) = self.cell_origin(x, y);
                self.solid(left, top, self.cell_width, self.cell_height, bg);
            }
        }
        for tile in tiles.iter().filter(|t| t.z >= -1_073_741_824 && t.z < 0) {
            self.paint_image(tile);
        }
        let preview: Vec<_> = terminal.preview_columns(y).collect();
        for (x, cell) in row.iter().enumerate() {
            if preview.iter().any(|span| span.contains(&x)) {
                continue;
            }
            let style = terminal.cell_style(x, y);
            if !terminal.text_visible(style) {
                continue;
            }
            if let Content::Text { text } = &cell.content {
                let (fg, _) = terminal.colors(style);
                let columns = text.columns();
                for ch in text.chars().filter(|c| *c != ' ') {
                    if text.chars().next() == Some(crate::graphics::MARKER) {
                        break;
                    }
                    self.paint_char(ch, style.font(), x, y, columns, fg);
                }
                let (left, _) = self.cell_origin(x, y);
                let underline = style
                    .underline_color
                    .map_or(fg, |color| terminal.color(color));
                decorations(
                    style,
                    self.cell_width * columns,
                    self.cell_height,
                    |x, y, w, h, is_underline| {
                        self.solid(
                            left + x,
                            top + y,
                            w,
                            h,
                            if is_underline { underline } else { fg },
                        );
                    },
                );
            }
        }
        for tile in tiles.iter().filter(|t| t.z >= 0) {
            self.paint_image(tile);
        }
    }

    fn paint_image(&mut self, tile: &images::Tile<'_>) {
        let [x, y, w, h] = tile.rect;
        let [u, v, uw, vh] = tile.uv;
        for py in 0..(h - 0.5).ceil().max(0.0) as usize {
            for px in 0..(w - 0.5).ceil().max(0.0) as usize {
                let sx = (u + (px as f32 + 0.5) * uw / w + 0.0001) as u32;
                let sy = (v + (py as f32 + 0.5) * vh / h + 0.0001) as u32;
                if sx >= tile.image.width || sy >= tile.image.height {
                    continue;
                }
                let at = (sy * tile.image.width + sx) as usize * 4;
                let rgba = &tile.image.rgba[at..at + 4];
                let index = (y as usize + py) * self.width + x as usize + px;
                let rgb = u32::from(rgba[0]) << 16
                    | u32::from(rgba[1]) << 8
                    | u32::from(rgba[2]);
                self.pixels[index] = compositing::blend(
                    self.pixels[index],
                    rgb,
                    rgba[3],
                    self.opacity.transparent(),
                );
            }
        }
    }

    fn paint_char(
        &mut self,
        ch: char,
        font: FontStyle,
        x: usize,
        y: usize,
        columns: usize,
        color: u32,
    ) {
        self.cache_glyph(ch, font);
        let key = (ch, font);
        let Some(Some(image)) = self.glyphs.get(&key) else {
            return;
        };
        let (left, top) = self.cell_origin(x, y);
        let (right, bottom) = self.content_end();
        let origin_x = left as i32 + image.placement.left;
        let origin_y = top as i32 + self.baseline - image.placement.top;
        for gy in 0..image.placement.height as usize {
            let py = origin_y + gy as i32;
            if py < top as i32
                || py >= (top + self.cell_height) as i32
                || py >= bottom as i32
            {
                continue;
            }
            for gx in 0..image.placement.width as usize {
                let px = origin_x + gx as i32;
                if px < left as i32
                    || px >= (left + columns * self.cell_width) as i32
                    || px >= right as i32
                {
                    continue;
                }
                let i = gy * image.placement.width as usize + gx;
                let dst =
                    &mut self.pixels[py as usize * self.width + px as usize];
                let (fg, alpha) = match image.content {
                    ImageContent::Mask => (color, image.data[i]),
                    ImageContent::Color => {
                        let p = &image.data[i * 4..i * 4 + 4];
                        (
                            ((p[0] as u32) << 16)
                                | ((p[1] as u32) << 8)
                                | p[2] as u32,
                            p[3],
                        )
                    }
                    ImageContent::SubpixelMask => {
                        if self.opacity.transparent() {
                            let alpha = image.data[i * 4..i * 4 + 3]
                                .iter()
                                .copied()
                                .max()
                                .unwrap();
                            *dst = self.coverage.blend(*dst, color, alpha);
                            continue;
                        }
                        *dst = blend_rgb(
                            *dst,
                            color,
                            &image.data[i * 4..i * 4 + 3],
                        );
                        continue;
                    }
                };
                *dst = if self.opacity.transparent() {
                    self.coverage.blend(*dst, fg, alpha)
                } else {
                    blend(*dst, fg, alpha)
                };
            }
        }
    }

    fn cache_glyph(&mut self, ch: char, font: FontStyle) {
        let key = (ch, font);
        if self.glyphs.get(&key).is_none() {
            if self.glyphs.len() >= CACHE_LIMIT {
                self.glyphs.clear();
            }
            let image = generated::rasterize(
                ch,
                self.cell_width,
                self.cell_height,
                self.baseline,
            )
            .or_else(|| self.rasterizer.rasterize(ch, font));
            self.glyphs.insert(key, image);
        }
    }

    fn background(&self, rgb: u32) -> u32 {
        if self.opacity.transparent() {
            compositing::premultiply(rgb, self.opacity.get())
        } else {
            rgb
        }
    }
}

fn blend(bg: u32, fg: u32, alpha: u8) -> u32 {
    blend_rgb(bg, fg, &[alpha; 3])
}

fn blend_rgb(bg: u32, fg: u32, alpha: &[u8]) -> u32 {
    let channel = |shift: u32, a: u8| {
        let a = a as u32;
        ((((fg >> shift) & 255) * a + ((bg >> shift) & 255) * (255 - a) + 127)
            / 255)
            << shift
    };
    channel(16, alpha[0]) | channel(8, alpha[1]) | channel(0, alpha[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::BACKGROUND;

    #[test]
    fn software_opacity_preserves_explicit_backgrounds_and_reloads() {
        let mut renderer = Renderer::new(19.0).unwrap();
        let mut terminal = Terminal::new(4, 2);
        terminal.feed(b"\x1b[?25l\x1b[41m \x1b[0m");
        let width = (renderer.cell_width * 4) as u32;
        let height = (renderer.cell_height * 2) as u32;
        renderer.set_opacity(0.5.try_into().unwrap());
        renderer.draw(&terminal, width, height, "");
        assert_eq!(
            renderer.pixels[0],
            0xff000000 | terminal.theme().palette[1]
        );
        let default_pixel = renderer.cell_width;
        assert_eq!(renderer.pixels[default_pixel] >> 24, 128);
        let first = renderer.pixels.clone();
        renderer.draw(&terminal, width, height, "");
        assert_eq!(renderer.pixels, first);
        renderer.set_opacity(0.0.try_into().unwrap());
        renderer.draw(&terminal, width, height, "");
        assert_eq!(renderer.pixels[default_pixel], 0);
        assert_eq!(renderer.pixels[0] >> 24, 255);
        renderer.set_opacity(Default::default());
        renderer.draw(&terminal, width, height, "");
        assert_eq!(renderer.pixels[default_pixel], terminal.theme().background);
    }

    #[test]
    fn preview_ink_preserves_window_opacity_and_hides_source() {
        let mut renderer = Renderer::new(19.0).unwrap();
        renderer.set_opacity(0.0.try_into().unwrap());
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"\x1b[?25l\\[\r\nx^2\r\n\\]");
        let cell = (renderer.cell_width as u32, renderer.cell_height as u32);
        let (width, height) = (10 * cell.0, 3 * cell.1);
        renderer.draw(&terminal, width, height, "");
        let source = renderer.pixels.clone();
        let pane = crate::tmux::PaneText {
            origin: crate::terminal::Position { row: 0, col: 0 },
            terminal: terminal.visible_snapshot(),
        };
        terminal.rendered_blocks = crate::rendered_text::render(
            &pane,
            &Default::default(),
            crate::rendered_text::Style {
                cell,
                foreground: 0xffffff,
            },
            &|| true,
        )
        .unwrap();
        renderer.invalidate();
        renderer.draw(&terminal, width, height, "");
        let image = &terminal.rendered_blocks[0].image;
        assert!(image.rgba.chunks_exact(4).any(|p| p[3] == 0));
        assert!(image.rgba.chunks_exact(4).any(|p| p[3] > 0));
        for (i, pixel) in image.rgba.chunks_exact(4).enumerate() {
            let y = i / image.width as usize;
            let x = i % image.width as usize;
            assert_eq!(
                renderer.pixels[y * width as usize + x] >> 24,
                u32::from(pixel[3])
            );
        }
        terminal.rendered_blocks.clear();
        renderer.invalidate();
        renderer.draw(&terminal, width, height, "");
        assert_eq!(renderer.pixels, source);
    }

    #[test]
    fn generated_glyphs_override_mappings_and_font_styles() {
        let config = crate::config::Config::parse(
            "font: {codepoint_map: [{ranges: ['U+2500-U+259F'], family: Menlo}]}",
        ).unwrap();
        let mut renderer = Renderer::with_options(
            23.75,
            (0, 0),
            false,
            &config.font.family,
            &config.font.codepoint_map,
            &config.font.fallback,
            Default::default(),
        )
        .unwrap();
        for ch in ['█', '░', '╬', '╭', '▚'] {
            for style in [
                FontStyle::default(),
                FontStyle {
                    bold: true,
                    italic: true,
                },
            ] {
                renderer.cache_glyph(ch, style);
                let actual = renderer
                    .glyphs
                    .get(&(ch, style))
                    .unwrap()
                    .as_ref()
                    .unwrap();
                let expected = generated::rasterize(
                    ch,
                    renderer.cell_width,
                    renderer.cell_height,
                    renderer.baseline,
                )
                .unwrap();
                assert_eq!(actual.data, expected.data);
                assert_eq!(actual.placement.top, renderer.baseline);
            }
        }
    }

    #[test]
    fn rgb_masks_blend_each_channel_independently() {
        assert_eq!(blend_rgb(0, 0xffffff, &[64, 128, 192]), 0x4080c0);
        assert_eq!(blend_rgb(0x123456, 0xabcdef, &[0; 3]), 0x123456);
        assert_eq!(blend_rgb(0x123456, 0xabcdef, &[255; 3]), 0xabcdef);
        assert_eq!(blend(0, 0xffffff, 128), 0x808080);
    }

    #[test]
    fn vim_outline_preserves_glyphs_and_frame_cleans_up() {
        let mut terminal = Terminal::new(18, 8);
        terminal.feed(
            "\r\n a中e\u{301} text\r\nsecond line\r\nthird line".as_bytes(),
        );
        let rows = terminal.rows.clone();
        let mut renderer = Renderer::new(24.0).unwrap();
        let (w, h) = (renderer.cell_width, renderer.cell_height);
        let size = ((w * 18) as u32, (h * 8) as u32);
        for x in [1, 2, 3, 4] {
            terminal.cursor = (x, 1);
            terminal.cursor_visible = false;
            terminal.vim_mode = false;
            renderer.draw(&terminal, size.0, size.1, "");
            let plain = renderer.pixels.clone();
            terminal.cursor_visible = true;
            terminal.vim_mode = true;
            renderer.draw(&terminal, size.0, size.1, "");
            let start = if x == 3 { 2 } else { x };
            let columns = if x == 2 || x == 3 { 2 } else { 1 };
            let thickness = (h / 16).max(1).min(w).min(h);
            for y in h + thickness..2 * h - thickness {
                let a = y * w * 18 + start * w + thickness;
                let b = y * w * 18 + (start + columns) * w - thickness;
                assert_eq!(&renderer.pixels[a..b], &plain[a..b]);
            }
            assert_ne!(renderer.pixels, plain);
            for y in 3 * h..h * 8 - 5 {
                let a = y * w * 18 + 5;
                let b = (y + 1) * w * 18 - 5;
                assert_eq!(&renderer.pixels[a..b], &plain[a..b]);
            }
            assert_eq!(terminal.rows, rows);
            terminal.cursor = (5, 2);
            renderer.draw(&terminal, size.0, size.1, "");
            let moved = renderer.pixels.clone();
            renderer.invalidate();
            renderer.draw(&terminal, size.0, size.1, "");
            assert_eq!(renderer.pixels, moved);
            terminal.cursor = (x, 1);
            terminal.cursor_visible = false;
            terminal.vim_mode = false;
            renderer.draw(&terminal, size.0, size.1, "");
            assert_eq!(renderer.pixels, plain);
        }
    }

    #[test]
    fn block_cursor_covers_wide_glyph_and_preserves_preedit() {
        let theme = crate::terminal::Theme {
            cursor: 0x1234ab,
            ..Default::default()
        };
        let mut terminal = Terminal::with_theme(6, 2, theme);
        let mut renderer = Renderer::new(19.0).unwrap();
        let (w, h) = (renderer.cell_width, renderer.cell_height);
        terminal.feed("中\x1b[H\x1b[2 q".as_bytes());
        renderer.draw(&terminal, (w * 6) as u32, (h * 2) as u32, "");
        let first = renderer.pixels.clone();
        let mut right_half = 0;
        for y in 0..h {
            for x in w..w * 2 {
                right_half +=
                    usize::from(renderer.pixels[y * w * 6 + x] == theme.cursor);
            }
        }
        assert!(right_half > w * h / 2);
        terminal.feed(b"\x1b[1;2H");
        renderer.draw(&terminal, (w * 6) as u32, (h * 2) as u32, "");
        assert_eq!(renderer.pixels, first);
        terminal.feed(b"\x1b[H");
        renderer.draw(&terminal, (w * 6) as u32, (h * 2) as u32, "abc");
        let composed = renderer.pixels.clone();
        terminal.cursor_visible = false;
        renderer.draw(&terminal, (w * 6) as u32, (h * 2) as u32, "abc");
        for y in 0..h {
            let start = y * w * 6;
            assert_eq!(
                &renderer.pixels[start..start + w * 3],
                &composed[start..start + w * 3]
            );
        }
    }

    #[test]
    fn screen_switches_repaint_images_on_identical_blank_rows() {
        let mut terminal = Terminal::new(6, 2);
        terminal.cursor_visible = false;
        let mut renderer = Renderer::new(19.0).unwrap();
        terminal.feed(b"\x1b_Ga=T,i=1,f=24,s=1,v=1,c=2,r=1,C=1;/wAA\x1b\\");
        renderer.draw(&terminal, 180, 100, "");
        let primary = renderer.pixels.clone();
        terminal.feed(b"\x1b[?47h");
        terminal.feed(b"\x1b_Ga=T,i=1,f=24,s=1,v=1,c=2,r=1,C=1;AAD/\x1b\\");
        renderer.draw(&terminal, 180, 100, "");
        assert_ne!(renderer.pixels, primary);
        terminal.feed(b"\x1b[?47l");
        renderer.draw(&terminal, 180, 100, "");
        assert_eq!(renderer.pixels, primary);
    }

    #[test]
    fn osc_palette_changes_invalidate_cached_rows() {
        let mut terminal = Terminal::new(4, 2);
        terminal.cursor_visible = false;
        terminal.feed(b"\x1b[41mX");
        let mut renderer = Renderer::new(19.0).unwrap();
        renderer.draw(&terminal, 120, 80, "");
        let first = renderer.pixels.clone();
        terminal.feed(b"\x1b]4;1;#010203\x07\x1b]11;#040506\x07");
        renderer.draw(&terminal, 120, 80, "");
        let incremental = renderer.pixels.clone();
        assert_ne!(first, incremental);
        renderer.invalidate();
        renderer.draw(&terminal, 120, 80, "");
        assert_eq!(renderer.pixels, incremental);
    }

    #[test]
    fn baseline_leaves_room_for_underscores_and_descenders() {
        let defaults = crate::config::Font::default();
        let fallback = if cfg!(target_os = "macos") {
            "Menlo"
        } else {
            "monospace"
        };
        for family in [defaults.family.as_str(), fallback] {
            for size in [16.0, 19.0, 20.0, 23.75, 32.0, 38.0] {
                let mut renderer = Renderer::with_options(
                    size,
                    (0, 0),
                    false,
                    family,
                    &[],
                    &[],
                    Default::default(),
                )
                .unwrap();
                let mut terminal = Terminal::new(6, 2);
                terminal.cursor_visible = false;
                terminal.feed(b"_gjpqy");
                let width = renderer.cell_width * 6;
                let height = renderer.cell_height * 2;
                renderer.draw(&terminal, width as u32, height as u32, "");
                for x in 0..renderer.cell_width {
                    if (renderer.baseline as usize..renderer.cell_height)
                        .any(|y| renderer.pixels[y * width + x] != BACKGROUND)
                    {
                        break;
                    }
                    assert!(
                        x + 1 < renderer.cell_width,
                        "underscore clipped at font size {size}"
                    );
                }
                for ch in "_gjpqy".chars() {
                    let image = renderer
                        .glyphs
                        .get(&(ch, FontStyle::default()))
                        .unwrap()
                        .as_ref()
                        .unwrap();
                    let stride = if image.content == ImageContent::Mask {
                        1
                    } else {
                        4
                    };
                    let last_ink = image
                        .data
                        .chunks_exact(image.placement.width as usize * stride)
                        .rposition(|row| {
                            row.chunks_exact(stride).any(|pixel| {
                                match image.content {
                                    ImageContent::Mask => pixel[0] != 0,
                                    ImageContent::Color => pixel[3] != 0,
                                    ImageContent::SubpixelMask => pixel[..3]
                                        .iter()
                                        .any(|&value| value != 0),
                                }
                            })
                        })
                        .unwrap();
                    let bottom = renderer.baseline - image.placement.top
                        + last_ink as i32
                        + 1;
                    assert!(
                        bottom <= renderer.cell_height as i32,
                        "descender clipped for {ch} at font size {size}"
                    );
                }
            }
        }
    }

    #[test]
    fn preedit_redraw_is_stable_with_hidden_cursor() {
        let mut renderer = Renderer::new(16.0).unwrap();
        let mut terminal = Terminal::new(10, 3);
        terminal.cursor_visible = false;
        renderer.draw(&terminal, 200, 100, "abc");
        let first = renderer.pixels.clone();
        let cache_size = renderer.glyphs.len();
        assert!(first.iter().any(|p| *p != BACKGROUND));
        renderer.draw(&terminal, 200, 100, "abc");
        assert_eq!(first, renderer.pixels);
        assert_eq!(cache_size, renderer.glyphs.len());
        terminal.feed(b"\x1b[2;1H");
        renderer.draw(&terminal, 200, 100, "abc");
        let incremental = renderer.pixels.clone();
        renderer.invalidate();
        renderer.draw(&terminal, 200, 100, "abc");
        assert_eq!(incremental, renderer.pixels);
        renderer.draw(&terminal, 200, 100, "");
        assert!(renderer.pixels.iter().all(|p| *p == BACKGROUND));
    }
    #[test]
    fn padding_preserves_grid_pixels_and_custom_background() {
        use crate::config::Config;
        let config: Config = Config::parse(
            r##"
colors:
  primary:
    background: "#123456"
  cursor:
    cursor: "#abcdef"
  normal:
    blue: "#6272a4"
"##,
        )
        .unwrap();
        let theme = config.colors.theme();
        let mut plain = Renderer::new(17.0 * 96.0 / 72.0).unwrap();
        let mut padded = Renderer::with_options(
            17.0 * 96.0 / 72.0,
            (3, 5),
            false,
            &crate::config::Font::default().family,
            &[],
            &[],
            Default::default(),
        )
        .unwrap();
        let width = plain.cell_width * 8;
        let height = plain.cell_height * 2;
        let padded_width = width + 6;
        let padded_height = height + 10;
        assert_eq!(
            padded.grid_size(padded_width as u32, padded_height as u32,),
            (8, 2)
        );
        assert_eq!(
            padded.cell_origin(1, 1),
            (3 + plain.cell_width, 5 + plain.cell_height,)
        );
        let mut terminal = Terminal::with_theme(8, 2, theme);
        terminal.feed("\x1b[44;4mABC中\x1b[0m".as_bytes());
        for preedit in ["a", "中", ""] {
            plain.draw(&terminal, width as u32, height as u32, preedit);
            padded.draw(
                &terminal,
                padded_width as u32,
                padded_height as u32,
                preedit,
            );
            for y in 0..padded_height {
                for x in 0..padded_width {
                    let expected = if (3..width + 3).contains(&x)
                        && (5..height + 5).contains(&y)
                    {
                        plain.pixels[(y - 5) * width + x - 3]
                    } else {
                        theme.background
                    };
                    assert_eq!(padded.pixels[y * padded_width + x], expected);
                }
            }
        }
        assert!(padded.pixels.contains(&theme.cursor));
        assert!(padded.pixels.contains(&0x6272a4));
        assert_eq!(padded.grid_size(1, 1), (2, 1));
        padded.draw(&terminal, 1, 1, "中");
        assert_eq!(padded.pixels, vec![theme.background]);
    }
}

fn cell_background(terminal: &Terminal, x: usize, y: usize) -> Option<u32> {
    let style = terminal.cell_style(x, y);
    let (_, bg) = terminal.colors(style);
    (style.bg != crate::terminal::Color::Background
        || bg != terminal.theme().background)
        .then_some(bg)
}
