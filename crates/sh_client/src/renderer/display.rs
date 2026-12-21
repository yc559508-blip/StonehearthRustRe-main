use sh_assets::i18n as lang;
use super::VulkanRenderer;
use std::sync::Arc;
use winit::window::Window;

//先建立交换链和画卷，加载完定义后再创建三维场景。
pub(crate) struct Display {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pub gpu_name: String,
    pub egui_renderer: egui_wgpu::Renderer,
}

impl Display {
    //主菜单和加载画面共用同一套 Vulkan 设备。
    pub fn new(window: Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..Default::default()
        });

        let surface = instance
            .create_surface(window)
            .map_err(|e| lang::trf("client.renderer.failed_create_vulkan_window_surface", &[format_args!("{e}")]))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| lang::tr("client.renderer.vulkan_graphiccard_adapter_available_detected").to_string())?;

        let info = adapter.get_info();
        if info.backend != wgpu::Backend::Vulkan {
            return Err(lang::trf("client.renderer.expected_use_vulkan_backend_actually", &[format_args!("{:?}", info.backend)]));
        }

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("stonehearth_vulkan_device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| lang::trf("client.renderer.request_vulkan_logic_device_failed", &[format_args!("{e}")]))?;

        let caps = surface.get_capabilities(&adapter);
        //优先使用单帧队列的 Mailbox（不撕裂且延迟低于 FIFO）；驱动不支持时退回标准 FIFO。
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        let output_format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(caps.formats[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: output_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            //只保留一张待呈现画面，减少镜头移动时的呈现延迟和画面错位。
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &config);
        let egui_renderer = egui_wgpu::Renderer::new(&device, output_format, None, 1, false);
        Ok(Self { device, queue, surface, config, gpu_name: info.name, egui_renderer })
    }

    //加载期间不需要地形和阴影通道。
    pub fn ui_surface(&mut self) -> UiSurface<'_> {
        UiSurface { device: &self.device, queue: &self.queue, config: &self.config, surface: &self.surface, egui_renderer: &mut self.egui_renderer }
    }
}

impl VulkanRenderer {
    //重载和正常帧使用同一套纹理缓存。
    pub(crate) fn ui_surface(&mut self) -> UiSurface<'_> {
        UiSurface { device: &self.device, queue: &self.queue, config: &self.config, surface: &self.surface, egui_renderer: &mut self.egui_renderer }
    }
}

//只借用提交界面所需的渲染资源。
pub(crate) struct UiSurface<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    config: &'a wgpu::SurfaceConfiguration,
    surface: &'a wgpu::Surface<'static>,
    egui_renderer: &'a mut egui_wgpu::Renderer,
}

impl UiSurface<'_> {
    //先同步纹理，再取得可绘制的帧。
    pub(super) fn begin(&mut self, egui_output: &egui::FullOutput) -> Result<wgpu::SurfaceTexture, wgpu::SurfaceError> {
        let _timing = sh_assets::profile::subsystem("client.renderer.waiting_exchange_chain", concat!(module_path!(), "::begin"));
        //最小化、切屏或重建交换链时，字体和页面贴图的增量仍需上传，否则后续帧不会重发。
        for (id, delta) in &egui_output.textures_delta.set {
            self.egui_renderer.update_texture(self.device, self.queue, *id, delta);
        }
        let frame_tex = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(error) => {
                for id in &egui_output.textures_delta.free {
                    self.egui_renderer.free_texture(id);
                }
                return Err(error);
            }
        };
        Ok(frame_tex)
    }

    //只绘制加载画面，交换链失效时按当前窗口尺寸重建。
    pub fn loading(mut self, ctx: &egui::Context, output: egui::FullOutput) {
        let frame = match self.begin(&output) {
            Ok(frame) => frame,
            Err(err @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Timeout)) => {
                log::warn!("{}", lang::trf("client.renderer.loading_image_could_get_frames", &[format_args!("{err}")]));
                self.surface.configure(self.device, self.config);
                return;
            }
            Err(e) => { log::error!("{}", lang::trf("client.renderer.loading_interface_drawing_failed", &[format_args!("{e}")])); return; }
        };
        let view = frame.texture.create_view(&Default::default());
        let encoder = self.device.create_command_encoder(&Default::default());
        self.present(ctx, output, encoder, frame, &view, wgpu::LoadOp::Clear(wgpu::Color::BLACK));
    }

    //主场景已经绘制时保留底图，启动画面直接清屏。
    pub(super) fn present(self, egui_ctx: &egui::Context, egui_output: egui::FullOutput,
        mut encoder: wgpu::CommandEncoder, frame_tex: wgpu::SurfaceTexture, color_view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>) {
        let _timing = sh_assets::profile::subsystem("client.renderer.interface_drawing_presentation", concat!(module_path!(), "::present"));
        //文字、裁剪区和绘制顶点都沿用该帧布局采用的像素密度。
        let pixels_per_point = egui_output.pixels_per_point;
        let tris = egui_ctx.tessellate(egui_output.shapes, pixels_per_point);
        let screen_desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point,
        };
        self.egui_renderer
            .update_buffers(self.device, self.queue, &mut encoder, &tris, &screen_desc);
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_ui_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            self.egui_renderer
                .render(&mut pass.forget_lifetime(), &tris, &screen_desc);
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        for id in &egui_output.textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
        let suboptimal = frame_tex.suboptimal;
        frame_tex.present();
        if suboptimal {
            self.surface.configure(self.device, self.config);
        }
    }
}
