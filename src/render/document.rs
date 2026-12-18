use super::{
    Renderer,
    images::{Tile, clipped_tile},
    markers::Rect,
};
use crate::rendered_text::Layout;
use crate::terminal::Terminal;

pub(super) struct Viewport<'a> {
    layout: &'a Layout,
    x: usize,
    y: usize,
    line: usize,
}

impl Renderer {
    pub(super) fn viewport<'a>(
        &self,
        terminal: &'a Terminal,
    ) -> Option<Viewport<'a>> {
        let layout = terminal.document.as_deref()?;
        Some(Viewport {
            layout,
            x: self.padding.0 + layout.left,
            y: self.padding.1 + layout.top,
            line: self.cell_height,
        })
    }

    // Software rows have already been painted, including their math and
    // decorations. Move only the pane's pixels, never its neighbours.
    pub(super) fn draw_document(&mut self, terminal: &Terminal) {
        let Some(view) = self.viewport(terminal) else {
            return;
        };
        let layout = view.layout;
        let (right, bottom) = self.content_end();
        let width = layout.width.min(right.saturating_sub(view.x));
        let height = layout.height.min(bottom.saturating_sub(view.y));
        if width == 0 || height == 0 {
            return;
        }
        let bg = self.background(terminal.theme().background);
        let mut pane = vec![bg; width * height];
        for (row, dest) in layout.rows.iter().enumerate() {
            let Some(top) = dest else { continue };
            for dy in 0..view.line {
                let src = row * view.line + dy;
                let Some(dst) = (top + dy).checked_sub(layout.offset) else {
                    continue;
                };
                if src >= height || dst >= height {
                    break;
                }
                let start = (view.y + src) * self.width + view.x;
                pane[dst * width..(dst + 1) * width]
                    .copy_from_slice(&self.pixels[start..start + width]);
            }
        }
        for (i, line) in pane.chunks_exact(width).enumerate() {
            let start = (view.y + i) * self.width + view.x;
            self.pixels[start..start + width].copy_from_slice(line);
        }
        for tile in
            view.pictures(terminal.rendered_blocks.len(), (right, bottom))
        {
            self.paint_image(&tile);
        }
        for rect in view.indicator(terminal.theme().palette[6]) {
            let [x, y, w, h] = rect.bounds;
            self.solid_alpha(x, y, w, h, rect.color, rect.alpha);
        }
    }
}

impl<'a> Viewport<'a> {
    // Translate a source cell's quad, trimming its texture coordinates
    // when a fractional row is visible at the top or bottom.
    pub fn project(&self, rect: &mut [f32; 4], uv: &mut [f32; 4]) -> bool {
        let [x, y, _, h] = *rect;
        let layout = self.layout;
        if x < self.x as f32
            || x >= (self.x + layout.width) as f32
            || y < self.y as f32
            || y >= (self.y + layout.height) as f32
        {
            return true;
        }
        let relative = y as usize - self.y;
        let Some(top) = layout.rows[relative / self.line] else {
            return false;
        };
        let dest =
            (self.y + top + relative % self.line) as f32 - layout.offset as f32;
        let start = dest.max(self.y as f32);
        let end = (dest + h).min((self.y + layout.height) as f32);
        if end <= start {
            return false;
        }
        rect[1] = start;
        rect[3] = end - start;
        uv[1] += (start - dest) * uv[3] / h;
        uv[3] *= (end - start) / h;
        true
    }

    pub fn pictures(&self, base: usize, end: (usize, usize)) -> Vec<Tile<'a>> {
        let l = self.layout;
        let clip = [
            self.x as f32,
            self.y as f32,
            (self.x + l.width).min(end.0) as f32,
            (self.y + l.height).min(end.1) as f32,
        ];
        l.pictures
            .iter()
            .enumerate()
            .filter_map(|(i, (top, image))| {
                let y = (self.y + top) as f32 - l.offset as f32;
                let w = image.width as f32;
                let h = image.height as f32;
                clipped_tile(
                    u64::MAX - (base + i) as u64,
                    i32::MAX,
                    image,
                    [self.x as f32, y, w, h],
                    [0., 0., w, h],
                    clip,
                )
            })
            .collect()
    }

    pub fn indicator(&self, accent: u32) -> Vec<Rect> {
        let l = self.layout;
        let mut rects = Vec::new();
        if l.limit == 0 || l.width < 12 || l.height < 12 {
            return rects;
        }
        let size = (self.line / 4)
            .clamp(4, 8)
            .min((l.width - 4) / 2)
            .min((l.height - 8) / 2);
        let inset = (size * 3).min(l.height / 4);
        let track = l.height - inset * 2;
        let thumb = (track * l.height / (l.height + l.limit))
            .max(self.line.min(track / 2));
        let x = self.x + l.width - size - 3;
        let y = self.y + inset + (track - thumb) * l.offset / l.limit;
        let mut paint = |bounds, color, alpha| {
            rects.push(Rect {
                bounds,
                color,
                alpha,
            })
        };
        paint([x - 2, y, 4, thumb], 0, 100);
        paint([x - 1, y, 2, thumb], accent, 215);
        for (down, visible) in
            [(false, l.offset > 0), (true, l.offset < l.limit)]
        {
            if !visible {
                continue;
            }
            let tip = if down {
                self.y + l.height - 5
            } else {
                self.y + 3
            };
            for shadow in [true, false] {
                for dx in 0..=size * 2 {
                    let distance = dx.abs_diff(size);
                    let y = if down { tip - distance } else { tip + distance };
                    let x = x + dx - size;
                    if shadow {
                        paint([x - 1, y - 1, 3, 4], 0, 90);
                    } else {
                        paint([x, y, 1, 2], accent, 255);
                    }
                }
            }
        }
        rects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Position;
    use crate::tmux::PaneText;

    #[test]
    fn clipping_and_indicators_stay_inside_the_active_pane() {
        let mut renderer = Renderer::new(18.).unwrap();
        let (w, h) = (renderer.cell_width, renderer.cell_height);
        let mut screen = Terminal::new(48, 8);
        screen.cell_pixels = (w as u32, h as u32);
        screen.feed(b"neighbour\x1b[3;30Houtside\x1b[8;1Hstatus");
        // A Kitty placement straddles both edges of the focused pane.
        screen
            .feed(b"\x1b[6;1H\x1b_Ga=T,i=31,f=24,s=1,v=1,c=36,C=1;AAD/\x1b\\");
        screen.cursor_visible = false;
        let size = ((48 * w) as u32, (8 * h) as u32);
        renderer.draw(&screen, size.0, size.1, "");
        let original = renderer.pixels.clone();
        let dir = tempfile::tempdir().unwrap();
        image::RgbaImage::from_pixel(
            50,
            (10 * h) as u32,
            image::Rgba([255, 0, 0, 255]),
        )
        .save(dir.path().join("a.png"))
        .unwrap();
        let mut terminal = Terminal::new(16, 4);
        terminal.working_directory = Some(dir.path().into());
        terminal.feed(b"![](a.png)\r\nfooter");
        let pane = PaneText {
            origin: Position { row: 2, col: 10 },
            terminal,
        };
        let mut frozen = crate::rendered_text::prepare(
            screen,
            pane,
            &Default::default(),
            &|| true,
        )
        .unwrap()
        .unwrap();
        let view = renderer.viewport(&frozen).unwrap();
        assert_eq!(view.layout.limit, 9 * h);
        let mut tiles = crate::render::images::tiles(
            &frozen,
            &frozen.rows[5],
            5,
            (w, h),
            (0, 5 * h),
            (size.0 as usize, size.1 as usize),
        );
        assert_eq!(tiles.len(), 3);
        tiles.retain_mut(|tile| view.project(&mut tile.rect, &mut tile.uv));
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[1].rect[0], (26 * w) as f32);
        for delta in [0, 7, isize::MAX] {
            frozen.scroll_preview(delta);
            renderer.draw(&frozen, size.0, size.1, "");
            let pixel =
                |x: usize, y: usize| renderer.pixels[y * size.0 as usize + x];
            assert_eq!(pixel(10 * w, 2 * h), 0xff0000);
            for (i, &before) in original.iter().enumerate() {
                let (x, y) = (i % size.0 as usize, i / size.0 as usize);
                if !(10 * w..26 * w).contains(&x)
                    || !(2 * h..6 * h).contains(&y)
                {
                    assert_eq!(renderer.pixels[i], before);
                }
            }
            let view = renderer.viewport(&frozen).unwrap();
            let tint = frozen.theme().palette[6];
            let cues = view.indicator(tint);
            assert_eq!(
                cues.iter().any(|r| r.color == tint
                    && r.bounds[2] == 1
                    && r.bounds[1] < 2 * h + 10),
                delta != 0
            );
            assert_eq!(
                cues.iter().any(|r| r.color == tint
                    && r.bounds[2] == 1
                    && r.bounds[1] > 6 * h - 10),
                delta != isize::MAX
            );
        }
    }
}
