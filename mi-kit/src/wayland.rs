//! What winit 0.30 doesn't do on Wayland, done on the window's own Wayland connection with an
//! event queue and thread of our own (the way egui's clipboard works):
//! - files dropped on the window (winit only reports drops on X11; there egui has them in
//!   `RawInput::dropped_files`);
//! - bringing the window to the front (winit's `focus_window` does nothing on Wayland), with
//!   the activation token of the launch that asked for it.

use std::collections::HashSet;
use std::io::{self, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use rustix::event::{PollFd, PollFlags, Timespec};
use wayland_client::backend::{Backend, ObjectId, WaylandError};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

const URI_LIST: &str = "text/uri-list";
/// How long the thread waits at a time before looking at the stop flag.
const TICK: Duration = Duration::from_millis(100);

/// The thread. Must be stopped while the window still exists: it shares winit's Wayland
/// connection, which goes away with the window.
pub struct Wayland {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    activate: Sender<Option<String>>,
}

impl Wayland {
    /// Brings the window to the front, with the activation token of the launch that asked
    /// (`$XDG_ACTIVATION_TOKEN`). Without one, the window asks for a token itself, which the
    /// desktop may only honour by highlighting it in the task bar.
    pub fn activate(&self, token: Option<String>) {
        let _ = self.activate.send(token);
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Starts the thread when the window is on Wayland; dropped files go to `on_drop` (on the
/// thread; the window repaints after). `app` names the app in messages and to the desktop.
pub fn start(
    cc: &eframe::CreationContext,
    app: &'static str,
    on_drop: impl Fn(Vec<PathBuf>) + Send + 'static,
) -> Option<Wayland> {
    let RawDisplayHandle::Wayland(display) = cc.display_handle().ok()?.as_raw() else {
        return None;
    };
    let RawWindowHandle::Wayland(window) = cc.window_handle().ok()?.as_raw() else {
        return None;
    };
    // Safety: the display and the window's surface live as long as the window, and
    // `Wayland::stop` ends the thread before the window goes (`App::on_exit`).
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    let surface =
        unsafe { ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast()) };
    let surface = WlSurface::from_id(&conn, surface.ok()?).ok()?;
    let stop = Arc::new(AtomicBool::new(false));
    let (activate, requests) = channel();
    let mut state = State {
        conn,
        surface,
        activation: None,
        requests,
        stop: Arc::clone(&stop),
        with_files: HashSet::new(),
        entered: None,
        on_drop: Box::new(on_drop),
        app,
        ctx: cc.egui_ctx.clone(),
    };
    let thread = std::thread::spawn(move || {
        if let Err(e) = state.run() {
            eprintln!("{app}: dropping files and coming to the front won't work: {e}");
        }
    });
    Some(Wayland {
        stop,
        thread: Some(thread),
        activate,
    })
}

struct State {
    conn: Connection,
    /// The window's.
    surface: WlSurface,
    /// None when the compositor doesn't have xdg-activation.
    activation: Option<XdgActivationV1>,
    /// From `Wayland::activate`.
    requests: Receiver<Option<String>>,
    stop: Arc<AtomicBool>,
    /// Offers that can be read as a list of files.
    with_files: HashSet<ObjectId>,
    /// What's being dragged over the window.
    entered: Option<WlDataOffer>,
    on_drop: Box<dyn Fn(Vec<PathBuf>) + Send>,
    app: &'static str,
    ctx: egui::Context,
}

impl State {
    fn run(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let (globals, mut queue) = registry_queue_init::<State>(&self.conn)?;
        let qh = queue.handle();
        let manager: WlDataDeviceManager = globals.bind(&qh, 1..=3, ())?;
        let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
        let _device = manager.get_data_device(&seat, &qh, ());
        self.activation = globals.bind(&qh, 1..=1, ()).ok();
        while !self.stop.load(Relaxed) {
            while let Ok(token) = self.requests.try_recv() {
                self.activate(token, &qh);
            }
            queue.dispatch_pending(self)?;
            queue.flush()?;
            let Some(guard) = queue.prepare_read() else {
                continue;
            };
            if readable(guard.connection_fd(), TICK)? {
                match guard.read() {
                    // winit's thread read them first.
                    Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                    result => _ = result?,
                }
            }
        }
        Ok(())
    }

    fn activate(&self, token: Option<String>, qh: &QueueHandle<Self>) {
        let Some(activation) = &self.activation else {
            return;
        };
        match token {
            Some(token) => activation.activate(token, &self.surface),
            // The token comes in `Event::Done`.
            None => {
                let request = activation.get_activation_token(qh, ());
                request.set_surface(&self.surface);
                request.set_app_id(self.app.into());
                request.commit();
            }
        }
    }

    fn dropped(&mut self, offer: WlDataOffer) {
        if self.with_files.remove(&offer.id()) {
            match self.read(&offer) {
                Ok(text) => {
                    let paths = uri_list_paths(&text);
                    if !paths.is_empty() {
                        (self.on_drop)(paths);
                        self.ctx.request_repaint();
                    }
                }
                Err(e) => eprintln!("{}: couldn't read the dropped files: {e}", self.app),
            }
            if offer.version() >= 3 {
                offer.finish();
            }
        }
        offer.destroy();
    }

    /// The offer's list of files, from the program it's dragged from. That program might
    /// never send it, so this gives up after a while (and when the app quits).
    fn read(&self, offer: &WlDataOffer) -> io::Result<String> {
        let (mut reader, writer) = io::pipe()?;
        offer.receive(URI_LIST.into(), writer.as_fd());
        drop(writer);
        self.conn.flush().map_err(io::Error::other)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut bytes = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            if self.stop.load(Relaxed) || Instant::now() > deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if readable(reader.as_fd(), TICK)? {
                match reader.read(&mut chunk)? {
                    0 => break,
                    n => bytes.extend_from_slice(&chunk[..n]),
                }
            }
        }
        String::from_utf8(bytes).map_err(io::Error::other)
    }

    fn forget(&mut self, offer: WlDataOffer) {
        self.with_files.remove(&offer.id());
        offer.destroy();
    }
}

/// Waits up to `timeout` for something to read.
fn readable(fd: BorrowedFd, timeout: Duration) -> io::Result<bool> {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let timeout = Timespec::try_from(timeout).map_err(io::Error::other)?;
    match rustix::event::poll(&mut fds, Some(&timeout)) {
        Ok(n) => Ok(n > 0),
        Err(rustix::io::Errno::INTR) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The local files in a `text/uri-list` (RFC 2483: one URI per line, `#` for comments).
fn uri_list_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(crate::portal::path_from_uri)
        .collect()
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                if state.with_files.contains(&offer.id()) {
                    offer.accept(serial, Some(URI_LIST.into()));
                    if offer.version() >= 3 {
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                } else {
                    offer.accept(serial, None);
                }
                if let Some(old) = state.entered.replace(offer) {
                    state.forget(old);
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(offer) = state.entered.take() {
                    state.forget(offer);
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(offer) = state.entered.take() {
                    state.dropped(offer);
                }
            }
            // The clipboard: egui's own clipboard handles that.
            wl_data_device::Event::Selection { id: Some(offer) } => state.forget(offer),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && mime_type == URI_LIST
        {
            state.with_files.insert(offer.id());
        }
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for State {
    fn event(
        state: &mut Self,
        request: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event
            && let Some(activation) = &state.activation
        {
            activation.activate(token, &state.surface);
            request.destroy();
        }
    }
}

impl Dispatch<XdgActivationV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: <XdgActivationV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_local_files_from_a_uri_list() {
        let list = "# from a file manager\r\nfile:///home/me/a%20b.txt\r\nhttps://x.org/c\r\nfile:///tmp/d\r\n";
        assert_eq!(
            uri_list_paths(list),
            [PathBuf::from("/home/me/a b.txt"), PathBuf::from("/tmp/d")]
        );
    }
}
