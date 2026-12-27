//! Default capture keeps bounded CPU history on a worker. Full profiles also
//! collect asynchronous GPU timings on Metal for 90 seconds.
#[cfg(target_os = "macos")]
mod metal;
use super::*;
use bevy::render::{
    Extract, ExtractSchedule, Render, RenderApp, RenderSystems,
    render_resource::PipelineCache,
    renderer::{RenderGraph, RenderGraphSystems, render_system},
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    io::{BufWriter, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::Instant,
};

#[derive(Serialize)]
struct Event {
    at_ms: f64,
    frame: u64,
    name: &'static str,
    duration_ms: f64,
    #[serde(skip_serializing_if = "EventData::is_none")]
    data: EventData,
}

#[derive(Serialize)]
struct ProfileData {
    scope: &'static str,
    capture_seconds: Option<u64>,
    capture_mode: &'static str,
    context_ms: f64,
    process: u32,
    mode: &'static str,
}

#[derive(Serialize)]
struct PlayerSample {
    mode: &'static str,
    cursor: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    visual_tick: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    interpolated_ball: Option<[f32; 3]>,
    level: u8,
    speed: f64,
    simulation: crate::player::UpdateTimings,
    playing: bool,
    startup: bool,
    ball: bool,
    error: Option<Arc<str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    physics_bodies: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    awake_dynamic_bodies: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    physics_contacts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    particles: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound_instances: Option<usize>,
}

#[derive(Serialize)]
struct FrameSample {
    mesh_assets: usize,
    material_assets: usize,
    image_assets: usize,
    visible_objects: usize,
    audio_sinks: usize,
    dropped_records: u64,
    target_size: Option<[u32; 2]>,
    direct_swapchain: bool,
    metal_mailbox: bool,
    metal_occluded: bool,
    msaa: u32,
    material_detail: bool,
    rt: bool,
    hardware_rt: bool,
    hitch: bool,
    hitch_threshold_ms: f64,
    interval_ms: Option<f64>,
    render_hitch: bool,
    playback_lag_ms: f64,
    focused: Option<bool>,
    frame_limit: u32,
    sync_to_screen: bool,
    movie: Option<Arc<Path>>,
    #[serde(flatten)]
    player: Option<PlayerSample>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum EventData {
    None,
    Profile(ProfileData),
    Frame(FrameSample),
    PipelineCompile {
        pipelines: usize,
        waiting: usize,
    },
    #[cfg(target_os = "macos")]
    MetalPresent {
        drawable_wait_ms: f64,
    },
    #[cfg(target_os = "macos")]
    MetalDisplayed {
        presented_seconds: f64,
    },
    #[cfg(target_os = "macos")]
    MetalCommand {
        submitted_seconds: f64,
        gpu_start_seconds: f64,
        gpu_end_seconds: f64,
        submit_to_gpu_ms: f64,
        callback_delay_ms: f64,
    },
    #[cfg(target_os = "macos")]
    MetalCommandUnavailable {
        command: &'static str,
        status: usize,
    },
    #[cfg(target_os = "macos")]
    MetalGpuWorld {
        before_submit_seconds: f64,
        start_tick: u64,
        end_tick: u64,
        ns_per_tick: f64,
    },
    #[cfg(target_os = "macos")]
    MetalWorldTimestampUnavailable {
        command: &'static str,
        ticks: Option<[u64; 2]>,
        ns_per_tick: f64,
        window_seconds: f64,
    },
}

impl EventData {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

pub(super) fn hitch_log_path() -> Option<PathBuf> {
    let raw = std::env::var_os("BALLANCE_GUI_HITCH_LOG")?;
    resolve_hitch_log_path(Some(raw.as_os_str()), &default_hitch_log_dir())
}

fn default_hitch_log_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::home_dir() {
        return home.join("Library/Caches/ballance");
    }
    #[cfg(target_os = "windows")]
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(dir).join("ballance");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            return dir.join("ballance");
        }
        if let Some(home) = std::env::home_dir() {
            return home.join(".cache/ballance");
        }
    }
    std::env::temp_dir().join("ballance")
}

fn resolve_hitch_log_path(
    value: Option<&std::ffi::OsStr>,
    default_dir: &Path,
) -> Option<PathBuf> {
    let value = value?;
    if value.is_empty() {
        return None;
    }
    if let Some(text) = value.to_str() {
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("0")
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("off")
        {
            return None;
        }
        if trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("on")
        {
            return Some(default_dir.join("gui-hitches.jsonl"));
        }
        return Some(PathBuf::from(trimmed));
    }
    Some(PathBuf::from(value))
}
struct Client {
    start: Instant,
    deadline_us: AtomicU64,
    frame: AtomicU64,
    dropped: AtomicU64,
    mailbox: AtomicBool,
    occluded: AtomicBool,
    writer: SyncSender<Event>,
    mode: CaptureMode,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureMode {
    Full,
    Hitches,
}
#[derive(Resource, Clone)]
pub struct Trace(Arc<Client>);
pub(super) struct Span {
    trace: Trace,
    name: &'static str,
    frame: u64,
    start: Instant,
}
impl Drop for Span {
    fn drop(&mut self) {
        self.trace
            .record(self.name, self.frame, self.start.elapsed(), EventData::None);
    }
}
impl Trace {
    #[cfg(target_os = "macos")]
    pub(super) fn metal_window(&self, mailbox: bool, occluded: bool) {
        self.0.mailbox.store(mailbox, Ordering::Relaxed);
        self.0.occluded.store(occluded, Ordering::Relaxed);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn metal_backpressure(&self, frame: u64) {
        if self.active() {
            self.record("metal_backpressure", frame, Duration::ZERO, EventData::None);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn metal_acquired(&self, frame: u64, acquire: Duration) {
        if self.active() {
            self.record("surface_acquire", frame, acquire, EventData::None);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn metal_present(&self, frame: u64, queued: Instant, acquire: Duration) {
        if self.active() {
            self.record(
                "metal_present",
                frame,
                queued.elapsed(),
                EventData::MetalPresent {
                    drawable_wait_ms: acquire.as_secs_f64() * 1000.,
                },
            );
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn profile_display(&self) -> bool {
        self.0.mode == CaptureMode::Full && self.active()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn metal_displayed(&self, frame: u64, time: f64) {
        // Metal reports zero for a submitted drawable that was skipped.
        // Compare timestamps, not dispatch times of asynchronously run blocks.
        self.record(
            "metal_displayed",
            frame,
            Duration::ZERO,
            EventData::MetalDisplayed {
                presented_seconds: time,
            },
        );
    }

    fn active(&self) -> bool {
        self.0.mode == CaptureMode::Hitches
            || self.0.start.elapsed().as_micros()
                < self.0.deadline_us.load(Ordering::Relaxed) as u128
    }
    pub fn span(&self, name: &'static str) -> Option<Span> {
        self.active().then(|| Span {
            trace: self.clone(),
            name,
            frame: self.0.frame.load(Ordering::Relaxed),
            start: Instant::now(),
        })
    }
    fn record(
        &self,
        name: &'static str,
        frame: u64,
        duration: Duration,
        data: EventData,
    ) {
        let event = Event {
            at_ms: self.0.start.elapsed().as_secs_f64() * 1000.,
            frame,
            name,
            duration_ms: duration.as_secs_f64() * 1000.,
            data,
        };
        if self.0.writer.try_send(event).is_err() {
            self.0.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
#[derive(Resource)]
struct MainClock {
    start: Instant,
    previous: Option<Instant>,
    frame: u64,
    interval_ms: Option<f64>,
    detector: HitchDetector,
    post_start: Option<Instant>,
    cached_movie: Option<Arc<Path>>,
    cached_error: Option<Arc<str>>,
}
#[derive(Resource)]
pub(super) struct RenderClock {
    start: Instant,
    pub(super) frame: u64,
}

#[derive(Default)]
struct HitchDetector {
    active: bool,
    healthy_ms: Option<f64>,
}
impl HitchDetector {
    fn observe(&mut self, interval_ms: Option<f64>, active: bool) -> (bool, f64) {
        let threshold = (self.healthy_ms.unwrap_or(1000. / 60.) * 1.8).clamp(20., 50.);
        let continuous = self.active && active;
        self.active = active;
        let Some(interval) = interval_ms.filter(|v| v.is_finite() && *v > 0.) else {
            return (false, threshold);
        };
        if !continuous {
            // Pauses and reactive-window sleep do not establish a baseline.
            if !active {
                self.healthy_ms = None;
            }
            return (false, threshold);
        }
        let hitch = interval > threshold;
        if !hitch {
            self.healthy_ms = Some(
                self.healthy_ms
                    .map_or(interval, |old| old + (interval - old) * 0.05),
            );
        }
        (hitch, threshold)
    }
}

const CONTEXT_MS: f64 = 2000.;
const HISTORY_LIMIT: usize = 4096;
const LOG_LIMIT: u64 = 8 * 1024 * 1024;
#[derive(Default)]
struct HitchHistory {
    events: VecDeque<Event>,
    until_ms: f64,
    capturing: bool,
}
impl HitchHistory {
    fn accept(
        &mut self,
        event: Event,
        mut emit: impl FnMut(&Event) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if event.name == "profile" {
            return emit(&event);
        }
        let hitch = matches!(&event.data, EventData::Frame(frame) if frame.hitch);
        if hitch {
            if !self.capturing {
                for previous in self.events.drain(..) {
                    emit(&previous)?;
                }
            }
            self.capturing = true;
            self.until_ms = event.at_ms + CONTEXT_MS;
        }
        if self.capturing && event.at_ms <= self.until_ms {
            emit(&event)
        } else {
            self.capturing = false;
            let cutoff = event.at_ms - CONTEXT_MS;
            self.events.push_back(event);
            while self.events.len() > HISTORY_LIMIT
                || self.events.front().is_some_and(|e| e.at_ms < cutoff)
            {
                self.events.pop_front();
            }
            Ok(())
        }
    }
}

struct Log {
    path: PathBuf,
    writer: BufWriter<std::fs::File>,
    bytes: u64,
    rotate: bool,
}
impl Log {
    fn open(path: &Path, rotate: bool) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(rotate)
            .truncate(!rotate)
            .open(path)?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            path: path.into(),
            writer: BufWriter::new(file),
            bytes,
            rotate,
        })
    }
    fn emit(&mut self, event: &Event) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        if self.rotate && self.bytes + line.len() as u64 > LOG_LIMIT {
            self.writer.flush()?;
            let previous = self.path.with_extension("previous.jsonl");
            if previous.exists() {
                std::fs::remove_file(&previous)?;
            }
            std::fs::rename(&self.path, previous)?;
            self.writer = BufWriter::new(std::fs::File::create(&self.path)?);
            self.bytes = 0;
        }
        self.writer.write_all(&line)?;
        self.bytes += line.len() as u64;
        if matches!(event.name, "frame" | "profile") {
            self.writer.flush()?;
        }
        Ok(())
    }
}

pub(super) fn install<R: ReplaySource>(app: &mut App, path: &Path) -> std::io::Result<()> {
    install_mode::<R>(app, path, CaptureMode::Full)
}
pub(super) fn install_hitches<R: ReplaySource>(app: &mut App, path: &Path) -> std::io::Result<()> {
    install_mode::<R>(app, path, CaptureMode::Hitches)
}
fn install_mode<R: ReplaySource>(
    app: &mut App,
    path: &Path,
    mode: CaptureMode,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut log = Log::open(path, mode == CaptureMode::Hitches)?;
    let (writer, reader) = sync_channel::<Event>(8192);
    std::thread::Builder::new()
        .name("frame-profile".into())
        .spawn(move || {
            let mut history = HitchHistory::default();
            while let Ok(event) = reader.recv() {
                let result = if mode == CaptureMode::Full {
                    log.emit(&event)
                } else {
                    history.accept(event, |event| log.emit(event))
                };
                if result.is_err() {
                    break;
                }
            }
        })?;
    let trace = Trace(Arc::new(Client {
        start: Instant::now(),
        deadline_us: AtomicU64::new(0),
        frame: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
        mailbox: AtomicBool::new(false),
        occluded: AtomicBool::new(false),
        writer,
        mode,
    }));
    trace.record(
        "profile",
        0,
        Duration::ZERO,
        EventData::Profile(ProfileData {
            scope: "CPU wall-clock spans and, in full Metal profiles, asynchronous GPU timestamps",
            capture_seconds: (mode == CaptureMode::Full).then_some(90),
            capture_mode: if mode == CaptureMode::Full {
                "full"
            } else {
                "hitches"
            },
            context_ms: CONTEXT_MS,
            process: std::process::id(),
            mode: if app.world().non_send::<Gui<R>>().fit_guest_viewport {
                "game"
            } else {
                "replay"
            },
        }),
    );
    app.insert_resource(trace.clone())
        .insert_resource(MainClock {
            start: Instant::now(),
            previous: None,
            frame: 0,
            interval_ms: None,
            detector: HitchDetector::default(),
            post_start: None,
            cached_movie: None,
            cached_error: None,
        })
        .add_systems(First, begin::<R>.after(frame_rates::pace::<R>))
        .add_systems(
            PostUpdate,
            begin_post.before(bevy::transform::TransformSystems::Propagate),
        )
        .add_systems(Last, finish::<R>.before(frame_rates::sample::<R>));
    if let Some(render) = app.get_sub_app_mut(RenderApp) {
        #[cfg(target_os = "macos")]
        if mode == CaptureMode::Full {
            metal::install(render);
        }
        render
            .insert_resource(trace)
            .insert_resource(RenderClock {
                start: Instant::now(),
                frame: 0,
            })
            .add_systems(ExtractSchedule, extract_frame)
            .add_systems(
                Render,
                (
                    render_begin.before(RenderSystems::ExtractCommands),
                    render_checkpoint("render_assets")
                        .after(RenderSystems::Specialize)
                        .before(RenderSystems::PrepareViews),
                    render_checkpoint("before_acquire")
                        .in_set(RenderSystems::PrepareViews)
                        .before(bevy::render::view::window::prepare_windows),
                    render_checkpoint("surface_acquire")
                        .after(bevy::render::view::window::prepare_windows)
                        .before(RenderSystems::Queue),
                    render_checkpoint("render_prepare")
                        .after(RenderSystems::Prepare)
                        .before(RenderSystems::Render),
                    render_checkpoint("render_submit")
                        .after(render_system)
                        .before(RenderSystems::Cleanup),
                ),
            )
            .add_systems(
                RenderGraph,
                render_checkpoint("pipeline_compile").before(RenderGraphSystems::Begin),
            );
    }
    Ok(())
}
fn begin<R: ReplaySource>(g: NonSend<Gui<R>>, trace: Res<Trace>, mut clock: ResMut<MainClock>) {
    if g.player.as_ref().is_some_and(|p| p.has_simulation()) {
        let deadline = trace.0.start.elapsed().as_micros() as u64 + 90_000_000;
        let _ =
            trace
                .0
                .deadline_us
                .compare_exchange(0, deadline, Ordering::Relaxed, Ordering::Relaxed);
    }
    let now = Instant::now();
    clock.frame = trace.0.frame.fetch_add(1, Ordering::Relaxed) + 1;
    clock.start = now;
    if trace.active() {
        clock.interval_ms = clock
            .previous
            .map(|previous| (now - previous).as_secs_f64() * 1000.);
        if let Some(previous) = clock.previous {
            trace.record("frame_interval", clock.frame, now - previous, EventData::None);
        }
        clock.previous = Some(now);
    }
}
fn finish<R: ReplaySource>(
    g: NonSend<Gui<R>>,
    trace: Res<Trace>,
    mut clock: ResMut<MainClock>,
    meshes: Res<Assets<Mesh>>,
    materials: Res<Assets<fixed::FixedMaterial>>,
    images: Res<Assets<Image>>,
    audio: Query<(), With<AudioSink>>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    if !trace.active() {
        return;
    }
    if let Some(start) = clock.post_start.take() {
        trace.record("post_update", clock.frame, start.elapsed(), EventData::None);
    }
    let active = g
        .player
        .as_ref()
        .is_some_and(|p| p.playing && !p.starting && p.seek_target.is_none() && p.error.is_none());
    let interval_ms = clock.interval_ms;
    let (render_hitch, threshold) = clock.detector.observe(interval_ms, active);
    let lag_ms = g
        .player
        .as_ref()
        .filter(|p| active && p.speed > 0.)
        .map_or(0., |p| p.timings.pending_ms / p.speed);
    // A render loop can stay smooth while the simulation falls behind its
    // recorded clock. Capture that slowdown even without a long render frame.
    let hitch = render_hitch || lag_ms > 100.;
    let target_size = g
        .target
        .as_ref()
        .and_then(|h| images.get(h))
        .map(|i| [i.width(), i.height()])
        .or_else(|| {
            g.viewport.is_positive().then(|| {
                [
                    (g.viewport.width() * g.ui_scale).round().max(1.) as u32,
                    (g.viewport.height() * g.ui_scale).round().max(1.) as u32,
                ]
            })
        });
    let movie = match g.movie_path.as_deref() {
        Some(path) => {
            if clock.cached_movie.as_deref() != Some(path) {
                clock.cached_movie = Some(Arc::from(path));
            }
            clock.cached_movie.clone()
        }
        None => {
            clock.cached_movie = None;
            None
        }
    };
    let player = g.player.as_ref().map(|p| {
        let mode = if g.fit_guest_viewport {
            "game"
        } else {
            "replay"
        };
        #[cfg(test)]
        let mode = if p.fixture.mode == Mode::Game {
            "game"
        } else {
            mode
        };
        let (visual_tick, interpolated_ball) = match p.live_fraction {
            Some(fraction) => {
                let tick = (p.cursor as f64 - 1. + f64::from(fraction)).max(0.);
                let ball = p
                    .observation()
                    .and_then(|o| o.world.as_ref())
                    .and_then(|w| w.level.as_ref())
                    .and_then(|level| level.ball_entity)
                    .and_then(|id| g.view.moving_position(id))
                    .map(|center| center.to_array());
                (Some(tick), ball)
            }
            None => (None, None),
        };
        let error = match p.error.as_deref() {
            Some(err) => {
                if clock.cached_error.as_deref() != Some(err) {
                    clock.cached_error = Some(Arc::from(err));
                }
                clock.cached_error.clone()
            }
            None => {
                clock.cached_error = None;
                None
            }
        };
        let counts = p.presentation.as_ref().map(|p| &p.counts);
        PlayerSample {
            mode,
            cursor: p.cursor,
            visual_tick,
            interpolated_ball,
            level: p.level,
            speed: p.speed,
            simulation: p.timings.clone(),
            playing: p.playing,
            startup: p.starting,
            ball: p.observation().is_some_and(|o| o.ball.is_some()),
            error,
            physics_bodies: counts.map(|c| c.bodies),
            awake_dynamic_bodies: counts.map(|c| c.awake),
            physics_contacts: counts.map(|c| c.contacts),
            particles: counts.map(|c| c.particles),
            sound_instances: counts.map(|c| c.sounds),
        }
    });
    let mailbox = trace.0.mailbox.load(Ordering::Relaxed);
    let sample = FrameSample {
        mesh_assets: meshes.len(),
        material_assets: materials.len(),
        image_assets: images.len(),
        visible_objects: g.view.visible,
        audio_sinks: audio.iter().count(),
        dropped_records: trace.0.dropped.load(Ordering::Relaxed),
        target_size,
        direct_swapchain: g.target.is_none() && !mailbox,
        metal_mailbox: mailbox,
        metal_occluded: trace.0.occluded.load(Ordering::Relaxed),
        msaa: g.msaa.samples(),
        material_detail: g.material_detail,
        rt: g.per_pixel_raytrace,
        hardware_rt: g.per_pixel_raytrace && crate::render::rt::is_active(),
        hitch,
        hitch_threshold_ms: threshold,
        interval_ms,
        render_hitch,
        playback_lag_ms: lag_ms,
        focused: windows.single().ok().map(|w| w.focused),
        frame_limit: g.frame_limit,
        sync_to_screen: g.sync_to_screen,
        movie,
        player,
    };
    trace.record(
        "frame",
        clock.frame,
        clock.start.elapsed(),
        EventData::Frame(sample),
    );
}
fn begin_post(mut clock: ResMut<MainClock>) {
    clock.post_start = Some(Instant::now());
}
fn extract_frame(mut clock: ResMut<RenderClock>, trace: Extract<Res<Trace>>) {
    clock.frame = trace.0.frame.load(Ordering::Relaxed);
}
fn render_begin(mut clock: ResMut<RenderClock>) {
    clock.start = Instant::now();
}
fn render_checkpoint(
    name: &'static str,
) -> impl FnMut(Res<Trace>, ResMut<RenderClock>, Res<PipelineCache>) {
    move |trace, mut clock, pipelines| {
        let now = Instant::now();
        // The primary window is detached during prepare_windows when Metal
        // acquires on its worker. Count only real acquisitions in that mode.
        let acquired_on_worker =
            name == "surface_acquire" && trace.0.mailbox.load(Ordering::Relaxed);
        if trace.active() && !acquired_on_worker {
            trace.record(
                name,
                clock.frame,
                now - clock.start,
                if name == "pipeline_compile" {
                    EventData::PipelineCompile {
                        pipelines: pipelines.pipelines().count(),
                        waiting: pipelines.waiting_pipelines().count(),
                    }
                } else {
                    EventData::None
                },
            );
        }
        clock.start = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_recording::TestRecording as Recording;
    type Gui = super::Gui<Recording>;
    type Player = crate::player::Player<Recording>;

    fn sample_frame(hitch: bool) -> FrameSample {
        FrameSample {
            mesh_assets: 0,
            material_assets: 0,
            image_assets: 0,
            visible_objects: 0,
            audio_sinks: 0,
            dropped_records: 0,
            target_size: None,
            direct_swapchain: true,
            metal_mailbox: false,
            metal_occluded: false,
            msaa: 4,
            material_detail: false,
            rt: false,
            hardware_rt: false,
            hitch,
            hitch_threshold_ms: 20.,
            interval_ms: Some(if hitch { 40. } else { 8.3 }),
            render_hitch: hitch,
            playback_lag_ms: 0.,
            focused: Some(true),
            frame_limit: 0,
            sync_to_screen: true,
            movie: None,
            player: None,
        }
    }

    fn event(at_ms: f64, name: &'static str, hitch: bool) -> Event {
        Event {
            at_ms,
            frame: at_ms as u64,
            name,
            duration_ms: 1.,
            data: if name == "frame" {
                EventData::Frame(sample_frame(hitch))
            } else {
                EventData::None
            },
        }
    }

    #[test]
    fn hitch_log_path_is_opt_in_and_accepts_boolean_or_custom_paths() {
        use std::ffi::OsStr;
        let fallback = Path::new("/tmp/ballance-cache");
        for off in [None, Some(""), Some("0"), Some("false"), Some("OFF"), Some("  ")] {
            assert_eq!(resolve_hitch_log_path(off.map(OsStr::new), fallback), None);
        }
        for on in ["1", "true", "ON", " True "] {
            assert_eq!(
                resolve_hitch_log_path(Some(OsStr::new(on)), fallback),
                Some(fallback.join("gui-hitches.jsonl"))
            );
        }
        assert_eq!(
            resolve_hitch_log_path(Some(OsStr::new("/var/log/custom.jsonl")), fallback),
            Some(PathBuf::from("/var/log/custom.jsonl"))
        );
    }

    #[test]
    fn monitor_records_playback_context_and_a_stall_across_frame_boundaries() {
        let pack = ResourcePack::empty_native(["test", "Level_01"]);
        let mut player = Player::new(
            pack,
            SimulationConfig {
                entry_resource: "test".into(),
                ..default()
            },
        );
        player.restart(true).unwrap();
        player.starting = false;
        player.fixture.mode = Mode::Game;
        player.cursor = 42;
        let mut gui = Gui::empty(Options::default());
        gui.player = Some(player);
        let (writer, reader) = sync_channel(32);
        let trace = Trace(Arc::new(Client {
            start: Instant::now(),
            deadline_us: AtomicU64::new(0),
            frame: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            mailbox: AtomicBool::new(false),
            occluded: AtomicBool::new(false),
            writer,
            mode: CaptureMode::Hitches,
        }));
        let mut app = App::new();
        app.insert_non_send(gui)
            .insert_resource(trace)
            .insert_resource(MainClock {
                start: Instant::now(),
                previous: Some(Instant::now() - Duration::from_millis(40)),
                frame: 0,
                interval_ms: None,
                detector: HitchDetector {
                    active: true,
                    healthy_ms: Some(1000. / 120.),
                },
                post_start: None,
                cached_movie: None,
                cached_error: None,
            })
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<fixed::FixedMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_systems(First, begin::<Recording>)
            .add_systems(PostUpdate, begin_post)
            .add_systems(Last, finish::<Recording>);
        app.update();
        let events: Vec<_> = reader.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| e.name == "frame_interval" && e.duration_ms >= 40.)
        );
        assert!(events.iter().any(|e| e.name == "post_update"));
        let frame = events.iter().find(|e| e.name == "frame").unwrap();
        let json = serde_json::to_value(frame).unwrap();
        let data = &json["data"];
        assert_eq!(data["hitch"], true);
        assert_eq!(data["cursor"], 42);
        assert_eq!(data["mode"], "game");
        assert!(data["simulation"]["max_step_ms"].is_number());
        assert!(data["physics_contacts"].is_number());

        // Rendering recovers, but processing can still lag behind playback.
        // Speed scales the recorded-time debt back to wall-clock delay.
        {
            let mut gui = app.world_mut().non_send_mut::<Gui>();
            let player = gui.player.as_mut().unwrap();
            player.speed = 2.;
            player.timings.pending_ms = 250.;
        }
        app.world_mut().resource_mut::<MainClock>().previous =
            Some(Instant::now() - Duration::from_millis(8));
        app.update();
        let events: Vec<_> = reader.try_iter().collect();
        let frame = events.iter().find(|e| e.name == "frame").unwrap();
        let json = serde_json::to_value(frame).unwrap();
        let data = &json["data"];
        assert_eq!(data["render_hitch"], false);
        assert_eq!(data["hitch"], true);
        assert_eq!(data["playback_lag_ms"], 125.);
        app.world_mut()
            .non_send_mut::<Gui>()
            .player
            .as_mut()
            .unwrap()
            .pause();
        app.update();
        let events: Vec<_> = reader.try_iter().collect();
        let frame = events.iter().find(|e| e.name == "frame").unwrap();
        let json = serde_json::to_value(frame).unwrap();
        assert_eq!(json["data"]["hitch"], false);
    }

    #[test]
    fn sustained_slow_frames_stay_detectable_and_pause_wakes_are_excluded() {
        let mut detector = HitchDetector::default();
        assert!(!detector.observe(Some(5000.), false).0);
        assert!(!detector.observe(Some(5000.), true).0);
        for _ in 0..120 {
            assert!(!detector.observe(Some(1000. / 120.), true).0);
        }
        for _ in 0..300 {
            assert!(detector.observe(Some(40.), true).0);
        }
        assert!(!detector.observe(Some(1000. / 120.), true).0);
        assert!(!detector.observe(Some(5000.), false).0);
        assert!(!detector.observe(Some(5000.), true).0);
        assert!(!detector.observe(Some(1000. / 60.), true).0);
    }

    #[test]
    fn hitch_capture_writes_bounded_history_and_the_whole_slow_episode() {
        let mut history = HitchHistory::default();
        let mut written = Vec::new();
        let mut emit = |e: &Event| {
            written.push((e.at_ms, e.name));
            Ok(())
        };
        for i in 0..500 {
            history
                .accept(event(i as f64 * 10., "frame", false), &mut emit)
                .unwrap();
        }
        assert!(written.is_empty());
        history
            .accept(event(5000., "frame", true), |e| {
                written.push((e.at_ms, e.name));
                Ok(())
            })
            .unwrap();
        assert!(written.first().unwrap().0 >= 2990.);
        assert!(written.last().unwrap().0 == 5000.);
        for i in 501..1000 {
            history
                .accept(event(i as f64 * 10., "frame", true), |e| {
                    written.push((e.at_ms, e.name));
                    Ok(())
                })
                .unwrap();
        }
        history
            .accept(event(11989., "render_submit", false), |e| {
                written.push((e.at_ms, e.name));
                Ok(())
            })
            .unwrap();
        assert_eq!(written.last(), Some(&(11989., "render_submit")));
        let count = written.len();
        history
            .accept(event(12000., "frame", false), |e| {
                written.push((e.at_ms, e.name));
                Ok(())
            })
            .unwrap();
        assert_eq!(written.len(), count);
        for _ in 0..HISTORY_LIMIT * 2 {
            history
                .accept(event(12000., "scene", false), |_| Ok(()))
                .unwrap();
        }
        assert_eq!(history.events.len(), HISTORY_LIMIT);
    }

    #[test]
    fn hitch_history_flushes_typed_frame_samples_as_valid_json() {
        let mut history = HitchHistory::default();
        let mut lines = Vec::new();
        history
            .accept(event(1000., "frame", false), |e| {
                lines.push(serde_json::to_string(e).unwrap());
                Ok(())
            })
            .unwrap();
        assert!(lines.is_empty(), "non-hitch frames stay buffered without JSON flush");
        history
            .accept(event(1040., "frame", true), |e| {
                lines.push(serde_json::to_string(e).unwrap());
                Ok(())
            })
            .unwrap();
        assert_eq!(lines.len(), 2);
        let before: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        let after: serde_json::Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(before["name"], "frame");
        assert_eq!(before["data"]["hitch"], false);
        assert_eq!(before["data"]["msaa"], 4);
        assert_eq!(after["data"]["hitch"], true);
        assert_eq!(after["data"]["interval_ms"], 40.0);
    }

    #[test]
    fn hitch_log_preserves_previous_sessions_and_rotates_complete_json_records() {
        let directory = std::env::temp_dir().join(format!(
            "ballance-hitches-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("hitches.jsonl");
        {
            let mut log = Log::open(&path, true).unwrap();
            log.emit(&event(0., "profile", false)).unwrap();
        }
        let mut log = Log::open(&path, true).unwrap();
        log.emit(&event(1., "profile", false)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
        log.bytes = LOG_LIMIT;
        log.emit(&event(2., "frame", true)).unwrap();
        let previous = std::fs::read_to_string(path.with_extension("previous.jsonl")).unwrap();
        assert_eq!(previous.lines().count(), 2);
        let current = std::fs::read_to_string(&path).unwrap();
        assert_eq!(current.lines().count(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&current).unwrap()["data"]["hitch"],
            true
        );
        drop(log);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
