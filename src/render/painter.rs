use anyhow::{Context, Result};

use super::{Renderer, atlas::Atlas, linear, scene};
use crate::terminal::Terminal;

fn changed_quads<T: bytemuck::Pod>(
    old: &[T],
    new: &[T],
) -> Option<std::ops::Range<usize>> {
    // Compare the exact bytes the GPU will see.
    let equal = |a: &T, b: &T| bytemuck::bytes_of(a) == bytemuck::bytes_of(b);
    let start = old.iter().zip(new).take_while(|(a, b)| equal(a, b)).count();
    let mut end = new.len();
    if old.len() == new.len() {
        while end > start && equal(&old[end - 1], &new[end - 1]) {
            end -= 1;
        }
    }
    (start < end).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::changed_quads;

    #[test]
    fn uploads_cover_changes_growth_and_shrinkage() {
        assert_eq!(changed_quads(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(changed_quads(&[1, 2, 3], &[1, 4, 3]), Some(1..2));
        assert_eq!(changed_quads(&[1, 2], &[1, 2, 3]), Some(2..3));
        assert_eq!(changed_quads(&[1, 2, 3], &[1, 2]), None);
        assert_eq!(changed_quads(&[1, 2, 3], &[1, 4]), Some(1..2));
        assert_eq!(changed_quads::<u32>(&[], &[]), None);
        assert_eq!(changed_quads(&[], &[1, 2]), Some(0..2));
    }
}

pub(super) struct Painter {
    atlas: Atlas,
    linear: Option<linear::LinearFrame>,
    linear_format: wgpu::TextureFormat,
    opacity: crate::config::Opacity,
    viewport: wgpu::Buffer,
    viewport_size: (u32, u32),
    bindings: wgpu::BindGroup,
    pipelines: Vec<wgpu::RenderPipeline>,
    vertices: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    images: std::collections::BTreeMap<u64, super::images::GpuImage>,
    scene: scene::Cache,
    uploaded: Vec<scene::Quad>,
}

impl Painter {
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        backend: wgpu::Backend,
        color_format: crate::config::OpenGlColorFormat,
        opacity: crate::config::Opacity,
    ) -> Self {
        let atlas = Atlas::new(device);
        let viewport = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewport"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("terminal bindings"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float {
                                filterable: false,
                            },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                ],
            });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terminal bindings"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: viewport.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        &atlas.texture.create_view(&Default::default()),
                    ),
                },
            ],
        });
        let vertices = vertex_buffer(device, 64);
        let mut painter = Self {
            atlas,
            linear: None,
            linear_format: linear::format(backend, color_format),
            opacity: Default::default(),
            viewport,
            viewport_size: (0, 0),
            bindings,
            pipelines: Vec::new(),
            vertices,
            layout,
            images: Default::default(),
            scene: Default::default(),
            uploaded: Vec::new(),
        };
        painter.set_opacity(device, format, opacity);
        painter
    }

    pub fn set_opacity(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        opacity: crate::config::Opacity,
    ) {
        if self.pipelines.is_empty()
            || self.opacity.transparent() != opacity.transparent()
        {
            let target_format = if opacity.transparent() {
                self.linear = Some(linear::LinearFrame::new(
                    device,
                    format,
                    self.linear_format,
                ));
                self.linear_format
            } else {
                self.linear = None;
                format
            };
            self.pipelines = pipelines(
                device,
                &self.layout,
                target_format,
                opacity.transparent(),
            );
        }
        self.opacity = opacity;
    }

    pub fn clear_glyphs(&mut self) {
        self.atlas.clear();
        self.scene.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        renderer: &mut Renderer,
        terminal: &Terminal,
        size: (u32, u32),
        preedit: &str,
    ) -> Result<()> {
        let frame = scene::build(
            renderer,
            &mut self.atlas,
            queue,
            terminal,
            size,
            preedit,
            &mut self.scene,
        )
        .or_else(|| {
            self.clear_glyphs();
            scene::build(
                renderer,
                &mut self.atlas,
                queue,
                terminal,
                size,
                preedit,
                &mut self.scene,
            )
        })
        .context("Visible glyphs exceed GPU atlas capacity")?;
        let end = (
            (size.0 as usize).saturating_sub(renderer.padding.0),
            (size.1 as usize).saturating_sub(renderer.padding.1),
        );
        let mut tiles = Vec::new();
        if !terminal.graphics.images.is_empty()
            || !terminal.rendered_blocks.is_empty()
        {
            for (y, row) in terminal.rows.iter().enumerate() {
                tiles.extend(super::images::tiles(
                    terminal,
                    row,
                    y,
                    (renderer.cell_width, renderer.cell_height),
                    renderer.cell_origin(0, y),
                    end,
                ));
            }
        }
        if let Some(view) = renderer.viewport(terminal) {
            tiles.retain_mut(|t| view.project(&mut t.rect, &mut t.uv));
            tiles.extend(view.pictures(terminal.rendered_blocks.len(), end));
        }
        tiles.sort_by_key(|tile| (tile.z, tile.id));
        super::images::prepare(
            &mut self.images,
            terminal,
            device,
            queue,
            &self.layout,
            &self.viewport,
            &tiles,
        )?;
        let overlay = frame.overlay;
        let mut quads = frame.quads;
        let text_end = quads.len();
        quads.extend(tiles.iter().map(scene::Quad::image));
        let bytes: &[u8] = bytemuck::cast_slice(&quads);
        if bytes.len() as u64 > self.vertices.size() {
            self.vertices =
                vertex_buffer(device, bytes.len().next_power_of_two() as u64);
            self.uploaded.clear();
        }
        if let Some(range) = changed_quads(&self.uploaded, &quads) {
            let stride = std::mem::size_of::<scene::Quad>();
            queue.write_buffer(
                &self.vertices,
                (range.start * stride) as u64,
                bytemuck::cast_slice(&quads[range]),
            );
        }
        self.scene.spare = std::mem::replace(&mut self.uploaded, quads);
        if size != self.viewport_size {
            queue.write_buffer(
                &self.viewport,
                0,
                bytemuck::cast_slice(&[size.0 as f32, size.1 as f32, 0.0, 0.0]),
            );
            self.viewport_size = size;
        }
        let mut encoder = device.create_command_encoder(&Default::default());
        let bg = scene::color(terminal.theme().background);
        let bg = bg.map(|channel| {
            if self.linear.is_some() {
                linear::decode(f64::from(channel))
            } else {
                f64::from(channel)
            }
        });
        let target = match &mut self.linear {
            Some(frame) => frame.prepare(device, size),
            None => view,
        };
        let opacity = f64::from(self.opacity.get());
        {
            let mut pass =
                encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("terminal frame"),
                    color_attachments: &[Some(
                        wgpu::RenderPassColorAttachment {
                            view: target,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color {
                                    r: bg[0] * opacity,
                                    g: bg[1] * opacity,
                                    b: bg[2] * opacity,
                                    a: opacity,
                                }),
                                store: wgpu::StoreOp::Store,
                            },
                        },
                    )],
                    ..Default::default()
                });
            pass.set_bind_group(0, &self.bindings, &[]);
            pass.set_vertex_buffer(0, self.vertices.slice(..));
            for pipeline in &self.pipelines {
                pass.set_pipeline(pipeline);
                if tiles.is_empty() {
                    pass.draw(0..4, 0..text_end as u32);
                    continue;
                }
                let behind_background =
                    tiles.partition_point(|t| t.z < -1_073_741_824);
                let behind_text = tiles.partition_point(|t| t.z < 0);
                for (images, text) in [
                    (0..behind_background, 0..frame.backgrounds),
                    (
                        behind_background..behind_text,
                        frame.backgrounds..overlay,
                    ),
                    (behind_text..tiles.len(), overlay..text_end),
                ] {
                    let mut start = images.start;
                    while start < images.end {
                        let id = tiles[start].id;
                        let end = start
                            + tiles[start..images.end]
                                .iter()
                                .take_while(|t| t.id == id)
                                .count();
                        pass.set_bind_group(0, &self.images[&id].bindings, &[]);
                        pass.draw(
                            0..4,
                            (text_end + start) as u32..(text_end + end) as u32,
                        );
                        start = end;
                    }
                    pass.set_bind_group(0, &self.bindings, &[]);
                    pass.draw(0..4, text.start as u32..text.end as u32);
                }
            }
        }
        if let Some(frame) = &self.linear {
            frame.encode(&mut encoder, view);
        }
        queue.submit([encoder.finish()]);
        Ok(())
    }
}

fn vertex_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("terminal quads"),
        size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn pipelines(
    device: &wgpu::Device,
    bindings: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    transparent: bool,
) -> Vec<wgpu::RenderPipeline> {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("terminal shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("gpu.wgsl").into()),
    });
    let layout =
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("terminal pipeline"),
            bind_group_layouts: &[Some(bindings)],
            immediate_size: 0,
        });
    let entries: &[(&str, wgpu::ColorWrites)] = if transparent {
        &[("transparent", wgpu::ColorWrites::ALL)]
    } else if cfg!(target_os = "linux") {
        // Swash uses grayscale masks, so all channels have equal coverage.
        &[("red", wgpu::ColorWrites::COLOR)]
    } else {
        &[
            ("red", wgpu::ColorWrites::RED),
            ("green", wgpu::ColorWrites::GREEN),
            ("blue", wgpu::ColorWrites::BLUE),
        ]
    };
    entries
        .iter()
        .map(|&(entry, mask)| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &[(
                            "linear_color",
                            u8::from(transparent) as f64,
                        )],
                        ..Default::default()
                    },
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<scene::Quad>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x4, 1 => Float32x4,
                            2 => Unorm8x4, 3 => Uint32,
                        ],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: mask,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        })
        .collect()
}
