//! Native OS windowing (`winit` + `softbuffer`) with headless display detection.

use std::{num::NonZeroU32, rc::Rc, time::{Duration, Instant}};

use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowAttributes, WindowId},
};

/// Returns `true` if a graphical display server (X11/Wayland) or native desktop session is available.
pub fn has_display() -> bool {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        true
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }
}

/// Host callbacks invoked by the native window loop.
pub trait WindowHost {
    fn render_rgba(&mut self, width: u32, height: u32) -> Vec<u8>;
    fn on_click(&mut self, x: f32, y: f32);
    fn on_resize(&mut self, width: u32, height: u32);
    fn on_tick(&mut self);
    fn is_dirty(&self) -> bool {
        true
    }
    fn on_key(&mut self, _text: &str) {}
}

struct App<H: WindowHost> {
    title: String,
    width: u32,
    height: u32,
    cursor_pos: (f32, f32),
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    host: H,
}

impl<H: WindowHost> ApplicationHandler for App<H> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(self.width, self.height));
        if let Ok(win) = event_loop.create_window(attrs) {
            let win_rc = Rc::new(win);
            if let Ok(ctx) = softbuffer::Context::new(win_rc.clone())
                && let Ok(surf) = softbuffer::Surface::new(&ctx, win_rc.clone())
            {
                self.surface = Some(surf);
            }
            win_rc.request_redraw();
            self.window = Some(win_rc);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.width = size.width.max(1);
                self.height = size.height.max(1);
                self.host.on_resize(self.width, self.height);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_pos = (position.x as f32, position.y as f32);
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                self.host.on_click(self.cursor_pos.0, self.cursor_pos.1);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed
                    && let Some(txt) = event.text.as_deref()
                    && !txt.is_empty()
                {
                    self.host.on_key(txt);
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.host.on_tick();
                let rgba = self.host.render_rgba(self.width, self.height);
                if let Some(surf) = &mut self.surface
                    && let (Some(w), Some(h)) =
                        (NonZeroU32::new(self.width), NonZeroU32::new(self.height))
                    && surf.resize(w, h).is_ok()
                    && let Ok(mut buf) = surf.buffer_mut()
                {
                    for (px, dst) in rgba.as_chunks::<4>().0.iter().zip(buf.iter_mut()) {
                        *dst = (u32::from(px[0]) << 16)
                            | (u32::from(px[1]) << 8)
                            | u32::from(px[2]);
                    }
                    let _ = buf.present();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.host.on_tick();
        if self.host.is_dirty()
            && let Some(w) = &self.window
        {
            w.request_redraw();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(250),
        ));
    }
}

/// Open a native OS window and run the `winit` event loop until closed.
pub fn run_window_loop<H: WindowHost>(
    title: impl Into<String>,
    width: u32,
    height: u32,
    host: H,
) -> Result<(), String> {
    let event_loop = EventLoop::new().map_err(|e| format!("EventLoop init failed: {e}"))?;
    let mut app = App {
        title: title.into(),
        width,
        height,
        cursor_pos: (0.0, 0.0),
        window: None,
        surface: None,
        host,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("window loop error: {e}"))
}
