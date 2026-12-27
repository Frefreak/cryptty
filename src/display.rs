use std::num::NonZeroU32;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use cryptty::{
    config,
    options::RendererChoice,
    render::{Renderer, gpu::Gpu},
    terminal::Terminal,
};
use softbuffer::{AlphaMode, Context, Pixel, Surface};
use winit::window::Window;

enum Backend {
    Software(Surface<Arc<Window>, Arc<Window>>),
    Gpu(Box<Gpu>),
}

pub struct Display {
    backend: Option<Backend>,
    automatic: bool,
    settings: config::Window,
    software_opacity: config::Opacity,
    last_damage: Range<usize>,
    #[cfg(target_os = "linux")]
    blur: std::cell::OnceCell<Option<crate::wayland_blur::Blur>>,
}

impl Display {
    pub fn new(
        window: Arc<Window>,
        choice: RendererChoice,
        settings: config::Window,
    ) -> Result<Self> {
        let backend = match choice {
            RendererChoice::Software => software(window.clone())?,
            RendererChoice::Auto | RendererChoice::Gpu { .. } => {
                let selected = match choice {
                    RendererChoice::Gpu { adapter } => adapter,
                    _ => None,
                };
                match Gpu::with_settings(window.clone(), selected, settings) {
                    Ok(gpu) => Backend::Gpu(Box::new(gpu)),
                    Err(error) if choice == RendererChoice::Auto => {
                        eprintln!("Cryptty: GPU unavailable: {error:#}");
                        software(window.clone())?
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let mut display = Self {
            backend: Some(backend),
            automatic: choice == RendererChoice::Auto,
            settings,
            software_opacity: Default::default(),
            last_damage: 0..0,
            #[cfg(target_os = "linux")]
            blur: std::cell::OnceCell::new(),
        };
        display.configure_window(&window, settings);
        Ok(display)
    }

    pub fn configure_window(
        &mut self,
        window: &Arc<Window>,
        settings: config::Window,
    ) {
        self.settings = settings;
        let transparent = if let Some(Backend::Gpu(gpu)) = &mut self.backend {
            gpu.set_opacity(settings.opacity)
        } else {
            let supported = cfg!(target_os = "linux")
                && matches!(&self.backend, Some(Backend::Software(surface))
                    if surface.supports_alpha_mode(AlphaMode::Premultiplied));
            self.software_opacity = if supported {
                settings.opacity
            } else {
                Default::default()
            };
            if settings.opacity.transparent() && !supported {
                eprintln!(
                    "Cryptty: software surface does not support transparency"
                );
            }
            self.software_opacity.transparent()
        };
        window.set_transparent(transparent);
        self.set_blur(window, transparent && settings.blur);
    }

    fn set_blur(&mut self, window: &Arc<Window>, enabled: bool) {
        #[cfg(target_os = "linux")]
        {
            if enabled {
                self.blur.get_or_init(|| {
                    match crate::wayland_blur::Blur::new(window.clone()) {
                        Ok(blur) => blur,
                        Err(error) => {
                            eprintln!(
                                "Cryptty: background blur unavailable: {error:#}"
                            );
                            None
                        }
                    }
                });
            }
            if let Some(blur) = self.blur.get().and_then(Option::as_ref) {
                blur.set_enabled(enabled);
                window.set_blur(false);
                return;
            }
        }
        window.set_blur(enabled);
    }

    pub fn frame_interval(&self, window: &Window) -> Duration {
        // Leave the event loop available while Metal recycles its drawables.
        #[cfg(target_os = "macos")]
        if matches!(self.backend, Some(Backend::Gpu(_))) {
            let millihertz = window
                .current_monitor()
                .and_then(|monitor| monitor.refresh_rate_millihertz())
                .filter(|rate| *rate > 0)
                .unwrap_or(60_000);
            return Duration::from_secs_f64(1000.0 / f64::from(millihertz));
        }
        let _ = window;
        Duration::ZERO
    }

    pub fn is_gpu(&self) -> bool {
        matches!(self.backend, Some(Backend::Gpu(_)))
    }

    pub fn clear_glyphs(&mut self) {
        if let Some(Backend::Gpu(gpu)) = &mut self.backend {
            gpu.clear_glyphs();
        }
    }

    pub fn draw(
        &mut self,
        window: &Arc<Window>,
        renderer: &mut Renderer,
        terminal: &Terminal,
        preedit: &str,
        request_frame_callback: bool,
    ) -> Result<()> {
        if let Some(Backend::Gpu(gpu)) = &mut self.backend {
            match gpu.draw(
                window,
                renderer,
                terminal,
                preedit,
                request_frame_callback,
            ) {
                Ok(()) => return Ok(()),
                Err(error) if self.automatic => {
                    eprintln!(
                        "Cryptty: GPU failed: {error:#}; switching to software"
                    );
                    self.set_blur(window, false);
                    self.backend.take();
                    self.backend = Some(software(window.clone())?);
                    self.configure_window(window, self.settings);
                    renderer.invalidate();
                }
                Err(error) => return Err(error),
            }
        }
        let Some(Backend::Software(surface)) = &mut self.backend else {
            anyhow::bail!("No display backend");
        };
        let size = window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        let transparent = self.software_opacity.transparent();
        surface
            .configure(
                width,
                height,
                if transparent {
                    AlphaMode::Premultiplied
                } else {
                    AlphaMode::Opaque
                },
            )
            .map_err(|e| anyhow::anyhow!("resize software surface: {e}"))?;
        renderer.set_opacity(self.software_opacity);
        let damage = renderer.draw_with_damage(
            terminal,
            size.width,
            size.height,
            preedit,
        );
        let mut buffer = surface
            .next_buffer()
            .map_err(|e| anyhow::anyhow!("acquire software buffer: {e}"))?;
        let rows = rows_to_copy(
            buffer.age(),
            &damage,
            &self.last_damage,
            size.height as usize,
        );
        self.last_damage = damage;
        for (dst, src) in buffer
            .pixel_rows()
            .zip(renderer.pixels.chunks_exact(size.width as usize))
            .skip(rows.start)
            .take(rows.len())
        {
            for (dst, &src) in dst.iter_mut().zip(src) {
                *dst = Pixel {
                    r: (src >> 16) as u8,
                    g: (src >> 8) as u8,
                    b: src as u8,
                    a: if transparent { (src >> 24) as u8 } else { 255 },
                };
            }
        }
        window.pre_present_notify();
        let rect =
            NonZeroU32::new(rows.len() as u32).map(|height| softbuffer::Rect {
                x: 0,
                y: rows.start as u32,
                width,
                height,
            });
        buffer
            .present_with_damage(rect.as_slice())
            .map_err(|e| anyhow::anyhow!("present frame: {e}"))?;
        Ok(())
    }
}

// A double-buffered surface also needs the intervening frame's changes.
fn rows_to_copy(
    age: u8,
    current: &Range<usize>,
    previous: &Range<usize>,
    height: usize,
) -> Range<usize> {
    match age {
        1 => current.clone(),
        2 if previous.is_empty() => current.clone(),
        2 if current.is_empty() => previous.start..previous.end.min(height),
        2 => {
            current.start.min(previous.start)
                ..current.end.max(previous.end).min(height)
        }
        _ => 0..height,
    }
}

fn software(window: Arc<Window>) -> Result<Backend> {
    window.set_blur(false);
    window.set_transparent(false);
    let context = Context::new(window.clone())
        .map_err(|e| anyhow::anyhow!("software display: {e}"))?;
    let surface = Surface::new(&context, window)
        .map_err(|e| anyhow::anyhow!("software surface: {e}"))?;
    eprintln!("Cryptty: software renderer");
    Ok(Backend::Software(surface))
}

#[test]
fn copy_covers_intervening_damage_or_the_whole_unknown_buffer() {
    let now = 12..20;
    let last = 4..9;
    assert_eq!(rows_to_copy(0, &now, &last, 24), 0..24);
    assert_eq!(rows_to_copy(1, &now, &last, 24), 12..20);
    assert_eq!(rows_to_copy(2, &now, &last, 24), 4..20);
    assert_eq!(rows_to_copy(2, &last, &now, 16), 4..16);
    assert_eq!(rows_to_copy(2, &(0..0), &now, 24), 12..20);
    assert_eq!(rows_to_copy(2, &last, &(0..0), 24), 4..9);
    assert_eq!(rows_to_copy(3, &now, &last, 24), 0..24);
}
