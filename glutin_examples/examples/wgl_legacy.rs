//! Compare regular and legacy WGL initialization with a single hidden frame.
#[cfg(not(wgl_backend))]
fn main() {}

#[cfg(wgl_backend)]
mod wgl_probe {
    use std::cell::Cell;
    use std::error::Error;
    use std::ffi::CStr;
    use std::num::NonZeroU32;
    use std::rc::Rc;
    use std::time::Instant;

    use glutin::config::{ConfigTemplateBuilder, GlConfig};
    use glutin::context::{ContextAttributesBuilder, GlProfile};
    use glutin::display::{AsRawDisplay, GetGlDisplay, RawDisplay};
    use glutin::prelude::*;
    use glutin::surface::SwapInterval;
    use glutin_examples::gl;
    use glutin_winit::{DisplayBuilder, GlWindow};
    use raw_window_handle::HasWindowHandle;
    use winit::application::ApplicationHandler;
    use winit::dpi::{PhysicalPosition, PhysicalSize};
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::window::{WindowAttributes, WindowId};

    type ProbeResult = Result<(), Box<dyn Error>>;

    struct Probe {
        legacy: bool,
        verify: bool,
        start: Instant,
        status: Rc<Cell<Option<ProbeResult>>>,
    }

    impl Probe {
        fn render(&self, event_loop: &dyn ActiveEventLoop) -> ProbeResult {
            let attributes = WindowAttributes::default()
                .with_surface_size(PhysicalSize::new(1120, 720))
                .with_position(PhysicalPosition::new(-12000, -12000))
                .with_visible(false)
                .with_active(false);
            let mut builder = DisplayBuilder::new().with_window_attributes(Some(attributes));
            let template = ConfigTemplateBuilder::new().with_depth_size(0).with_stencil_size(0);

            if self.legacy {
                builder = builder.without_wgl_bootstrap();
            }
            if self.legacy && self.verify {
                let unavailable = builder.clone().build(
                    event_loop,
                    template.clone().with_multisampling(4),
                    |mut configs| configs.next().expect("missing framebuffer configuration"),
                );
                let error = unavailable.expect_err("legacy WGL must reject MSAA");
                assert!(error.downcast_ref::<glutin::error::Error>().unwrap().not_supported());
            }

            let (window, config) = builder.build(event_loop, template, |mut configs| {
                configs.next().expect("missing framebuffer configuration")
            })?;
            let window = window.expect("the builder has window attributes");
            let display = config.display();
            assert!(matches!(display.raw_display(), RawDisplay::Wgl));
            let configured = self.start.elapsed();
            let hwnd = Some(window.window_handle()?.as_raw());
            let context_attributes = ContextAttributesBuilder::new().build(hwnd);
            if self.legacy && self.verify {
                let core_attributes =
                    ContextAttributesBuilder::new().with_profile(GlProfile::Core).build(hwnd);
                let error = unsafe { display.create_context(&config, &core_attributes) }
                    .expect_err("legacy WGL must reject a requested core profile");
                assert!(error.not_supported());
            }
            let context = unsafe { display.create_context(&config, &context_attributes)? };
            let surface_attributes = window.build_surface_attributes(Default::default())?;
            let surface = unsafe { display.create_window_surface(&config, &surface_attributes)? };
            let context = context.make_current(&surface)?;
            let current = self.start.elapsed();
            let gl = gl::Gl::load_with(|name| {
                let name = std::ffi::CString::new(name).unwrap();
                display.get_proc_address(&name)
            });
            let mut rgba = [0u8; 4];
            let hardware = unsafe {
                gl.ClearColor(0.125, 0.5, 0.75, 1.0);
                gl.Clear(gl::COLOR_BUFFER_BIT);
                gl.ReadPixels(0, 0, 1, 1, gl::RGBA, gl::UNSIGNED_BYTE, rgba.as_mut_ptr().cast());
                let renderer = CStr::from_ptr(gl.GetString(gl::RENDERER).cast()).to_string_lossy();
                let version = CStr::from_ptr(gl.GetString(gl::VERSION).cast()).to_string_lossy();
                format!("{renderer} {version}")
            };
            assert!(rgba[..3].iter().zip([32u8, 128, 191]).all(|(&a, b)| a.abs_diff(b) <= 2));
            assert!(config.num_samples() == 0 || !self.legacy);

            let wait = SwapInterval::Wait(NonZeroU32::MIN);
            let swap_control = match surface.set_swap_interval(&context, wait) {
                Ok(()) => {
                    let get = display.get_proc_address(c"wglGetSwapIntervalEXT");
                    assert!(!matches!(get as usize, 0..=3 | usize::MAX));
                    let get: unsafe extern "system" fn() -> i32 =
                        unsafe { std::mem::transmute(get) };
                    assert_eq!(unsafe { get() }, 1);
                    surface.set_swap_interval(&context, SwapInterval::DontWait)?;
                    assert_eq!(unsafe { get() }, 0);
                    "verified"
                },
                Err(error) if error.not_supported() => "unavailable",
                Err(error) => return Err(error.into()),
            };
            surface.swap_buffers(&context)?;
            let first_swap = self.start.elapsed();
            let not_current = context.make_not_current()?;
            if self.legacy && self.verify {
                let error = surface
                    .set_swap_interval(&not_current.treat_as_possibly_current(), wait)
                    .expect_err("swap control requires this context to be current");
                assert_eq!(error.error_kind(), glutin::error::ErrorKind::BadCurrentSurface);
            }
            println!(
                "legacy={} configured_us={} current_us={} first_swap_us={} \
                 swap_control={swap_control} rgba={rgba:?} renderer={hardware}",
                self.legacy,
                configured.as_micros(),
                current.as_micros(),
                first_swap.as_micros()
            );
            Ok(())
        }
    }

    impl ApplicationHandler for Probe {
        fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
            self.status.set(Some(self.render(event_loop)));
            event_loop.exit();
        }

        fn window_event(
            &mut self,
            _event_loop: &dyn ActiveEventLoop,
            _window_id: WindowId,
            _event: WindowEvent,
        ) {
        }
    }

    pub fn run() -> ProbeResult {
        let start = Instant::now();
        let legacy = std::env::args_os().any(|arg| arg == "--legacy");
        let verify = std::env::args_os().any(|arg| arg == "--verify");
        let status = Rc::new(Cell::new(None));
        EventLoop::new()?.run_app(Box::new(Probe {
            legacy,
            verify,
            start,
            status: status.clone(),
        }))?;
        status.take().ok_or_else(|| std::io::Error::other("window startup was skipped"))?
    }
}

#[cfg(wgl_backend)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    wgl_probe::run()
}
