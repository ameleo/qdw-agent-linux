// SPDX-License-Identifier: GPL-3.0-only

//! The Wayland side of the session agent, on its own thread:
//!
//! * the clipboard through a data control protocol (`ext-data-control-v1`,
//!   or `wlr-data-control-unstable-v1`), which KWin and the wlroots
//!   compositors offer to clients without a window. Mutter has neither: on
//!   GNOME the clipboard goes through the Shell extension
//!   ([`super::gnome`]).
//!
//! * the border around the screens while someone else sees or controls the
//!   session ([`super::consent`]): overlay surfaces of the layer shell
//!   (`wlr-layer-shell-unstable-v1`), which KWin and the wlroots compositors
//!   offer. Mutter has none: on GNOME the Shell extension draws it.
//!
//! The selection we set carries [`MARKER`], so that the agent does not take
//! its own selection for a guest copy.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc;

use rustix::event::{PollFd, PollFlags, poll};
use tokio::sync::{mpsc as tmpsc, oneshot};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_region, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

/// Offered with every selection the agent sets.
pub const MARKER: &str = "application/x-ameleo-display-agent";
/// Largest guest clipboard read.
const MAX_READ: usize = 256 * 1024 * 1024;
/// The width of the border around the screens, in logical pixels.
const BORDER: u32 = 3;

/// What the Wayland thread reports.
pub enum Event {
    /// A guest app copied: the MIME types it offers; `None`: the clipboard
    /// was emptied.
    Selection(Option<Vec<String>>),
    /// A guest app pastes our selection: write `mime` to `fd`.
    Send { mime: String, fd: OwnedFd },
}

enum Cmd {
    /// Set our selection with these types (the marker is added), or drop
    /// it if we own the clipboard.
    Offer(Option<Vec<String>>),
    /// Read the current selection as `mime`.
    Read {
        mime: String,
        reply: oneshot::Sender<Result<Vec<u8>, String>>,
    },
    /// The border around the screens, in this color (`0xAARRGGBB`), or none.
    Border(Option<u32>),
}

#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Cmd>,
    wake: std::sync::Arc<OwnedFd>,
    /// A data control protocol is there: the clipboard works.
    pub clipboard: bool,
    /// The layer shell is there: the border can be drawn.
    pub layer_shell: bool,
}

impl Handle {
    fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            let _ = rustix::io::write(self.wake.as_fd(), &[1]);
        }
    }

    pub fn offer(&self, mimes: Option<Vec<String>>) {
        self.send(Cmd::Offer(mimes));
    }

    pub fn border(&self, color: Option<u32>) {
        self.send(Cmd::Border(color));
    }

    pub async fn read(&self, mime: &str) -> Result<Vec<u8>, String> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Read {
            mime: mime.to_string(),
            reply,
        });
        rx.await.map_err(|_| "Wayland thread gone".to_string())?
    }
}

/// Connects to the compositor and starts the thread.
pub fn spawn(events: tmpsc::UnboundedSender<Event>) -> anyhow::Result<Handle> {
    let conn = Connection::connect_to_env()?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut state = State {
        events: Some(events),
        ..State::default()
    };
    // Globals, then the objects bound on them, then their first events.
    queue.roundtrip(&mut state)?;
    state.setup(&qh);
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    let clipboard = state.device.is_some();
    let layer_shell =
        state.layer_shell.is_some() && state.compositor.is_some() && state.shm.is_some();
    match &state.device {
        Some(Device::Ext(_)) => tracing::info!("clipboard: ext-data-control-v1"),
        Some(Device::Wlr(_)) => tracing::info!("clipboard: wlr-data-control-unstable-v1"),
        None => tracing::info!("the compositor has no data control protocol"),
    }

    let (tx, rx) = mpsc::channel();
    let (wake_rx, wake_tx) = rustix::pipe::pipe_with(
        rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
    )?;
    std::thread::Builder::new()
        .name("wayland".into())
        .spawn(move || {
            if let Err(e) = run(conn, queue, state, rx, wake_rx) {
                tracing::error!("Wayland connection lost: {e}");
                // The compositor is gone, so is the session.
                std::process::exit(1);
            }
        })?;
    Ok(Handle {
        tx,
        wake: std::sync::Arc::new(wake_tx),
        clipboard,
        layer_shell,
    })
}

fn run(
    conn: Connection,
    mut queue: EventQueue<State>,
    mut state: State,
    rx: mpsc::Receiver<Cmd>,
    wake: OwnedFd,
) -> anyhow::Result<()> {
    let qh = queue.handle();
    loop {
        queue.dispatch_pending(&mut state)?;
        for cmd in rx.try_iter() {
            state.command(cmd, &qh);
        }
        conn.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue; // events already queued
        };
        let (wl_ready, wake_ready) = {
            let wl_fd = guard.connection_fd();
            let mut fds = [
                PollFd::new(&wl_fd, PollFlags::IN),
                PollFd::new(&wake, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
            (!fds[0].revents().is_empty(), !fds[1].revents().is_empty())
        };
        if wl_ready {
            guard.read()?;
        } else {
            drop(guard);
        }
        if wake_ready {
            let mut buf = [0u8; 64];
            while matches!(rustix::io::read(&wake, &mut buf), Ok(n) if n > 0) {}
        }
    }
}

/// A monitor, for the border.
struct Output {
    wl: wl_output::WlOutput,
    global: u32,
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Done = event {
            state.outputs_changed(qh);
        }
    }
}

// The two data control protocols are the same protocol under two names.
macro_rules! data_control {
    ($module:ident, $variant:ident, $base:path,
     $manager:ident :: $Manager:ident, $device:ident :: $Device:ident,
     $source:ident :: $Source:ident, $offer:ident :: $Offer:ident) => {
        mod $module {
            pub use $base::{$device, $manager, $offer, $source};
        }

        impl Dispatch<$module::$manager::$Manager, ()> for State {
            fn event(
                _: &mut Self,
                _: &$module::$manager::$Manager,
                _: <$module::$manager::$Manager as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<$module::$device::$Device, ()> for State {
            fn event(
                state: &mut Self,
                _: &$module::$device::$Device,
                event: $module::$device::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                use $module::$device::Event as E;
                match event {
                    E::DataOffer { id } => {
                        state.offers.insert(id.id(), (Offer::$variant(id), Vec::new()));
                    }
                    E::Selection { id } => state.selection(id.map(|o| o.id())),
                    // The primary selection is not shared with the host.
                    E::PrimarySelection { id: Some(o) } => {
                        if let Some((offer, _)) = state.offers.remove(&o.id()) {
                            offer.destroy();
                        }
                    }
                    E::Finished => {
                        tracing::warn!("the data control device went away");
                        state.device = None;
                    }
                    _ => {}
                }
            }

            wayland_client::event_created_child!(State, $module::$device::$Device, [
                $module::$device::EVT_DATA_OFFER_OPCODE => ($module::$offer::$Offer, ()),
            ]);
        }

        impl Dispatch<$module::$offer::$Offer, ()> for State {
            fn event(
                state: &mut Self,
                offer: &$module::$offer::$Offer,
                event: $module::$offer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let $module::$offer::Event::Offer { mime_type } = event {
                    if let Some((_, mimes)) = state.offers.get_mut(&offer.id()) {
                        mimes.push(mime_type);
                    }
                }
            }
        }

        impl Dispatch<$module::$source::$Source, ()> for State {
            fn event(
                state: &mut Self,
                source: &$module::$source::$Source,
                event: $module::$source::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                use $module::$source::Event as E;
                match event {
                    E::Send { mime_type, fd } => {
                        state.send(Event::Send {
                            mime: mime_type,
                            fd,
                        });
                    }
                    E::Cancelled => {
                        source.destroy();
                        if state.source.as_ref().is_some_and(|s| s.id() == source.id()) {
                            state.source = None;
                        }
                    }
                    _ => {}
                }
            }
        }
    };
}

data_control!(
    ext,
    Ext,
    wayland_protocols::ext::data_control::v1::client,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_source_v1::ExtDataControlSourceV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1
);
data_control!(
    wlr,
    Wlr,
    wayland_protocols_wlr::data_control::v1::client,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1
);

enum Manager {
    Ext(ext::ext_data_control_manager_v1::ExtDataControlManagerV1),
    Wlr(wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1),
}

enum Device {
    Ext(ext::ext_data_control_device_v1::ExtDataControlDeviceV1),
    Wlr(wlr::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1),
}

enum Source {
    Ext(ext::ext_data_control_source_v1::ExtDataControlSourceV1),
    Wlr(wlr::zwlr_data_control_source_v1::ZwlrDataControlSourceV1),
}

enum Offer {
    Ext(ext::ext_data_control_offer_v1::ExtDataControlOfferV1),
    Wlr(wlr::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1),
}

impl Source {
    fn id(&self) -> ObjectId {
        match self {
            Source::Ext(s) => s.id(),
            Source::Wlr(s) => s.id(),
        }
    }
    fn offer(&self, mime: String) {
        match self {
            Source::Ext(s) => s.offer(mime),
            Source::Wlr(s) => s.offer(mime),
        }
    }
    fn destroy(&self) {
        match self {
            Source::Ext(s) => s.destroy(),
            Source::Wlr(s) => s.destroy(),
        }
    }
}

impl Offer {
    fn receive(&self, mime: String, fd: std::os::fd::BorrowedFd<'_>) {
        match self {
            Offer::Ext(o) => o.receive(mime, fd),
            Offer::Wlr(o) => o.receive(mime, fd),
        }
    }
    fn destroy(&self) {
        match self {
            Offer::Ext(o) => o.destroy(),
            Offer::Wlr(o) => o.destroy(),
        }
    }
}

#[derive(Default)]
struct State {
    events: Option<tmpsc::UnboundedSender<Event>>,
    seat: Option<wl_seat::WlSeat>,
    manager: Option<Manager>,
    device: Option<Device>,
    outputs: Vec<Output>,
    /// Offers announced, not yet the selection.
    offers: HashMap<ObjectId, (Offer, Vec<String>)>,
    /// The current selection, when another client owns it.
    selection: Option<(Offer, Vec<String>)>,
    /// Our selection.
    source: Option<Source>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    /// The border color, while it is shown.
    border: Option<u32>,
    /// Its edges, by id.
    edges: HashMap<u32, Edge>,
    next_edge: u32,
}

#[derive(Clone, Copy)]
enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

/// One edge of the border, on one output.
struct Edge {
    surface: wl_surface::WlSurface,
    layer: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    buffer: Option<wl_buffer::WlBuffer>,
}

impl Edge {
    fn destroy(self) {
        self.layer.destroy();
        self.surface.destroy();
        if let Some(b) = self.buffer {
            b.destroy();
        }
    }
}

/// A buffer of `width` x `height` pixels of `color`.
fn solid_buffer(
    shm: &wl_shm::WlShm,
    width: u32,
    height: u32,
    color: u32,
    qh: &QueueHandle<State>,
) -> std::io::Result<wl_buffer::WlBuffer> {
    use std::io::Write;
    let size = width as usize * height as usize * 4;
    let fd = rustix::fs::memfd_create("ameleo-border", rustix::fs::MemfdFlags::CLOEXEC)?;
    let mut file = std::fs::File::from(fd);
    let pixel = color.to_le_bytes(); // ARGB8888 is little endian
    let row: Vec<u8> = pixel.repeat(width as usize);
    let mut data = Vec::with_capacity(size);
    for _ in 0..height {
        data.extend_from_slice(&row);
    }
    file.write_all(&data)?;
    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        width as i32 * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    pool.destroy();
    Ok(buffer)
}

impl State {
    fn send(&self, event: Event) {
        if let Some(tx) = &self.events {
            let _ = tx.send(event);
        }
    }

    fn setup(&mut self, qh: &QueueHandle<Self>) {
        if let (Some(manager), Some(seat)) = (&self.manager, &self.seat) {
            self.device = Some(match manager {
                Manager::Ext(m) => Device::Ext(m.get_data_device(seat, qh, ())),
                Manager::Wlr(m) => Device::Wlr(m.get_data_device(seat, qh, ())),
            });
        }
    }

    /// The outputs changed: the border goes around the new ones too.
    fn outputs_changed(&mut self, qh: &QueueHandle<Self>) {
        if self.border.is_some() {
            self.draw_border(qh);
        }
    }

    /// Draws the border around every output again, or removes it.
    fn draw_border(&mut self, qh: &QueueHandle<Self>) {
        for (_, edge) in self.edges.drain() {
            edge.destroy();
        }
        let (Some(color), Some(compositor), Some(shell)) =
            (self.border, &self.compositor, &self.layer_shell)
        else {
            return;
        };
        use zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity};
        for output in self.outputs.iter().map(|o| &o.wl) {
            for side in [Side::Top, Side::Bottom, Side::Left, Side::Right] {
                let surface = compositor.create_surface(qh, ());
                // Clicks go through to what is under it.
                let region = compositor.create_region(qh, ());
                surface.set_input_region(Some(&region));
                region.destroy();
                let id = self.next_edge;
                self.next_edge = self.next_edge.wrapping_add(1);
                let layer = shell.get_layer_surface(
                    &surface,
                    Some(output),
                    zwlr_layer_shell_v1::Layer::Overlay,
                    "ameleo-consent-border".into(),
                    qh,
                    (id, color),
                );
                let (anchor, size) = match side {
                    Side::Top => (Anchor::Top | Anchor::Left | Anchor::Right, (0, BORDER)),
                    Side::Bottom => (Anchor::Bottom | Anchor::Left | Anchor::Right, (0, BORDER)),
                    Side::Left => (Anchor::Left | Anchor::Top | Anchor::Bottom, (BORDER, 0)),
                    Side::Right => (Anchor::Right | Anchor::Top | Anchor::Bottom, (BORDER, 0)),
                };
                layer.set_anchor(anchor);
                layer.set_size(size.0, size.1);
                // Over the panels, to the very edge of the screen.
                layer.set_exclusive_zone(-1);
                layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                surface.commit();
                self.edges.insert(
                    id,
                    Edge {
                        surface,
                        layer,
                        buffer: None,
                    },
                );
            }
        }
    }

    fn selection(&mut self, id: Option<ObjectId>) {
        if let Some((old, _)) = self.selection.take() {
            old.destroy();
        }
        let Some(id) = id else {
            self.send(Event::Selection(None));
            return;
        };
        let Some((offer, mimes)) = self.offers.remove(&id) else {
            return;
        };
        // Offers that never became the selection are dead now.
        for (_, (o, _)) in self.offers.drain() {
            o.destroy();
        }
        if mimes.iter().any(|m| m == MARKER) {
            offer.destroy(); // our own selection
            return;
        }
        self.send(Event::Selection(Some(mimes.clone())));
        self.selection = Some((offer, mimes));
    }

    fn command(&mut self, cmd: Cmd, qh: &QueueHandle<Self>) {
        match cmd {
            Cmd::Offer(Some(mimes)) => {
                let (Some(manager), Some(device)) = (&self.manager, &self.device) else {
                    return;
                };
                let source = match manager {
                    Manager::Ext(m) => Source::Ext(m.create_data_source(qh, ())),
                    Manager::Wlr(m) => Source::Wlr(m.create_data_source(qh, ())),
                };
                for m in mimes {
                    source.offer(m);
                }
                source.offer(MARKER.into());
                match (device, &source) {
                    (Device::Ext(d), Source::Ext(s)) => d.set_selection(Some(s)),
                    (Device::Wlr(d), Source::Wlr(s)) => d.set_selection(Some(s)),
                    _ => unreachable!("one protocol at a time"),
                }
                if let Some(old) = self.source.replace(source) {
                    old.destroy();
                }
            }
            Cmd::Offer(None) => {
                // Only when the clipboard is still ours.
                if let Some(source) = self.source.take() {
                    match &self.device {
                        Some(Device::Ext(d)) => d.set_selection(None),
                        Some(Device::Wlr(d)) => d.set_selection(None),
                        None => {}
                    }
                    source.destroy();
                }
            }
            Cmd::Read { mime, reply } => {
                let Some((offer, mimes)) = &self.selection else {
                    let _ = reply.send(Err("the guest clipboard is empty".into()));
                    return;
                };
                if !mimes.contains(&mime) {
                    let _ = reply.send(Err(format!("{mime} is not offered")));
                    return;
                }
                let (read, write) = match rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.send(Err(e.to_string()));
                        return;
                    }
                };
                offer.receive(mime, write.as_fd());
                drop(write); // the owner has its copy, sent at the flush
                std::thread::spawn(move || {
                    let mut data = Vec::new();
                    let res = std::fs::File::from(read)
                        .take(MAX_READ as u64 + 1)
                        .read_to_end(&mut data)
                        .map_err(|e| e.to_string())
                        .and_then(|n| {
                            if n > MAX_READ {
                                Err("guest clipboard data too large".into())
                            } else {
                                Ok(data)
                            }
                        });
                    let _ = reply.send(res);
                });
            }
            Cmd::Border(color) => {
                if color != self.border {
                    self.border = color;
                    self.draw_border(qh);
                }
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    let wl = registry.bind(name, version.min(4), qh, name);
                    state.outputs.push(Output { wl, global: name });
                }
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, 1, qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "ext_data_control_manager_v1" => {
                    state.manager = Some(Manager::Ext(registry.bind(name, 1, qh, ())));
                }
                "zwlr_data_control_manager_v1"
                    if !matches!(state.manager, Some(Manager::Ext(_))) =>
                {
                    state.manager = Some(Manager::Wlr(registry.bind(name, version.min(2), qh, ())));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(i) = state.outputs.iter().position(|o| o.global == name) {
                    state.outputs.remove(i).wl.release();
                    state.outputs_changed(qh);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Objects whose events say nothing the agent needs.
macro_rules! no_events {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(
                _: &mut Self,
                _: &$t,
                _: <$t as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

no_events!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    wl_region::WlRegion,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
);

/// An edge of the border: its id and color.
impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, (u32, u32)> for State {
    fn event(
        state: &mut Self,
        layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        &(id, color): &(u32, u32),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                let (Some(edge), Some(shm)) = (state.edges.get_mut(&id), &state.shm) else {
                    return;
                };
                let (w, h) = (width.max(1), height.max(1));
                match solid_buffer(shm, w, h, color, qh) {
                    Ok(buffer) => {
                        edge.surface.attach(Some(&buffer), 0, 0);
                        edge.surface.damage_buffer(0, 0, w as i32, h as i32);
                        edge.surface.commit();
                        if let Some(old) = edge.buffer.replace(buffer) {
                            old.destroy();
                        }
                    }
                    Err(e) => tracing::warn!("cannot draw the border: {e}"),
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(edge) = state.edges.remove(&id) {
                    edge.destroy();
                }
            }
            _ => {}
        }
    }
}
