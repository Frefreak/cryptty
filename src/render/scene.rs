use bytemuck::{Pod, Zeroable};
use unicode_width::UnicodeWidthChar;

use super::{
    Renderer,
    atlas::Atlas,
    decoration::{cursor_layout, cursor_rects, decorations, vim_frame},
    markers::Mark,
};
use crate::terminal::{Content, CursorShape, FontStyle, Terminal};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Quad {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [u8; 4],
    kind: u32,
}

pub(super) struct Frame {
    pub quads: Vec<Quad>,
    pub overlay: usize,
    pub backgrounds: usize,
}

#[derive(Default)]
pub(super) struct Cache {
    key: Option<CacheKey>,
    rows: Vec<CachedRow>,
    highlights: super::Highlights,
    pub spare: Vec<Quad>,
    #[cfg(test)]
    pub rebuilt_rows: usize,
}

#[derive(PartialEq)]
struct CacheKey {
    size: (u32, u32),
    cell: (usize, usize),
    padding: (usize, usize),
    baseline: i32,
    colors: u64,
    images: u64,
    projected: bool,
}

struct CachedRow {
    preview: Vec<std::ops::Range<usize>>,
    row: crate::terminal::Row,
    backgrounds: Vec<Quad>,
    text: Vec<Quad>,
}

impl Cache {
    fn scroll(&mut self, terminal: &Terminal, height: usize) {
        let previous = self.rows.iter().map(|cached| &cached.row);
        let Some(shift) = self.highlights.scroll(terminal, previous) else {
            return;
        };
        let kept = self.rows.len() - shift;
        self.rows.rotate_left(shift);
        for (y, row) in self.rows.iter_mut().enumerate() {
            let dy = if y < kept {
                -((height * shift) as f32)
            } else {
                (height * kept) as f32
            };
            for quad in row.backgrounds.iter_mut().chain(&mut row.text) {
                quad.rect[1] += dy;
            }
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
    }
}

impl Quad {
    pub fn image(tile: &super::images::Tile<'_>) -> Self {
        Self {
            rect: tile.rect,
            uv: tile.uv,
            kind: 3,
            ..Self::zeroed()
        }
    }
}

fn rgba(rgb: u32, alpha: u8) -> [u8; 4] {
    [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, alpha]
}

pub(super) fn color(rgb: u32) -> [f32; 4] {
    rgba(rgb, 255).map(|c| f32::from(c) / 255.0)
}

struct Scene<'a> {
    renderer: &'a mut Renderer,
    atlas: &'a mut Atlas,
    queue: &'a wgpu::Queue,
    end: (usize, usize),
    quads: Vec<Quad>,
}

impl Scene<'_> {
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
        let right = (x + w).min(self.end.0);
        let bottom = (y + h).min(self.end.1);
        if right <= x || bottom <= y {
            return;
        }
        self.quads.push(Quad {
            rect: [x as f32, y as f32, (right - x) as f32, (bottom - y) as f32],
            color: rgba(rgb, alpha),
            ..Quad::zeroed()
        });
    }

    fn glyph(
        &mut self,
        ch: char,
        font: FontStyle,
        cell: (usize, usize),
        columns: usize,
        rgb: u32,
    ) -> Option<()> {
        if ch == crate::graphics::MARKER {
            return Some(());
        }
        self.renderer.cache_glyph(ch, font);
        let Some(Some(image)) = self.renderer.glyphs.get(&(ch, font)) else {
            return Some(());
        };
        if image.placement.width == 0 || image.placement.height == 0 {
            return Some(());
        }
        let (left, top) = self.renderer.cell_origin(cell.0, cell.1);
        let origin_x = left as i64 + image.placement.left as i64;
        let origin_y = top as i64 + self.renderer.baseline as i64
            - image.placement.top as i64;
        let x = origin_x.max(left as i64);
        let y = origin_y.max(top as i64);
        let right = (origin_x + image.placement.width as i64)
            .min((left + columns * self.renderer.cell_width).min(self.end.0)
                as i64);
        let bottom = (origin_y + image.placement.height as i64)
            .min((top + self.renderer.cell_height).min(self.end.1) as i64);
        if right <= x || bottom <= y {
            return Some(());
        }
        let glyph = self.atlas.get(self.queue, (ch, font), image)?;
        self.quads.push(Quad {
            rect: [x as f32, y as f32, (right - x) as f32, (bottom - y) as f32],
            uv: [
                (glyph.origin[0] as i64 + x - origin_x) as f32,
                (glyph.origin[1] as i64 + y - origin_y) as f32,
                (right - x) as f32,
                (bottom - y) as f32,
            ],
            color: rgba(rgb, 255),
            kind: if glyph.color { 2 } else { 1 },
        });
        Some(())
    }
}

pub(super) fn build(
    renderer: &mut Renderer,
    atlas: &mut Atlas,
    queue: &wgpu::Queue,
    terminal: &Terminal,
    size: (u32, u32),
    preedit: &str,
    cache: &mut Cache,
) -> Option<Frame> {
    let key = CacheKey {
        size,
        cell: (renderer.cell_width, renderer.cell_height),
        padding: renderer.padding,
        baseline: renderer.baseline,
        colors: terminal.color_revision,
        images: terminal.graphics.revision,
        projected: terminal.document.is_some(),
    };
    if cache.key.as_ref() != Some(&key) {
        cache.clear();
        cache.key = Some(key);
    }
    cache.rows.truncate(terminal.rows.len());
    #[cfg(test)]
    {
        cache.rebuilt_rows = 0;
    }
    let end = (
        (size.0 as usize).saturating_sub(renderer.padding.0),
        (size.1 as usize).saturating_sub(renderer.padding.1),
    );
    let (w, h) = (renderer.cell_width, renderer.cell_height);
    // Only relocate quads when every row fits without vertical clipping.
    if cache.rows.len() == terminal.rows.len()
        && renderer.padding.1 + h * cache.rows.len() <= end.1
    {
        cache.scroll(terminal, h);
    }
    let mut scene = Scene {
        renderer,
        atlas,
        queue,
        end,
        quads: Vec::new(),
    };
    for (y, row) in terminal.rows.iter().enumerate() {
        if cache.rows.get(y).is_some_and(|cached| {
            cached
                .preview
                .iter()
                .cloned()
                .eq(terminal.preview_columns(y))
                && cached.row == *row
                && !cache.highlights.changed(terminal, y)
        }) {
            continue;
        }
        let preview: Vec<_> = terminal.preview_columns(y).collect();
        #[cfg(test)]
        {
            cache.rebuilt_rows += 1;
        }
        scene.quads = cache
            .rows
            .get_mut(y)
            .map(|cached| std::mem::take(&mut cached.backgrounds))
            .unwrap_or_default();
        scene.quads.clear();
        let visible = terminal.paint_columns(y);
        super::backgrounds(terminal, y, 0..visible, |x, len, bg| {
            let (left, top) = scene.renderer.cell_origin(x, y);
            if terminal.document.is_some() {
                // Adjacent cells can be on opposite sides of the pane.
                for col in 0..len {
                    scene.solid(left + col * w, top, w, h, bg);
                }
            } else {
                scene.solid(left, top, w * len, h, bg);
            }
        });
        let backgrounds = std::mem::take(&mut scene.quads);
        scene.quads = cache
            .rows
            .get_mut(y)
            .map(|cached| std::mem::take(&mut cached.text))
            .unwrap_or_default();
        scene.quads.clear();
        for (x, cell) in row.iter().take(visible).enumerate() {
            if preview.iter().any(|span| span.contains(&x)) {
                continue;
            }
            let Content::Text { text } = &cell.content else {
                continue;
            };
            let style = terminal.style_at(cell, x, y);
            if !terminal.text_visible(style) {
                continue;
            }
            let (fg, _) = terminal.colors(style);
            let columns = text.columns();
            for ch in text.chars().filter(|c| *c != ' ') {
                if text.chars().next() == Some(crate::graphics::MARKER) {
                    break;
                }
                scene.glyph(ch, style.font(), (x, y), columns, fg)?;
            }
            let (left, top) = scene.renderer.cell_origin(x, y);
            let underline = style
                .underline_color
                .map_or(fg, |color| terminal.color(color));
            decorations(style, w * columns, h, |x, y, w, h, is_underline| {
                scene.solid(
                    left + x,
                    top + y,
                    w,
                    h,
                    if is_underline { underline } else { fg },
                );
            });
        }
        let text = std::mem::take(&mut scene.quads);
        if let Some(cached) = cache.rows.get_mut(y) {
            cached.preview = preview;
            cached.row.clone_from(row);
            cached.backgrounds = backgrounds;
            cached.text = text;
        } else {
            cache.rows.push(CachedRow {
                preview,
                row: row.clone(),
                backgrounds,
                text,
            });
        }
    }
    cache.highlights.update(terminal);
    scene.quads = std::mem::take(&mut cache.spare);
    scene.quads.clear();
    let viewport = scene.renderer.viewport(terminal);
    let mut append =
        |quads: &[Quad]| {
            if let Some(view) = &viewport {
                scene.quads.extend(quads.iter().copied().filter_map(
                    |mut q| view.project(&mut q.rect, &mut q.uv).then_some(q),
                ));
            } else {
                scene.quads.extend_from_slice(quads);
            }
            scene.quads.len()
        };
    let mut backgrounds = 0;
    for row in &cache.rows {
        backgrounds = append(&row.backgrounds);
    }
    for row in &cache.rows {
        append(&row.text);
    }
    let overlay = scene.quads.len();
    if let Some(view) = viewport {
        for rect in view.indicator(terminal.theme().palette[6]) {
            let [x, y, w, h] = rect.bounds;
            scene.solid_alpha(x, y, w, h, rect.color, rect.alpha);
        }
    }
    let (mut x, y) = terminal.cursor;
    for ch in preedit.chars() {
        if x >= terminal.cols() {
            break;
        }
        let columns = ch.width().unwrap_or(1).max(1);
        scene.glyph(
            ch,
            FontStyle::default(),
            (x, y),
            columns,
            terminal.theme().palette[2],
        )?;
        x += columns;
    }
    if terminal.cursor_drawn() {
        let (x, y, columns, shape) = cursor_layout(terminal, preedit);
        let (left, top) = scene.renderer.cell_origin(x, y);
        for [dx, dy, cw, ch] in cursor_rects(
            shape,
            w,
            h,
            columns,
            terminal.vim_mode && preedit.is_empty(),
        ) {
            scene.solid(left + dx, top + dy, cw, ch, terminal.theme().cursor);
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
                scene.glyph(
                    ch,
                    cell.style().font(),
                    (x, y),
                    text.columns(),
                    bg,
                )?;
            }
        }
    }
    if terminal.vim_mode {
        for [x, y, w, h] in vim_frame(
            (size.0 as usize, size.1 as usize),
            scene.renderer.padding,
            h,
        ) {
            scene.solid(x, y, w, h, terminal.theme().palette[5]);
        }
    }
    for mark in scene
        .renderer
        .marker_shapes((size.0 as usize, size.1 as usize))
        .iter()
    {
        match mark {
            Mark::Solid(rect) => {
                let [x, y, w, h] = rect.bounds;
                scene.solid_alpha(x, y, w, h, rect.color, rect.alpha);
            }
            Mark::Letter {
                ch,
                image,
                origin: (x, y),
                color,
            } => {
                let p = image.placement;
                let w = i64::from(p.width).min(end.0 as i64 - *x);
                let h = i64::from(p.height).min(end.1 as i64 - *y);
                if w <= 0 || h <= 0 {
                    continue;
                }
                let glyph = scene.atlas.label(scene.queue, *ch, image)?;
                let [u, v] = glyph.origin;
                scene.quads.push(Quad {
                    rect: [*x as f32, *y as f32, w as f32, h as f32],
                    uv: [u as f32, v as f32, w as f32, h as f32],
                    color: rgba(*color, 255),
                    kind: 1,
                });
            }
        }
    }
    if let Some(panel) = scene.renderer.overlay_panel(terminal) {
        for rect in &panel.rects {
            let [x, y, w, h] = rect.bounds;
            scene.solid_alpha(x, y, w, h, rect.color, rect.alpha);
        }
        for &(ch, col, row, columns, color) in &panel.glyphs {
            scene.glyph(
                ch,
                FontStyle::default(),
                (col, row),
                columns,
                color,
            )?;
        }
    } else if let Some(layout) = scene
        .renderer
        .overlay_layout((size.0 as usize, size.1 as usize))
    {
        let (left, top) = scene.renderer.cell_origin(layout.col, layout.row);
        let width = layout.cols * w;
        let height = layout.rows * h;
        scene.solid(left, top, width, height, terminal.theme().foreground);
        scene.solid(
            left + 1,
            top + 1,
            width.saturating_sub(2),
            height.saturating_sub(2),
            terminal.theme().background,
        );
        for (ch, col, row, columns) in layout.glyphs {
            scene.glyph(
                ch,
                FontStyle::default(),
                (col, row),
                columns,
                terminal.theme().foreground,
            )?;
        }
    }
    Some(Frame {
        quads: scene.quads,
        overlay,
        backgrounds,
    })
}
