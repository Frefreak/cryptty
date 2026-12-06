use super::Style;
use crate::graphics::Raster;
use anyhow::{Result, ensure};

pub(super) fn render(
    input: &str,
    (w, h): (u32, u32),
    style: Style,
) -> Result<Raster> {
    ensure!(
        w > 0
            && h > 0
            && w <= 8192
            && h <= 8192
            && u64::from(w) * u64::from(h) <= 4_194_304,
        "Block too large"
    );
    let ast = ratex_parser::parser::parse(input)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let [_, r, g, b] = style.foreground.to_be_bytes();
    let color = ratex_types::color::Color::rgb(
        f32::from(r) / 255.,
        f32::from(g) / 255.,
        f32::from(b) / 255.,
    );
    let layout = ratex_layout::layout(
        &ast,
        &ratex_layout::LayoutOptions::default().with_color(color),
    );
    ratex_layout::validate_layout(&layout).map_err(anyhow::Error::msg)?;
    let list = ratex_layout::to_display_list(&layout);
    let font_size = (style.cell.1 as f32 * 0.85)
        .min(w as f32 / list.width.max(0.01) as f32)
        .min(h as f32 / (list.height + list.depth).max(0.01) as f32);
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
    image::imageops::replace(
        &mut canvas,
        &glyphs,
        i64::from(w.saturating_sub(glyphs.width()) / 2),
        i64::from(h.saturating_sub(glyphs.height()) / 2),
    );
    Ok(Raster {
        width: w,
        height: h,
        rgba: canvas.into_raw(),
    })
}
