use std::{error::Error, sync::Arc};
use wgpu::DepthStencilState;
use wgpu_glyph::{GlyphBrush, GlyphBrushBuilder, Section, Text, ab_glyph};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

fn main() -> Result<(), Box<dyn Error>> {
    env_logger::init();

    let event_loop = winit::event_loop::EventLoop::new()?;
    let mut app = App::new();

    event_loop.run_app(&mut app)?;

    Ok(())
}

struct App {
    render_state: Option<RenderState>,
}

impl App {
    fn new() -> Self {
        Self { render_state: None }
    }
}

impl winit::application::ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if let Some(render_state) = &self.render_state {
            render_state.window.request_redraw();
            return;
        }

        let attrs =
            winit::window::Window::default_attributes().with_resizable(false);
        let window = event_loop
            .create_window(attrs)
            .expect("Failed to create window");
        let render_state =
            futures::executor::block_on(RenderState::new(window));

        self.render_state = Some(render_state);
    }

    fn suspended(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {
        self.render_state = None;
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        if let Some(render_state) = self.render_state.as_mut() {
            render_state.window_event(event_loop, window_id, event);
        }
    }
}

struct RenderState {
    window: Arc<winit::window::Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    staging_belt: wgpu::util::StagingBelt,
    surface_config: wgpu::SurfaceConfiguration,
    glyph_brush: GlyphBrush<DepthStencilState>,
    depth_view: wgpu::TextureView,
}

impl RenderState {
    async fn new(window: winit::window::Window) -> Self {
        let size = window.inner_size();
        let winit::dpi::PhysicalSize { width, height } = size;

        let window = Arc::new(window);

        let instance = wgpu::Instance::new(
            wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
                Arc::clone(&window),
            )),
        );

        let surface = instance
            .create_surface(Arc::clone(&window))
            .expect("Failed to create surface");

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .expect("Failed to obtain adapter");

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .expect("Failed to obtain device");

        // Create staging belt
        let staging_belt = wgpu::util::StagingBelt::new(device.clone(), 1024);

        let surface_config = {
            let mut cfg = surface
                .get_default_config(&adapter, width, height)
                .expect("Failed to obtain surface configuration");
            cfg.format = FORMAT;

            cfg
        };

        surface.configure(&device, &surface_config);

        let depth_view = {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Depth buffer"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                view_formats: &[],
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            });

            tex.create_view(&wgpu::TextureViewDescriptor::default())
        };

        // Prepare glyph_brush
        let inconsolata = ab_glyph::FontArc::try_from_slice(include_bytes!(
            "Inconsolata-Regular.ttf"
        ))
        .expect("Failed to load font");

        let glyph_brush = GlyphBrushBuilder::using_font(inconsolata)
            .depth_stencil_state(wgpu::DepthStencilState {
                format: depth_view.texture().format(),
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            })
            .build(&device, surface_config.format);

        Self {
            window,
            surface,
            device,
            queue,
            staging_belt,
            surface_config,
            glyph_brush,
            depth_view,
        }
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        if self.window.id() != window_id {
            return;
        }

        match event {
            winit::event::WindowEvent::CloseRequested => event_loop.exit(),
            winit::event::WindowEvent::Resized(new_size) => {
                self.resized(new_size);
            }
            winit::event::WindowEvent::RedrawRequested => {
                self.draw();
            }
            _ => {
                self.window.request_redraw();
            }
        }
    }

    fn resized(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
        self.surface_config.width = new_size.width;
        self.surface_config.height = new_size.height;

        self.surface.configure(&self.device, &self.surface_config);
        self.window.request_redraw();
    }

    fn draw(&mut self) {
        // Get the next frame
        let curr_tex = self.surface.get_current_texture();

        let frame = match curr_tex {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(_)
            | wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.surface_config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Occluded => return,
            wgpu::CurrentSurfaceTexture::Lost => {
                panic!("Lost surface");
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                panic!("Surface validation error");
            }
        };

        let tex_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        // Get a command encoder for the current frame
        let mut encoder = self.device.create_command_encoder(
            &wgpu::CommandEncoderDescriptor {
                label: Some("Redraw"),
            },
        );

        self.render(&mut encoder, tex_view);

        self.staging_belt.finish();

        let cmd_buf = encoder.finish();
        self.queue.submit(Some(cmd_buf));
        self.queue.present(frame);

        // Recall unused staging buffers
        self.staging_belt.recall();
    }

    fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        tex_view: wgpu::TextureView,
    ) {
        let &wgpu::SurfaceConfiguration { width, height, .. } =
            &self.surface_config;
        let bounds = (width as f32, height as f32);

        // Clear frame
        {
            let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Render pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &tex_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.4,
                            g: 0.4,
                            b: 0.4,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }

        // Queue text on top, it will be drawn first.
        // Depth buffer will make it appear on top.
        self.glyph_brush.queue(Section {
            screen_position: (30.0, 30.0),
            text: vec![
                Text::default()
                    .with_text("On top")
                    .with_scale(95.0)
                    .with_color([0.8, 0.8, 0.8, 1.0])
                    .with_z(0.9_f32),
            ],
            ..Section::default()
        });

        // Queue background text next.
        // Without a depth buffer, this text would be rendered on top of the
        // previous queued text.
        self.glyph_brush.queue(Section {
            bounds,
            text: vec![
                Text::default()
                    .with_text(
                        &include_str!("lipsum.txt")
                            .replace("\n\n", "")
                            .repeat(10),
                    )
                    .with_scale(30.0)
                    .with_color([0.05, 0.05, 0.1, 1.0])
                    .with_z(0.2_f32),
            ],
            ..Section::default()
        });

        // Draw all the text!
        self.glyph_brush
            .draw_queued(
                &self.device,
                &mut self.staging_belt,
                encoder,
                &tex_view,
                wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                },
                width,
                height,
            )
            .expect("Draw queued");
    }
}
