//! Premultiplied sRGB pixels, with source-over blending in linear light.

pub(super) fn premultiply(rgb: u32, alpha: f32) -> u32 {
    let channel = |shift: u32| {
        ((((rgb >> shift) & 255) as f32 * alpha).round() as u32) << shift
    };
    ((alpha * 255.0).round() as u32) << 24
        | channel(16)
        | channel(8)
        | channel(0)
}

// Text and overlays repeatedly blend the same colors and coverage levels.
const CACHE_SIZE: usize = 4096;

#[derive(Clone, Copy)]
struct Blend {
    key: (u32, u32, u8),
    pixel: u32,
}

pub(super) struct CoverageCache {
    entries: Box<[Option<Blend>]>,
}

impl Default for CoverageCache {
    fn default() -> Self {
        Self {
            entries: vec![None; CACHE_SIZE].into_boxed_slice(),
        }
    }
}

impl CoverageCache {
    pub fn blend(&mut self, bg: u32, fg: u32, alpha: u8) -> u32 {
        match alpha {
            0 => bg,
            255 => fg | 0xff000000,
            _ => {
                let colors = bg ^ fg.rotate_left(13);
                let hash = colors.wrapping_mul(0x9e37_79b9) >> 16;
                let index = (hash ^ u32::from(alpha)) as usize % CACHE_SIZE;
                let entry = &mut self.entries[index];
                let key = (bg, fg, alpha);
                if let Some(hit) = *entry
                    && hit.key == key
                {
                    return hit.pixel;
                }
                let pixel = blend(bg, fg, alpha);
                *entry = Some(Blend { key, pixel });
                pixel
            }
        }
    }
}

fn blend(bg: u32, fg: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return bg;
    }
    if alpha == 255 {
        return fg | 0xff000000;
    }
    let src = decoded_channels(255);
    let dst = decoded_channels((bg >> 24) as u8);
    let source_alpha = f32::from(alpha) / 255.0;
    let dest_alpha = (bg >> 24) as f32 / 255.0;
    let remaining = dest_alpha * (1.0 - source_alpha);
    let out_alpha = source_alpha + remaining;
    let channel = |shift: u32| {
        let source = src[((fg >> shift) & 255) as usize];
        let dest = dst[((bg >> shift) & 255) as usize];
        let linear = (source * source_alpha + dest * remaining) / out_alpha;
        ((encode(linear) * out_alpha * 255.0).round() as u32) << shift
    };
    ((out_alpha * 255.0).round() as u32) << 24
        | channel(16)
        | channel(8)
        | channel(0)
}

fn decoded_channels(alpha: u8) -> &'static [f32; 256] {
    use std::sync::OnceLock;
    static CHANNELS: [OnceLock<[f32; 256]>; 256] =
        [const { OnceLock::new() }; 256];
    CHANNELS[alpha as usize].get_or_init(|| {
        if alpha == 0 {
            return [0.0; 256];
        }
        let alpha = f32::from(alpha) / 255.0;
        std::array::from_fn(|i| decode((i as f32 / 255.0 / alpha).min(1.0)))
    })
}

fn decode(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn encode(value: f32) -> f32 {
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_coverage_matches_linear_blending_when_colors_change() {
        let mut cache = CoverageCache::default();
        for bg in [0, 0x80402010, 0xff000000, 0] {
            for fg in [0, 0x123456, 0xffffff, 0] {
                for a in 0..=255 {
                    let expected = blend(bg, fg, a);
                    assert_eq!(cache.blend(bg, fg, a), expected);
                    assert_eq!(cache.blend(bg, fg, a), expected);
                }
            }
        }
    }

    #[test]
    fn decoded_channels_match_the_premultiplied_formula() {
        for alpha in 0..=255 {
            let table = decoded_channels(alpha);
            let opacity = f32::from(alpha) / 255.0;
            for (i, &value) in table.iter().enumerate() {
                let expected = if opacity == 0.0 {
                    0.0
                } else {
                    decode((i as f32 / 255.0 / opacity).min(1.0))
                };
                assert_eq!(value, expected);
            }
        }
    }

    #[test]
    fn coverage_preserves_foreground_and_premultiplied_alpha() {
        assert_eq!(premultiply(0xffffff, 0.0), 0);
        assert_eq!(blend(0, 0xffffff, 128), 0x80808080);
        assert_eq!(blend(0x80402010, 0xffffff, 0), 0x80402010);
        assert_eq!(blend(0x80402010, 0x123456, 255), 0xff123456);
        // Half white over opaque black gives sRGB 188 after linear blending.
        assert_eq!(blend(0xff000000, 0xffffff, 128), 0xffbcbcbc);
    }
}
