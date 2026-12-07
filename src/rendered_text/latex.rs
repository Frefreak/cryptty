use super::Style;
mod source;
use crate::graphics::Raster;
use anyhow::{Result, ensure};
use image::{RgbaImage, imageops};
use ratex_types::math_style::MathStyle;
#[cfg(test)]
pub(super) use source::occupied_width;
pub(super) use source::{Formula, formulas};

pub(super) fn render(formula: &Formula, style: Style) -> Result<Raster> {
    let left = formula.spans.iter().map(|s| s.start).min().unwrap();
    let right = formula.spans.iter().map(|s| s.end).max().unwrap();
    let w = (right - left) as u32 * style.cell.0;
    let h = formula.spans.len() as u32 * style.cell.1;
    ensure!(
        w > 0
            && h > 0
            && w <= 8192
            && h <= 8192
            && u64::from(w) * u64::from(h) <= 4_194_304,
        "Block too large"
    );
    let ast = ratex_parser::parser::parse(&formula.input)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let [_, r, g, b] = style.foreground.to_be_bytes();
    let color = ratex_types::color::Color::rgb(
        f32::from(r) / 255.,
        f32::from(g) / 255.,
        f32::from(b) / 255.,
    );
    let layout = ratex_layout::layout(
        &ast,
        &ratex_layout::LayoutOptions::default()
            .with_style(formula.style)
            .with_color(color),
    );
    ratex_layout::validate_layout(&layout).map_err(anyhow::Error::msg)?;
    let list = ratex_layout::to_display_list(&layout);
    let wrapped = formula.style == MathStyle::Text && formula.spans.len() > 1;
    // Keep display ink clear of prose on the delimiter rows.
    let inset_top = if !wrapped && formula.spans[0].start > left {
        style.cell.1
    } else {
        0
    };
    let inset_bottom = if !wrapped && formula.spans.last().unwrap().end < right
    {
        style.cell.1
    } else {
        0
    };
    let (available_w, available_h) = if wrapped {
        let columns: usize = formula.spans.iter().map(|s| s.len()).sum();
        ((columns as u32 * style.cell.0).min(8192), style.cell.1)
    } else {
        (w, h - inset_top - inset_bottom)
    };
    let font_size = (style.cell.1 as f32 * 0.85)
        .min(available_w as f32 / list.width.max(0.01) as f32)
        .min(available_h as f32 / (list.height + list.depth).max(0.01) as f32);
    let options = ratex_render::RenderOptions {
        font_size,
        padding: 0.,
        background_color: ratex_types::color::Color::new(0., 0., 0., 0.),
        ..Default::default()
    };
    let png = ratex_render::render_to_png(&list, &options)
        .map_err(anyhow::Error::msg)?;
    let glyphs =
        image::load_from_memory_with_format(&png, image::ImageFormat::Png)?
            .into_rgba8();
    let mut canvas = image::RgbaImage::new(w, h);
    if wrapped {
        let mut breaks = vec![0];
        if let ratex_layout::layout_box::BoxContent::HBox(children) =
            &layout.content
        {
            let mut advance = 0.;
            for child in children {
                advance += child.width;
                let x = (advance * f64::from(font_size)).round() as u32;
                if x > *breaks.last().unwrap()
                    && x < glyphs.width()
                    && (0..glyphs.height())
                        .all(|y| glyphs.get_pixel(x, y)[3] == 0)
                {
                    breaks.push(x);
                }
            }
        }
        breaks.push(glyphs.width());
        wrap_ink(&mut canvas, &glyphs, &breaks, formula, left, style.cell);
    } else {
        imageops::replace(
            &mut canvas,
            &glyphs,
            i64::from(w.saturating_sub(glyphs.width()) / 2),
            i64::from(
                inset_top + available_h.saturating_sub(glyphs.height()) / 2,
            ),
        );
    }
    Ok(Raster {
        width: w,
        height: h,
        rgba: canvas.into_raw(),
    })
}

// Use the nearest clear box boundary for each physical row break.
fn wrap_ink(
    canvas: &mut RgbaImage,
    glyphs: &RgbaImage,
    gaps: &[u32],
    formula: &Formula,
    left: usize,
    cell: (u32, u32),
) {
    let width = glyphs.width();
    let total: usize = formula.spans.iter().map(|s| s.len()).sum();
    let mut used = 0;
    let mut start = 0;
    for (dy, span) in formula.spans.iter().enumerate() {
        used += span.len();
        let target =
            (used as f64 * f64::from(width) / total as f64).round() as u32;
        let idx = gaps.partition_point(|&x| x < target);
        let end = if idx > 0 && target - gaps[idx - 1] < gaps[idx] - target {
            gaps[idx - 1]
        } else {
            gaps[idx]
        };
        if end == start {
            continue;
        }
        let mut piece =
            imageops::crop_imm(glyphs, start, 0, end - start, glyphs.height())
                .to_image();
        let room = span.len() as u32 * cell.0;
        if piece.width() > room || piece.height() > cell.1 {
            let scale = (room as f64 / piece.width() as f64)
                .min(cell.1 as f64 / piece.height() as f64);
            let w = (piece.width() as f64 * scale).round().max(1.) as u32;
            let h = (piece.height() as f64 * scale).round().max(1.) as u32;
            piece =
                imageops::resize(&piece, w, h, imageops::FilterType::Triangle);
        }
        let x =
            (span.start - left) as u32 * cell.0 + (room - piece.width()) / 2;
        let y = dy as u32 * cell.1 + cell.1.saturating_sub(piece.height()) / 2;
        imageops::replace(canvas, &piece, x.into(), y.into());
        start = end;
    }
}
