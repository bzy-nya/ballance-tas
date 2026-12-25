//! Metal nextDrawable may block for several refreshes in either display mode.
//! Render the complete window (including egui) into reusable textures.
//! Only the presenter waits for a drawable. Two GPU timelines order writes
//! on Bevy's queue and reads on the presenter's queue.
use super::{
    MetalDrawableTracker, Screenshot,
    frame_rates::DisplayClock,
    trace::{RenderClock, Trace},
};
use bevy::{
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderApp, RenderSystems,
        camera::{ExtractedCamera, extract_cameras},
        render_resource::{Texture, TextureView},
        renderer::{RenderDevice, RenderQueue, render_system},
        view::{
            ViewTarget, cleanup_view_targets_for_resize, prepare_view_attachments,
            window::{ExtractedWindow, ExtractedWindows, create_surfaces, prepare_windows},
        },
    },
    window::{PresentMode, RawHandleWrapper, WindowOccluded},
};
use objc2::{
    MainThreadMarker, msg_send,
    rc::{Allocated, Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject},
};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLDevice,
    MTLDrawable, MTLEvent, MTLSharedEvent, MTLTexture,
};
use objc2_quartz_core::{CAAutoresizingMask, CALayer, CAMetalDrawable, CAMetalLayer};
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::Instant,
};

#[link(name = "MetalPerformanceShaders", kind = "framework")]
unsafe extern "C" {}

pub(super) fn install(app: &mut App) {
    let Some(render) = app.get_sub_app_mut(RenderApp) else {
        return;
    };
    render
        .init_resource::<Presentation>()
        // Avoid feeding empty submissions into an already saturated queue.
        .configure_sets(
            Render,
            RenderSystems::Render.run_if(|state: Res<Presentation>| !state.backpressure),
        )
        .add_systems(ExtractSchedule, configure.after(extract_cameras))
        .add_systems(
            Render,
            (
                detach
                    .in_set(RenderSystems::PrepareViews)
                    .after(cleanup_view_targets_for_resize)
                    .before(create_surfaces),
                attach
                    .in_set(RenderSystems::PrepareViews)
                    .after(prepare_windows)
                    .before(prepare_view_attachments),
                publish.after(render_system).before(RenderSystems::Cleanup),
            ),
        );
}

#[derive(Resource, Default)]
struct Presentation {
    tracker: Option<(Entity, MetalDrawableTracker)>,
    presenter: Option<Presenter>,
    detached: Option<ExtractedWindow>,
    occluded: bool,
    capturing: bool,
    continuous: bool,
    backpressure: bool,
    minimum_duration: Option<f64>,
    failed: bool,
}

// Layer configuration is confined to the main thread during extraction.
fn configure(
    mut state: ResMut<Presentation>,
    mut windows: ResMut<ExtractedWindows>,
    settings: Extract<Query<&Window>>,
    clock: Extract<Res<DisplayClock>>,
    screenshots: Extract<Query<(), With<Screenshot>>>,
    mut visibility: Extract<MessageReader<WindowOccluded>>,
    device: Res<RenderDevice>,
    trace: Option<Res<Trace>>,
) {
    // Extraction runs between render schedules. Return the last admission
    // decision to the main clock without synchronizing with either GPU queue.
    clock
        .skipped_render
        .store(state.backpressure, Ordering::Relaxed);
    let Some(window) = windows.primary.and_then(|id| windows.get_mut(&id)) else {
        *state = Presentation::default();
        return;
    };
    let id = window.entity;
    let (mode, w, h) = (
        window.present_mode,
        window.physical_width,
        window.physical_height,
    );
    let count = settings
        .get(id)
        .ok()
        .and_then(|w| w.desired_maximum_frame_latency)
        .map_or(3, |n| (n.get() as usize + 1).clamp(2, 3));
    if state
        .tracker
        .as_ref()
        .is_none_or(|(entity, _)| *entity != id)
    {
        *state = Presentation {
            tracker: Some((id, MetalDrawableTracker::new(mode, w, h, count))),
            ..default()
        };
    }
    for event in visibility.read().filter(|e| e.window == id) {
        state.occluded = event.occluded;
    }
    state.capturing = !screenshots.is_empty();
    state.continuous = clock.delta.is_some();
    let apply = state.tracker.as_mut().unwrap().1.step(mode, w, h, count);
    if window.present_mode_changed
        || window.needs_initial_present
        || (window.size_changed && state.presenter.is_none())
    {
        state.presenter = None;
        state.failed = false;
        return;
    }
    // FIFO still uses displaySyncEnabled=YES. Only move acquisition to
    // the worker if the producer has a display clock or a lower frame cap.
    // Fall back to the synchronous swapchain if CVDisplayLink is unavailable.
    let sync = mode == PresentMode::Fifo;
    // With displaySyncEnabled=NO, plain presentDrawable can submit several
    // drawables in a burst and then stall the compositor for multiple refreshes.
    // Request zero minimum hold time on the timed presentation path. There is
    // no display-link wait or refresh-rate limit on the producer in this mode.
    state.minimum_duration = clock.minimum_duration.or((!sync).then_some(0.));
    let stopped = state.presenter.as_ref().is_some_and(Presenter::finished);
    if stopped || (sync && !clock.paced) {
        if state.presenter.take().is_some() {
            // Bevy skipped surface configuration during asynchronous resizes.
            // Restore its extent, framebuffer-only flag and timeout together.
            window.size_changed = true;
        }
        if stopped {
            state.failed = true;
            warn!("Metal presenter stopped, falling back to direct presentation");
        }
        return;
    }
    if let Some(presenter) = &mut state.presenter {
        presenter.update_size(window, &device);
    }
    let start = matches!(mode, PresentMode::Mailbox | PresentMode::Fifo)
        && !state.failed
        && state.presenter.is_none()
        && window.swap_chain_texture.is_none()
        && window.swap_chain_texture_view_format.is_some();
    if !start && apply.is_none() {
        return;
    }
    let Some(layer) = metal_layer(&window.handle) else {
        return;
    };
    if layer.maximumDrawableCount() != count {
        layer.setMaximumDrawableCount(count);
    }
    if start && layer.displaySyncEnabled() == sync && !layer.presentsWithTransaction() {
        state.presenter = Presenter::start(layer, window, &device, trace.as_deref().cloned());
        state.failed = state.presenter.is_none();
    }
}

fn metal_layer(handle: &RawHandleWrapper) -> Option<Retained<CAMetalLayer>> {
    fn find(layer: Retained<CALayer>) -> Option<Retained<CAMetalLayer>> {
        match layer.downcast::<CAMetalLayer>() {
            Ok(metal) => metal.device().map(|_| metal),
            // SAFETY: layer tree traversal is confined to the main thread.
            Err(layer) => unsafe { layer.sublayers() }?.iter().find_map(find),
        }
    }
    let _main = MainThreadMarker::new()?;
    let wgpu::rwh::RawWindowHandle::AppKit(raw) = handle.get_window_handle() else {
        return None;
    };
    // SAFETY: the live RawHandleWrapper owns the NSView during extraction.
    let view: &AnyObject = unsafe { raw.ns_view.cast().as_ref() };
    let root: Option<Retained<CALayer>> = unsafe { msg_send![view, layer] };
    find(root?)
}

// Exclude only the primary from Bevy's surface configuration and synchronous
// acquisition. Reconfiguring wgpu would drain the queue and reset framebufferOnly.
fn detach(
    mut state: ResMut<Presentation>,
    mut windows: ResMut<ExtractedWindows>,
    trace: Option<Res<Trace>>,
) {
    if let Some(trace) = trace {
        trace.metal_window(state.presenter.is_some(), state.occluded);
    }
    if state.presenter.is_some()
        && let Some(id) = windows.primary
    {
        state.detached = windows.remove(&id);
    }
}

fn attach(
    mut state: ResMut<Presentation>,
    mut windows: ResMut<ExtractedWindows>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
    trace: Option<Res<Trace>>,
    clock: Option<Res<RenderClock>>,
) {
    state.backpressure = false;
    if let Some(mut window) = state.detached.take() {
        let capturing = state.capturing;
        // The primary is still detached. Never suppress another window, a
        // screenshot or the final update before a reactive window goes idle.
        let can_skip = !capturing && state.continuous && windows.is_empty();
        if (!state.occluded || capturing)
            && let Some(presenter) = &mut state.presenter
        {
            if can_skip && presenter.saturated() {
                // RenderSystems::Render will not run. Keep the view descriptor
                // alive for PrepareViews so Bevy's three-update texture cache
                // does not evict the MSAA, depth and color attachments. No GPU
                // command reads or writes this view on the skipped update.
                window.swap_chain_texture_view =
                    Some(presenter.targets[presenter.next].view.clone());
                state.backpressure = true;
                if let (Some(trace), Some(clock)) = (trace, clock) {
                    trace.metal_backpressure(clock.frame);
                }
            } else {
                window.swap_chain_texture_view = presenter.acquire(&queue);
            }
        }
        windows.insert(window.entity, window);
    }
    // Bevy's screenshot copy needs an output view even if Metal has never
    // returned a drawable (for example a window launched behind another).
    if state.capturing
        && let Some(window) = windows.primary.and_then(|id| windows.get_mut(&id))
        && window.swap_chain_texture_view.is_none()
        && let Some(format) = window.swap_chain_texture_format
    {
        let format = format.add_srgb_suffix();
        window.swap_chain_texture_view_format = Some(format);
        window.swap_chain_texture_view = Some(Target::new(&device, window, format).view);
    }
}

fn publish(
    mut state: ResMut<Presentation>,
    queue: Res<RenderQueue>,
    windows: Res<ExtractedWindows>,
    views: Query<(&ViewTarget, &ExtractedCamera)>,
    clock: Option<Res<RenderClock>>,
    trace: Option<Res<Trace>>,
) {
    let minimum_duration = state.minimum_duration;
    let occluded = state.occluded;
    let Some(presenter) = &mut state.presenter else {
        return;
    };
    let Some(slot) = presenter.writing.take() else {
        return;
    };
    let needs_present = views.iter().any(|(target, camera)| {
        matches!(camera.target, Some(bevy::camera::NormalizedRenderTarget::Window(w)) if Some(w.entity()) == windows.primary)
            && target.needs_present()
    });
    if !occluded && needs_present {
        let number = clock.as_ref().map_or(0, |clock| clock.frame);
        presenter.publish(slot, &queue, number, minimum_duration, trace.as_deref());
    }
}

struct Target {
    view: TextureView,
    texture: Texture,
    // Set by the consumer only after committing a real copy. Skipping a
    // pending frame must never leave the producer waiting for a missing signal.
    last_copy: AtomicU64,
}

impl Target {
    fn new(device: &RenderDevice, window: &ExtractedWindow, format: wgpu::TextureFormat) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ballance_metal_output"),
            size: wgpu::Extent3d {
                width: window.physical_width,
                height: window.physical_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        Self {
            view: texture.create_view(&default()),
            texture,
            last_copy: AtomicU64::new(0),
        }
    }
}

struct Frame {
    resize: Option<Resize>,
    target: Arc<Target>,
    serial: u64,
    number: u64,
    queued: Instant,
    minimum_duration: Option<f64>,
}

// One producer, one consumer. The consumer waits for work *before*
// acquiring a drawable and takes the newest frame *after* acquisition.
struct Mailbox<T> {
    state: Mutex<Pending<T>>,
    wake: Condvar,
}

enum Pending<T> {
    Empty,
    Ready(T),
    Closed,
}

impl<T> Mailbox<T> {
    fn new() -> Self {
        Self {
            state: Mutex::new(Pending::Empty),
            wake: Condvar::new(),
        }
    }

    fn send(&self, frame: T) {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, Pending::Closed) {
            return;
        }
        let wake = matches!(*state, Pending::Empty);
        *state = Pending::Ready(frame);
        drop(state);
        if wake {
            self.wake.notify_one();
        }
    }

    fn wait(&self) -> bool {
        let state = self
            .wake
            .wait_while(self.state.lock().unwrap(), |s| matches!(s, Pending::Empty))
            .unwrap();
        matches!(*state, Pending::Ready(_))
    }

    fn take(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, Pending::Ready(_))
            && let Pending::Ready(frame) = std::mem::replace(&mut *state, Pending::Empty)
        {
            Some(frame)
        } else {
            None
        }
    }

    fn close(&self) {
        *self.state.lock().unwrap() = Pending::Closed;
        self.wake.notify_one();
    }
}

fn next_target<T>(targets: &mut [Arc<T>; 3], start: usize) -> usize {
    // At most one slot is in the mailbox and one is being encoded. get_mut
    // also synchronizes with the worker releasing its slot after commit.
    let count = targets.len();
    (0..count)
        .map(|offset| (start + offset) % count)
        .find(|&index| Arc::get_mut(&mut targets[index]).is_some())
        .expect("one free Metal output slot")
}

#[derive(Clone)]
struct Timelines {
    rendered: Retained<ProtocolObject<dyn MTLSharedEvent>>,
    copied: Retained<ProtocolObject<dyn MTLEvent>>,
}

struct Presenter {
    source: Arc<DrawableSource>,
    resize: Option<Resize>,
    targets: [Arc<Target>; 3],
    writing: Option<usize>,
    next: usize,
    serial: u64,
    events: Timelines,
    mailbox: Arc<Mailbox<Frame>>,
    worker: Option<JoinHandle<()>>,
}

// SAFETY: layer tree changes are confined to main-thread extraction. The
// worker only uses Metal's thread-safe device and drawable acquisition APIs.
struct DrawableSource(Retained<CAMetalLayer>);
unsafe impl Send for DrawableSource {}
unsafe impl Sync for DrawableSource {}

// A temporary overlay keeps the old queue draining until its replacement
// is on screen. Each phase has a separate acknowledgement, so callbacks
// from superseded sizes cannot prematurely remove the overlay.
#[derive(Clone)]
struct Resize {
    overlay: Arc<DrawableSource>,
    wait: ResizeWait,
}

#[derive(Clone, Default)]
struct ResizeWait {
    phase: ResizePhase,
    displayed: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ResizePhase {
    #[default]
    Overlay,
    Primary,
}

impl ResizeWait {
    /// Return the phase that has actually reached the screen. A drag can
    /// keep the same overlay, but invalidates any pending primary handoff.
    fn completed(&mut self, size_changed: bool) -> Option<ResizePhase> {
        if size_changed {
            if self.phase == ResizePhase::Primary {
                *self = Self::default();
            }
            return None;
        }
        if !self.displayed.load(Ordering::Acquire) {
            return None;
        }
        let completed = self.phase;
        if completed == ResizePhase::Overlay {
            self.phase = ResizePhase::Primary;
            self.displayed = Arc::default();
        }
        Some(completed)
    }
}

// Use the same queue as Bevy, so markers are ordered with respect to every
// world, overlay and screenshot command. Do not retain wgpu's queue guard.
fn on_render_queue(
    queue: &RenderQueue,
    encode: impl FnOnce(&ProtocolObject<dyn MTLCommandBuffer>),
) -> Option<()> {
    // SAFETY: only submit our own self-contained native command buffer. No
    // borrowed wgpu command buffer or tracked resource state is modified.
    let hal = unsafe { queue.as_hal::<wgpu::hal::api::Metal>()? };
    autoreleasepool(|_| {
        let marker = hal.as_raw().commandBuffer()?;
        encode(&marker);
        marker.commit();
        Some(())
    })
}

impl Presenter {
    fn start(
        layer: Retained<CAMetalLayer>,
        window: &ExtractedWindow,
        device: &RenderDevice,
        trace: Option<Trace>,
    ) -> Option<Self> {
        if !objc2::available!(macos = 10.14) {
            return None;
        }
        let metal = layer.device()?;
        // SAFETY: compare borrowed device handles without changing Metal state.
        let same_device = unsafe {
            let hal = device.wgpu_device().as_hal::<wgpu::hal::api::Metal>()?;
            std::ptr::eq(&**hal.raw_device(), &*metal)
        };
        if !same_device {
            return None;
        }
        let format = window.swap_chain_texture_format?;
        if format != window.swap_chain_texture_view_format? || !format.is_srgb() {
            return None;
        }
        let events = Timelines {
            rendered: metal.newSharedEvent()?,
            copied: metal.newEvent()?,
        };
        let targets = std::array::from_fn(|_| Arc::new(Target::new(device, window, format)));
        let mailbox = Arc::new(Mailbox::new());
        let rx = mailbox.clone();
        let timelines = events.clone();
        let source = Arc::new(DrawableSource(layer.clone()));
        let worker_source = source.clone();
        let worker = thread::Builder::new()
            .name("metal-present".into())
            .spawn(move || worker_source.run(rx, timelines, trace))
            .ok()?;
        layer.setFramebufferOnly(false);
        layer.setAllowsNextDrawableTimeout(true);
        Some(Self {
            source,
            resize: None,
            targets,
            writing: None,
            next: 0,
            serial: 0,
            events,
            mailbox,
            worker: Some(worker),
        })
    }

    fn finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn update_size(&mut self, window: &ExtractedWindow, device: &RenderDevice) {
        let root = &self.source.0;
        if window.size_changed {
            // Retire only producer references. The worker and GPU retain
            // any old textures they are still reading.
            let format = self.targets[0].texture.format();
            self.targets = std::array::from_fn(|_| Arc::new(Target::new(device, window, format)));
            self.resize.get_or_insert_with(|| Resize {
                overlay: Arc::new(DrawableSource::overlay(root, window)),
                wait: ResizeWait::default(),
            });
        }
        let Some(resize) = &mut self.resize else {
            return;
        };
        match resize.wait.completed(window.size_changed) {
            None => {}
            Some(ResizePhase::Overlay) => {
                // Changing drawableSize discards queued frames. Only change
                // the covered layer, and coalesce an entire drag into one change.
                set_extent(root, window);
            }
            Some(ResizePhase::Primary) => {
                resize.overlay.0.removeFromSuperlayer();
                self.resize = None;
            }
        }
    }

    fn saturated(&self) -> bool {
        // A single nonblocking read bounds in-flight work to two frames.
        let completed = self.events.rendered.signaledValue();
        self.serial.saturating_sub(completed) >= 2
    }

    fn acquire(&mut self, queue: &RenderQueue) -> Option<TextureView> {
        let slot = next_target(&mut self.targets, self.next);
        let target = &self.targets[slot];
        let copied = target.last_copy.load(Ordering::Relaxed);
        if copied != 0 {
            if on_render_queue(queue, |commands| {
                commands.encodeWaitForEvent_value(&self.events.copied, copied);
            })
            .is_none()
            {
                self.mailbox.close();
                return None;
            }
            target.last_copy.store(0, Ordering::Relaxed);
        }
        self.writing = Some(slot);
        self.next = (slot + 1) % self.targets.len();
        Some(target.view.clone())
    }

    fn publish(
        &mut self,
        slot: usize,
        queue: &RenderQueue,
        number: u64,
        minimum_duration: Option<f64>,
        trace: Option<&Trace>,
    ) {
        // Frame numbers are optional diagnostic metadata. The timeline is
        // local to this pair of queues and always increases, even without logs.
        self.serial += 1;
        if on_render_queue(queue, |commands| {
            commands.encodeSignalEvent_value(self.events.rendered.as_ref(), self.serial);
            if let Some(trace) = trace.filter(|t| t.profile_display()) {
                trace.metal_command("metal_render_fence", number, commands);
            }
        })
        .is_none()
        {
            self.mailbox.close();
            return;
        }
        self.mailbox.send(Frame {
            resize: self.resize.clone(),
            target: self.targets[slot].clone(),
            serial: self.serial,
            number,
            queued: Instant::now(),
            minimum_duration,
        });
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.mailbox.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(resize) = &self.resize
            && MainThreadMarker::new().is_some()
        {
            resize.overlay.0.removeFromSuperlayer();
        }
    }
}

fn set_extent(layer: &CAMetalLayer, window: &ExtractedWindow) {
    let mut size = layer.drawableSize();
    size.width = f64::from(window.physical_width);
    size.height = f64::from(window.physical_height);
    layer.setDrawableSize(size);
}

impl DrawableSource {
    fn overlay(root: &CAMetalLayer, window: &ExtractedWindow) -> Self {
        let layer = CAMetalLayer::new();
        layer.setDevice(root.device().as_deref());
        layer.setPixelFormat(root.pixelFormat());
        layer.setColorspace(root.colorspace().as_deref());
        layer.setOpaque(root.isOpaque());
        layer.setDisplaySyncEnabled(root.displaySyncEnabled());
        layer.setMaximumDrawableCount(root.maximumDrawableCount());
        layer.setFramebufferOnly(false);
        layer.setAllowsNextDrawableTimeout(true);
        layer.setContentsScale(root.contentsScale());
        layer.setFrame(root.bounds());
        layer.setAutoresizingMask(
            CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable,
        );
        set_extent(&layer, window);
        root.addSublayer(&layer);
        Self(layer)
    }

    fn run(self: Arc<Self>, rx: Arc<Mailbox<Frame>>, events: Timelines, trace: Option<Trace>) {
        let Some(device) = self.0.device() else {
            return;
        };
        let Some(queue) = device.newCommandQueue() else {
            return;
        };
        // SAFETY: this worker owns the MPS kernel and uses it only on its
        // device. With no scale transform it maps the entire source to the
        // destination, including when a drag changes the aspect ratio.
        let scale: Retained<AnyObject> = unsafe {
            let kernel: Allocated<AnyObject> =
                msg_send![objc2::class!(MPSImageBilinearScale), alloc];
            msg_send![kernel, initWithDevice: &*device]
        };
        while rx.wait() {
            let presented = autoreleasepool(|_| {
                let start = Instant::now();
                let Some(drawable) = self.0.nextDrawable() else {
                    return false;
                };
                let acquire = start.elapsed();
                let destination = drawable.texture();
                let Some(frame) = rx.take() else { return false };

                if let Some(trace) = &trace {
                    trace.metal_acquired(frame.number, acquire);
                }
                // SAFETY: native commandBuffer() retains both textures through
                // completion. The forward wait orders the read after rendering.
                // Keep the slot until the reverse signal is committed, so its
                // next writer can never wait on an unsubmitted copy.
                unsafe {
                    let Some(src) = frame.target.texture.as_hal::<wgpu::hal::api::Metal>() else {
                        return false;
                    };
                    let src = src.raw_handle();
                    if src.pixelFormat() != destination.pixelFormat()
                        || destination.isFramebufferOnly()
                    {
                        return false;
                    }
                    let Some(mut commands) = queue.commandBuffer() else {
                        return false;
                    };
                    commands.encodeWaitForEvent_value(events.rendered.as_ref(), frame.serial);
                    let profile = trace.as_ref().filter(|t| t.profile_display());
                    // Isolate the blit's GPU timestamps from the event wait.
                    // Normal playback encodes both in one command buffer.
                    if let Some(trace) = profile {
                        trace.metal_command("metal_copy_wait", frame.number, &commands);
                        commands.commit();
                        let Some(copy) = queue.commandBuffer() else {
                            return false;
                        };
                        commands = copy;
                    }
                    // Sample the latest frame even if the window changed
                    // inside nextDrawable. Only mismatched extents need scaling.
                    let copy = |dst: &ProtocolObject<dyn MTLTexture>| {
                        if src.width() == dst.width() && src.height() == dst.height() {
                            let Some(blit) = commands.blitCommandEncoder() else {
                                return false;
                            };
                            blit.copyFromTexture_toTexture(src, dst);
                            blit.endEncoding();
                        } else {
                            let _: () = msg_send![&*scale,
                                encodeToCommandBuffer: &*commands,
                                sourceTexture: src,
                                destinationTexture: dst
                            ];
                        }
                        true
                    };
                    if !copy(&destination) {
                        return false;
                    }
                    let overlay = frame
                        .resize
                        .as_ref()
                        .and_then(|r| r.overlay.0.nextDrawable());
                    if let Some(overlay) = &overlay
                        && !copy(&overlay.texture())
                    {
                        return false;
                    }
                    commands.encodeSignalEvent_value(&events.copied, frame.serial);
                    // Track the queue being brought on screen. nextDrawable
                    // can straddle setDrawableSize, so a scaled old drawable
                    // cannot confirm that the new primary is ready.
                    let (output, ack) = match (&frame.resize, &overlay) {
                        (Some(r), Some(layer)) if r.wait.phase == ResizePhase::Overlay => {
                            (&**layer, Some(&r.wait.displayed))
                        }
                        (Some(r), Some(layer)) => {
                            if src.width() == destination.width()
                                && src.height() == destination.height()
                            {
                                (&*drawable, Some(&r.wait.displayed))
                            } else {
                                (&**layer, None)
                            }
                        }
                        _ => (&*drawable, None),
                    };
                    if ack.is_some() || profile.is_some() {
                        let displayed = ack.cloned();
                        let trace = profile.cloned();
                        let number = frame.number;
                        let handler = block2::RcBlock::new(
                            move |item: std::ptr::NonNull<ProtocolObject<dyn MTLDrawable>>| {
                                let time = item.as_ref().presentedTime();
                                if time > 0.
                                    && let Some(flag) = &displayed
                                {
                                    flag.store(true, Ordering::Release);
                                }
                                if let Some(trace) = &trace {
                                    trace.metal_displayed(number, time);
                                }
                            },
                        );
                        output.addPresentedHandler(block2::RcBlock::as_ptr(&handler));
                    }
                    // Both layers must use the same presentation clock.
                    for output in std::iter::once(&*drawable).chain(overlay.as_deref()) {
                        let output = ProtocolObject::from_ref(output);
                        if let Some(duration) = frame.minimum_duration {
                            commands.presentDrawable_afterMinimumDuration(output, duration);
                        } else {
                            commands.presentDrawable(output);
                        }
                    }
                    if let Some(trace) = profile {
                        trace.metal_command("metal_gpu_copy", frame.number, &commands);
                    }
                    commands.commit();
                    frame
                        .target
                        .last_copy
                        .store(frame.serial, Ordering::Relaxed);
                }
                if let Some(trace) = &trace {
                    trace.metal_present(frame.number, frame.queued, acquire);
                }
                true
            });
            if !presented {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_waits_for_both_presentations_and_ignores_stale_callbacks() {
        let mut wait = ResizeWait::default();
        assert_eq!(wait.completed(false), None);
        let overlay = wait.displayed.clone();
        overlay.store(true, Ordering::Release);
        for _ in 0..144 {
            assert_eq!(wait.completed(true), None);
        }
        assert_eq!(wait.completed(false), Some(ResizePhase::Overlay));
        assert_eq!(wait.completed(false), None);
        let superseded = wait.displayed.clone();
        assert_eq!(wait.completed(true), None);
        superseded.store(true, Ordering::Release);
        assert_eq!(wait.completed(false), None);
        wait.displayed.store(true, Ordering::Release);
        assert_eq!(wait.completed(false), Some(ResizePhase::Overlay));
        assert_eq!(wait.completed(false), None);
        wait.displayed.store(true, Ordering::Release);
        assert_eq!(wait.completed(false), Some(ResizePhase::Primary));
    }

    #[test]
    fn slow_display_picks_latest_and_never_steals_a_busy_texture() {
        let queue = Mailbox::new();
        let mut targets = [Arc::new(0), Arc::new(1), Arc::new(2)];
        queue.send(targets[0].clone());
        assert!(queue.wait());
        let copying = queue.take().unwrap();
        queue.send(targets[1].clone());
        assert!(queue.wait());
        assert_eq!(next_target(&mut targets, 0), 2);
        // More frames arrive while nextDrawable is blocked.
        queue.send(targets[2].clone());
        assert_eq!(next_target(&mut targets, 0), 1);
        assert_eq!(*copying, 0);
        assert_eq!(*queue.take().unwrap(), 2);
        assert!(queue.take().is_none());
    }

    #[test]
    fn close_cancels_stale_work_and_wakes_an_idle_presenter() {
        let queue = Arc::new(Mailbox::new());
        queue.send(1);
        assert!(queue.wait());
        queue.close();
        queue.send(2);
        assert_eq!(queue.take(), None);
        assert!(!queue.wait());

        let idle = Arc::new(Mailbox::<u8>::new());
        let rx = idle.clone();
        let waiter = thread::spawn(move || rx.wait());
        idle.close();
        assert!(!waiter.join().unwrap());
    }
}
