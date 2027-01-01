//! `zwlr_layer_shell_v1` Wayland client powered by `smithay-client-toolkit` 0.20
//! and `calloop` with dirty-checked rendering (0% idle CPU) and tight `wl_region`
//! input masks.

use crate::client::{decide_approval, kill_sandbox, poll_snapshot, IslandSnapshot};
use crate::render::{render_island, write_argb8888, LoadedFonts};
use crate::state::{
    HitAction, IslandLayout, IslandMode, IslandState, SURFACE_HEIGHT, SURFACE_WIDTH,
};
use anyhow::{Context, Result};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopSignal};
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm, registry_handlers,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

static TOGGLE_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigusr1(_sig: libc::c_int) {
    TOGGLE_REQUESTED.store(true, Ordering::Relaxed);
}

/// Runtime options passed from the CLI.
pub struct RunOptions {
    pub socket_path: PathBuf,
    pub poll_interval: Duration,
    pub margin_top: i32,
    pub exclusive_zone: i32,
    pub theme_override: Option<bool>,
    pub reduced_motion: bool,
}

/// Run the top-center `zwlr_layer_shell_v1` Dynamic Island event loop.
pub fn run_wayland_island(opts: RunOptions) -> Result<()> {
    unsafe {
        libc::signal(
            libc::SIGUSR1,
            handle_sigusr1 as *const () as libc::sighandler_t,
        );
    }

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("failed to start async polling runtime")?,
    );

    let initial_snapshot = rt.block_on(poll_snapshot(&opts.socket_path, opts.theme_override));

    let conn = Connection::connect_to_env()
        .context("failed to connect to Wayland display (is WAYLAND_DISPLAY set?)")?;
    let (globals, event_queue) = registry_queue_init(&conn).context("registry init failed")?;
    let qh = event_queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).context("wl_compositor unavailable on display")?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .context("zwlr_layer_shell_v1 unavailable on this compositor")?;
    let shm = Shm::bind(&globals, &qh).context("wl_shm unavailable on display")?;

    let surface = compositor.create_surface(&qh);
    let layer =
        layer_shell.create_layer_surface(&qh, surface, Layer::Top, Some("chinstrap-island"), None);
    layer.set_anchor(Anchor::TOP);
    layer.set_margin(opts.margin_top, 0, 0, 0);
    layer.set_exclusive_zone(opts.exclusive_zone);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_size(SURFACE_WIDTH, SURFACE_HEIGHT);
    layer.commit();

    let pool = SlotPool::new((SURFACE_WIDTH * SURFACE_HEIGHT * 4) as usize, &shm)
        .context("failed to allocate wl_shm pool")?;

    let mut event_loop: EventLoop<IslandApp> =
        EventLoop::try_new().context("failed to initialize calloop")?;
    let loop_signal = event_loop.get_signal();

    let mut app = IslandApp {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        compositor,
        shm,
        pool,
        layer,
        keyboard: None,
        pointer: None,
        fonts: LoadedFonts::load_system(),
        state: IslandState::new(initial_snapshot, opts.reduced_motion),
        last_layout: None,
        dirty: true,
        configured: false,
        socket_path: opts.socket_path,
        theme_override: opts.theme_override,
        rt: Arc::clone(&rt),
        loop_signal,
        last_pointer_pos: (0.0, 0.0),
    };

    WaylandSource::new(conn, event_queue)
        .insert(event_loop.handle())
        .map_err(|e| anyhow::anyhow!("failed to register Wayland source: {e}"))?;

    let poll_every = opts.poll_interval;
    event_loop
        .handle()
        .insert_source(Timer::from_duration(poll_every), move |_, _, app| {
            let snap = app
                .rt
                .block_on(poll_snapshot(&app.socket_path, app.theme_override));
            if app.state.apply_snapshot(snap, Instant::now()) {
                app.dirty = true;
            }
            app.sync_layer_interactivity();
            TimeoutAction::ToDuration(poll_every)
        })
        .map_err(|e| anyhow::anyhow!("failed to register poll timer: {e}"))?;

    // Check SIGUSR1 toggle & smooth 60Hz morph steps (only commits when dirty/animating).
    let frame_step = Duration::from_millis(16);
    event_loop
        .handle()
        .insert_source(Timer::from_duration(frame_step), move |_, _, app| {
            if TOGGLE_REQUESTED.swap(false, Ordering::Relaxed) {
                app.state.toggle_expand(Instant::now());
                app.sync_layer_interactivity();
                app.dirty = true;
            }
            if app.state.tick_animation(Instant::now()) {
                app.dirty = true;
            }
            if app.configured && app.dirty {
                app.draw();
            }
            TimeoutAction::ToDuration(frame_step)
        })
        .map_err(|e| anyhow::anyhow!("failed to register animation timer: {e}"))?;

    event_loop.run(None, &mut app, |_| {})?;
    Ok(())
}

struct IslandApp {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    fonts: LoadedFonts,
    state: IslandState,
    last_layout: Option<IslandLayout>,
    dirty: bool,
    configured: bool,
    socket_path: PathBuf,
    theme_override: Option<bool>,
    rt: Arc<tokio::runtime::Runtime>,
    loop_signal: LoopSignal,
    last_pointer_pos: (f32, f32),
}

impl IslandApp {
    fn sync_layer_interactivity(&self) {
        if self.state.mode == IslandMode::Expanded {
            self.layer.set_layer(Layer::Overlay);
            self.layer
                .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        } else {
            self.layer.set_layer(Layer::Top);
            self.layer
                .set_keyboard_interactivity(KeyboardInteractivity::None);
        }
    }

    fn draw(&mut self) {
        let (pixmap, layout) = render_island(&self.state, &self.fonts);
        let stride = (SURFACE_WIDTH * 4) as i32;
        let Ok((buffer, canvas)) = self.pool.create_buffer(
            SURFACE_WIDTH as i32,
            SURFACE_HEIGHT as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        write_argb8888(&pixmap, canvas);

        // Constrain Wayland input region strictly to the rendered pill/popover bounds
        // so transparent margins never steal clicks from underlying windows.
        if let Ok(region) = Region::new(&self.compositor) {
            region.add(
                layout.card.x.floor() as i32,
                layout.card.y.floor() as i32,
                layout.card.w.ceil() as i32,
                layout.card.h.ceil() as i32,
            );
            self.layer
                .wl_surface()
                .set_input_region(Some(region.wl_region()));
        }

        self.layer
            .wl_surface()
            .damage_buffer(0, 0, SURFACE_WIDTH as i32, SURFACE_HEIGHT as i32);
        let _ = buffer.attach_to(self.layer.wl_surface());
        self.layer.commit();

        self.last_layout = Some(layout);
        self.dirty = false;
    }

    fn activate_action(&mut self, action: HitAction) {
        let now = Instant::now();
        match action {
            HitAction::ToggleExpand => {
                self.state.toggle_expand(now);
                self.sync_layer_interactivity();
                self.dirty = true;
            }
            HitAction::ClosePopover => {
                self.state.set_mode(IslandMode::Collapsed, now);
                self.sync_layer_interactivity();
                self.dirty = true;
            }
            HitAction::ApproveProposal(id) => {
                let _ = self
                    .rt
                    .block_on(decide_approval(&self.socket_path, &id, true));
                self.refresh_now();
            }
            HitAction::DenyProposal(id) => {
                let _ = self
                    .rt
                    .block_on(decide_approval(&self.socket_path, &id, false));
                self.refresh_now();
            }
            HitAction::KillSandbox(id) => {
                let _ = self.rt.block_on(kill_sandbox(&self.socket_path, &id));
                self.refresh_now();
            }
        }
    }

    fn refresh_now(&mut self) {
        let snap: IslandSnapshot = self
            .rt
            .block_on(poll_snapshot(&self.socket_path, self.theme_override));
        self.state.apply_snapshot(snap, Instant::now());
        if self.state.approvals_empty() && self.state.mode == IslandMode::Expanded {
            self.state.set_mode(IslandMode::Collapsed, Instant::now());
        }
        self.sync_layer_interactivity();
        self.dirty = true;
    }
}

trait ApprovalsHelper {
    fn approvals_empty(&self) -> bool;
}
impl ApprovalsHelper for IslandState {
    fn approvals_empty(&self) -> bool {
        self.snapshot.approvals.is_empty()
    }
}

impl CompositorHandler for IslandApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for IslandApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for IslandApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.loop_signal.stop();
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        self.configured = true;
        self.dirty = true;
        self.draw();
    }
}

impl SeatHandler for IslandApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for IslandApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        match event.keysym {
            Keysym::Escape => {
                self.state.set_mode(IslandMode::Collapsed, Instant::now());
                self.sync_layer_interactivity();
                self.dirty = true;
            }
            Keysym::Tab => {
                self.state.cycle_focus(true);
                self.dirty = true;
            }
            Keysym::ISO_Left_Tab => {
                self.state.cycle_focus(false);
                self.dirty = true;
            }
            Keysym::Return | Keysym::space => {
                if let Some(action) = self.state.focused_action() {
                    self.activate_action(action);
                }
            }
            _ => {}
        }
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
    }
}

impl PointerHandler for IslandApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let (px, py) = (event.position.0 as f32, event.position.1 as f32);
            self.last_pointer_pos = (px, py);
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    self.state.set_pointer_inside(true, Instant::now());
                    self.dirty = true;
                }
                PointerEventKind::Leave { .. } => {
                    self.state.set_pointer_inside(false, Instant::now());
                    self.dirty = true;
                }
                PointerEventKind::Motion { .. } => {
                    let hovered = self
                        .last_layout
                        .as_ref()
                        .and_then(|l| l.hit_boxes.iter().find(|hb| hb.rect.contains(px, py)))
                        .map(|hb| hb.action.clone());
                    if self.state.hovered_action != hovered {
                        self.state.hovered_action = hovered;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button: 272, .. } => {
                    let hit = self
                        .last_layout
                        .as_ref()
                        .and_then(|l| l.hit_boxes.iter().find(|hb| hb.rect.contains(px, py)))
                        .map(|hb| hb.action.clone());
                    if let Some(action) = hit {
                        self.activate_action(action);
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for IslandApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for IslandApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(IslandApp);
delegate_output!(IslandApp);
delegate_shm!(IslandApp);
delegate_seat!(IslandApp);
delegate_keyboard!(IslandApp);
delegate_pointer!(IslandApp);
delegate_layer!(IslandApp);
delegate_registry!(IslandApp);
