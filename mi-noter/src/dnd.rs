//! Files dropped on the window, on Wayland. winit 0.30 only reports drops on X11 (there egui
//! has them in `RawInput::dropped_files`), so this listens on the window's own Wayland
//! connection, with its own event queue and thread: the way egui's clipboard does it.

use std::collections::HashSet;
use std::io::{self, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use rustix::event::{PollFd, PollFlags, Timespec};
use wayland_client::backend::{Backend, ObjectId, WaylandError};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};

use crate::files::Done;

const URI_LIST: &str = "text/uri-list";
/// How long the thread waits at a time before looking at the stop flag.
const TICK: Duration = Duration::from_millis(100);

/// The listening thread. Must be stopped while the window still exists: it shares winit's
/// Wayland connection, which goes away with the window.
pub struct Drops {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drops {
    pub fn stop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Starts listening when the window is on Wayland; dropped files come as `Done::Dropped`.
pub fn listen(cc: &eframe::CreationContext, out: Sender<Done>) -> Option<Drops> {
    let RawDisplayHandle::Wayland(handle) = cc.display_handle().ok()?.as_raw() else {
        return None;
    };
    // Safety: the display lives as long as the window, and `Drops::stop` ends the thread
    // before the window goes (`App::on_exit`).
    let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    let stop = Arc::new(AtomicBool::new(false));
    let mut state = State {
        conn,
        stop: Arc::clone(&stop),
        with_files: HashSet::new(),
        entered: None,
        out,
        ctx: cc.egui_ctx.clone(),
    };
    let thread = std::thread::spawn(move || {
        if let Err(e) = state.run() {
            eprintln!("mi-noter: dropping files on the window won't work: {e}");
        }
    });
    Some(Drops {
        stop,
        thread: Some(thread),
    })
}

struct State {
    conn: Connection,
    stop: Arc<AtomicBool>,
    /// Offers that can be read as a list of files.
    with_files: HashSet<ObjectId>,
    /// What's being dragged over the window.
    entered: Option<WlDataOffer>,
    out: Sender<Done>,
    ctx: egui::Context,
}

impl State {
    fn run(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let (globals, mut queue) = registry_queue_init::<State>(&self.conn)?;
        let qh = queue.handle();
        let manager: WlDataDeviceManager = globals.bind(&qh, 1..=3, ())?;
        let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
        let _device = manager.get_data_device(&seat, &qh, ());
        while !self.stop.load(Relaxed) {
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

    fn dropped(&mut self, offer: WlDataOffer) {
        if self.with_files.remove(&offer.id()) {
            match self.read(&offer) {
                Ok(text) => {
                    let paths = uri_list_paths(&text);
                    if !paths.is_empty() && self.out.send(Done::Dropped(paths)).is_ok() {
                        self.ctx.request_repaint();
                    }
                }
                Err(e) => eprintln!("mi-noter: couldn't read the dropped files: {e}"),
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
