use std::cell::RefCell;
use std::error::Error;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextAttributesBuilder, PossiblyCurrentContext};
use glutin::display::GetGlDisplay;
use glutin::prelude::*;
use glutin::surface::{Surface, WindowSurface};
use glutin_examples::gl::types::GLfloat;
use glutin_examples::{Renderer, gl_config_picker};
use glutin_winit::{self, DisplayBuilder, GlWindow};
use raw_window_handle::HasWindowHandle;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes};

fn main() -> Result<(), Box<dyn Error>> {
    let event_loop = EventLoop::new().unwrap();

    // `EventLoopProxy` allows you to wake up the main Winit event loop from any
    // thread.
    let event_loop_proxy = event_loop.create_proxy();

    let exit_state = Rc::new(RefCell::new(Ok(())));
    let app = App::new(event_loop_proxy, exit_state.clone());

    event_loop.run_app(Box::new(app))?;

    exit_state.replace(Ok(()))
}

struct App {
    event_loop_proxy: EventLoopProxy,
    exit_state: Rc<RefCell<Result<(), Box<dyn Error>>>>,
    state: Option<AppState>,
}

impl App {
    fn new(
        event_loop_proxy: EventLoopProxy,
        exit_state: Rc<RefCell<Result<(), Box<dyn Error>>>>,
    ) -> Self {
        Self { event_loop_proxy, exit_state, state: None }
    }
}

impl ApplicationHandler for App {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }

        let (window, render_context) = match create_window_with_render_context(event_loop) {
            Ok(ok) => ok,
            Err(e) => {
                *self.exit_state.borrow_mut() = Err(e);
                event_loop.exit();
                return;
            },
        };
        let render_context = Arc::new(Mutex::new(render_context));

        let (_render_threads, render_thread_senders) =
            spawn_render_threads(render_context, self.event_loop_proxy.clone());

        let state = AppState {
            _window: window,
            render_thread_senders,
            render_thread_index: 0,
            thread_switch_in_progress: false,
        };
        state.send_event_to_current_render_thread(RenderThreadEvent::MakeCurrent);
        assert!(self.state.replace(state).is_none());
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        _window_id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::SurfaceResized(size) if size.width != 0 && size.height != 0 => {
                self.state.as_ref().unwrap().send_event_to_current_render_thread(
                    RenderThreadEvent::Resize(PhysicalSize {
                        width: NonZeroU32::new(size.width).unwrap(),
                        height: NonZeroU32::new(size.height).unwrap(),
                    }),
                );
            },
            WindowEvent::RedrawRequested => {
                self.state
                    .as_ref()
                    .unwrap()
                    .send_event_to_current_render_thread(RenderThreadEvent::Draw);
            },
            WindowEvent::PointerButton { state: ElementState::Pressed, .. } => {
                self.state.as_mut().unwrap().start_render_thread_switch();
            },
            _ => (),
        }
    }

    fn proxy_wake_up(&mut self, _event_loop: &dyn ActiveEventLoop) {
        // The only reason for render threads to wake up the event loop is to
        // signal that the context is no longer current on them.
        if let Some(state) = self.state.as_mut() {
            if state.thread_switch_in_progress {
                state.complete_render_thread_switch();
            }
        }
    }
}

struct AppState {
    render_thread_senders: Vec<Sender<RenderThreadEvent>>,
    render_thread_index: usize,
    thread_switch_in_progress: bool,
    _window: Box<dyn Window>,
}

impl AppState {
    fn send_event_to_current_render_thread(&self, event: RenderThreadEvent) {
        if self.thread_switch_in_progress {
            return;
        }

        if let Some(tx) = self.render_thread_senders.get(self.render_thread_index) {
            tx.send(event).expect("sending event to current render thread failed");
        }
    }

    fn start_render_thread_switch(&mut self) {
        self.send_event_to_current_render_thread(RenderThreadEvent::MakeNotCurrent);

        self.thread_switch_in_progress = true;
    }

    fn complete_render_thread_switch(&mut self) {
        self.thread_switch_in_progress = false;

        self.render_thread_index += 1;
        if self.render_thread_index == self.render_thread_senders.len() {
            self.render_thread_index = 0;
        }

        self.send_event_to_current_render_thread(RenderThreadEvent::MakeCurrent);
        self.send_event_to_current_render_thread(RenderThreadEvent::Draw);
    }
}

/// A rendering context that can be shared between tasks.
struct RenderContext {
    context: PossiblyCurrentContext,
    surface: Surface<WindowSurface>,
    renderer: Renderer,
}

unsafe impl Send for RenderContext {}

impl RenderContext {
    fn new(
        context: PossiblyCurrentContext,
        surface: Surface<WindowSurface>,
        renderer: Renderer,
    ) -> Self {
        Self { context, surface, renderer }
    }

    fn make_current(&mut self) -> Result<(), impl Error> {
        self.context.make_current(&self.surface)
    }

    fn make_not_current(&mut self) -> Result<(), impl Error> {
        self.context.make_not_current_in_place()
    }

    fn swap_buffers(&mut self) -> Result<(), impl Error> {
        self.surface.swap_buffers(&self.context)
    }

    fn draw_with_clear_color(&self, red: GLfloat, green: GLfloat, blue: GLfloat, alpha: GLfloat) {
        self.renderer.draw_with_clear_color(red, green, blue, alpha)
    }

    fn resize(&mut self, size: PhysicalSize<NonZeroU32>) {
        self.surface.resize(&self.context, size.width, size.height);
        self.renderer.resize(size.width.get() as i32, size.height.get() as i32);
    }
}

fn create_window_with_render_context(
    event_loop: &dyn ActiveEventLoop,
) -> Result<(Box<dyn Window>, RenderContext), Box<dyn Error>> {
    let window_attributes = WindowAttributes::default().with_transparent(true);

    let template = ConfigTemplateBuilder::new().with_alpha_size(8);

    let display_builder = DisplayBuilder::new().with_window_attributes(Some(window_attributes));

    let (mut window, gl_config) = display_builder.build(event_loop, template, gl_config_picker)?;

    println!("Picked a config with {} samples", gl_config.num_samples());

    let raw_window_handle = window
        .as_ref()
        .and_then(|window| window.window_handle().map(|handle| handle.as_raw()).ok());

    let window = window.take().unwrap();

    let gl_display = gl_config.display();

    let context_attributes = ContextAttributesBuilder::new().build(raw_window_handle);

    let not_current_gl_context = unsafe {
        gl_display
            .create_context(&gl_config, &context_attributes)
            .expect("failed to create context")
    };

    let attrs = window
        .build_surface_attributes(<_>::default())
        .expect("Failed to build surface attributes");
    let gl_surface =
        unsafe { gl_config.display().create_window_surface(&gl_config, &attrs).unwrap() };

    // Make it current.
    let gl_context = not_current_gl_context.make_current(&gl_surface).unwrap();

    // The context needs to be current for the Renderer to set up shaders and
    // buffers. It also performs function loading, which needs a current context
    // on WGL.
    let renderer = Renderer::new(&gl_display);

    let gl_context = gl_context.make_not_current().unwrap().treat_as_possibly_current();

    Ok((window, RenderContext::new(gl_context, gl_surface, renderer)))
}

fn spawn_render_threads(
    render_context: Arc<Mutex<RenderContext>>,
    event_loop_proxy: EventLoopProxy,
) -> (Vec<RenderThread>, Vec<Sender<RenderThreadEvent>>) {
    let mut senders = Vec::new();
    let mut render_threads = Vec::new();

    for id in 0..3 {
        let render_thread = RenderThread::new(id, render_context.clone());
        let tx = render_thread.spawn(event_loop_proxy.clone());

        render_threads.push(render_thread);
        senders.push(tx);
    }

    (render_threads, senders)
}

#[derive(Debug, Clone, Copy, Default)]
struct Color {
    r: GLfloat,
    g: GLfloat,
    b: GLfloat,
    a: GLfloat,
}

impl Color {
    fn new(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat) -> Self {
        Self { r, g, b, a }
    }

    fn new_from_index(color_index: i32) -> Self {
        match color_index {
            0 => Color::new(1.0, 0.0, 0.0, 0.9),
            1 => Color::new(0.0, 1.0, 0.0, 0.9),
            2 => Color::new(0.0, 0.0, 1.0, 0.9),
            _ => Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RenderThreadEvent {
    Draw,
    MakeCurrent,
    MakeNotCurrent,
    Resize(PhysicalSize<NonZeroU32>),
}

struct RenderThread {
    id: i32,
    color: Color,
    render_context: Arc<Mutex<RenderContext>>,
}

impl RenderThread {
    fn new(id: i32, render_context: Arc<Mutex<RenderContext>>) -> Self {
        let color = Color::new_from_index(id);
        Self { id, color, render_context }
    }

    fn spawn(&self, event_loop_proxy: EventLoopProxy) -> Sender<RenderThreadEvent> {
        let (tx, rx) = mpsc::channel();

        let (id, color, render_context) = (self.id, self.color, self.render_context.clone());

        thread::spawn(move || {
            for event in rx {
                let mut render_context_guard = render_context.lock().unwrap();

                match event {
                    RenderThreadEvent::Draw => {
                        println!("thread {id}: drawing");
                        render_context_guard
                            .draw_with_clear_color(color.r, color.g, color.b, color.a);
                        render_context_guard.swap_buffers().expect("swap buffers failed");
                    },
                    RenderThreadEvent::MakeCurrent => {
                        println!("thread {id}: make current");
                        render_context_guard.make_current().expect("make current failed");
                    },
                    RenderThreadEvent::MakeNotCurrent => {
                        println!("thread {id}: make not current");
                        render_context_guard.make_not_current().expect("make not current failed");
                        // Notify the event loop that the context is not current
                        // anymore.
                        event_loop_proxy.wake_up();
                    },
                    RenderThreadEvent::Resize(size) => {
                        render_context_guard.resize(size);
                    },
                }
            }
        });

        tx
    }
}
