use super::*;
use bevy::window::{Monitor, OnMonitor, PrimaryMonitor};
use std::{collections::VecDeque, time::Instant};

#[derive(Default)]
pub(super) struct FramePacer {
    next: Option<(u32, Instant)>,
}

impl FramePacer {
    fn deadline(&self, limit: u32, now: Instant) -> Instant {
        self.next
            .filter(|&(previous_limit, _)| previous_limit == limit)
            .map_or(now, |(_, deadline)| deadline)
    }

    fn advance(&mut self, limit: u32, deadline: Instant, actual: Instant) {
        let period = Duration::from_secs_f64(1. / f64::from(limit));
        // Keep ordinary oversleep out of the following frame's budget. If a
        // whole period was missed, resume from now without a catch-up burst.
        let base = if actual.saturating_duration_since(deadline) >= period {
            actual
        } else {
            deadline
        };
        self.next = Some((limit, base + period));
    }
}

pub(super) fn effective_frame_limit(
    limit: u32,
    sync_to_screen: bool,
    refresh_rate: Option<f64>,
) -> u32 {
    if limit == 0 {
        return 0;
    }
    if sync_to_screen && refresh_rate.is_some_and(|hz| hz > 0. && f64::from(limit) >= hz - 0.5) {
        // VSync (PresentMode::Fifo) already caps presentation to the display
        // refresh rate. Skipping main-thread sleep avoids double-waiting and
        // phase beating against render-thread swapchain acquisition.
        return 0;
    }
    limit
}

pub(super) fn pace<R: ReplaySource>(g: NonSend<Gui<R>>, mut pacer: Local<FramePacer>) {
    let limit = effective_frame_limit(g.frame_limit, g.sync_to_screen, g.frame_rates.refresh_rate);
    if limit == 0 || !g.is_active() {
        pacer.next = None;
        return;
    }
    let now = Instant::now();
    let deadline = pacer.deadline(limit, now);
    let remaining = deadline.saturating_duration_since(now);
    if !remaining.is_zero() {
        std::thread::sleep(remaining);
    }
    pacer.advance(limit, deadline, Instant::now());
}

#[derive(Default)]
pub(super) struct FrameRates {
    samples: VecDeque<(f64, usize)>,
    elapsed: f64,
    inputs: usize,
    last_sample: Option<Instant>,
    previous: Option<(u64, usize)>,
    playing: bool,
    render: Option<f64>,
    replay: f64,
    refresh_rate: Option<f64>,
}

impl FrameRates {
    fn clear_samples(&mut self) {
        self.samples.clear();
        self.elapsed = 0.;
        self.inputs = 0;
        self.render = None;
        self.replay = 0.;
    }

    fn record_at(&mut self, now: Instant, inputs: usize, playing: bool) {
        let delta = self
            .last_sample
            .map_or(Duration::ZERO, |previous| now - previous);
        self.record(delta, inputs, playing);
        self.last_sample = playing.then_some(now);
    }

    fn record(&mut self, delta: Duration, inputs: usize, playing: bool) {
        if !playing {
            self.playing = false;
            self.replay = 0.;
            self.clear_samples();
            return;
        }
        if !self.playing {
            self.playing = true;
            self.clear_samples();
            // Waking the reactive window loop includes time spent paused.
            // The next continuous tick provides the first playback sample.
            return;
        }
        let seconds = delta.as_secs_f64();
        if seconds == 0. {
            return;
        }
        if seconds > 1. {
            self.clear_samples();
        }
        self.samples.push_back((seconds, inputs));
        self.elapsed += seconds;
        self.inputs += inputs;
        while self.samples.len() > 1 && self.elapsed - self.samples.front().unwrap().0 >= 1. {
            let (seconds, inputs) = self.samples.pop_front().unwrap();
            self.elapsed -= seconds;
            self.inputs -= inputs;
        }
        self.render = Some(self.samples.len() as f64 / self.elapsed);
        self.replay = self.inputs as f64 / self.elapsed;
    }

    pub fn render_fps(&self) -> Option<f64> {
        self.render
    }

    pub fn label(&self) -> String {
        let ceiling = self.refresh_rate.unwrap_or(60.);
        // Idle views render on demand. Show the display ceiling by convention
        // without waking the renderer just to maintain the FPS counter.
        let render = if self.playing {
            self.render.unwrap_or(ceiling)
        } else {
            ceiling
        };
        format!("fps: {:.0}({:.0})", render, self.replay)
    }
}

pub(super) fn sample<R: ReplaySource>(
    mut g: NonSendMut<Gui<R>>,
    window: Query<Option<&OnMonitor>, With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    let previous_playing = g.frame_rates.playing;
    let previous_refresh_rate = g.frame_rates.refresh_rate;
    let current_monitor = window.single().ok().flatten().map(|monitor| monitor.0);
    let monitor = current_monitor
        .and_then(|id| monitors.get(id).ok())
        .or_else(|| monitors.iter().find(|(_, _, primary)| *primary))
        .or_else(|| monitors.iter().next());
    g.frame_rates.refresh_rate = monitor
        .and_then(|(_, monitor, _)| monitor.refresh_rate_millihertz)
        .filter(|rate| *rate > 0)
        .map(|rate| rate as f64 / 1000.);
    let current = g.player.as_ref().map(|p| (g.revision, p.cursor));
    let playing = g
        .player
        .as_ref()
        .is_some_and(|p| p.playing && !p.starting && p.seek_target.is_none() && p.error.is_none());
    let inputs = match (g.frame_rates.previous, current) {
        (Some((revision, before)), Some((now, after))) if revision == now && after >= before => {
            after - before
        }
        _ => {
            // A rebuilt/rewound replay starts a new sampling interval too.
            g.frame_rates.playing = false;
            0
        }
    };
    // Bevy's render-thread clock can deliver the paused interval a frame late.
    // Measure at the same host-loop point each frame, independently of that
    // pipelined timestamp, so a wake-up cannot pollute the rolling FPS window.
    g.frame_rates.record_at(Instant::now(), inputs, playing);
    g.frame_rates.previous = current;
    // UI drawing precedes Last. Refresh the changed idle label once before
    // the window sleeps, without running a continuous counter while paused.
    if previous_playing != playing
        || (!playing && previous_refresh_rate != g.frame_rates.refresh_rate)
    {
        redraw.write(bevy::window::RequestRedraw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_recording::TestRecording as Recording;
    type Gui = super::Gui<Recording>;
    type Player = crate::player::Player<Recording>;

    #[test]
    fn sleep_overshoot_does_not_accumulate_at_the_player_frame_limits() {
        let oversleep = Duration::from_micros(900);
        let work = Duration::from_millis(2);
        for limit in [60, 90, 120, 144, 165, 240] {
            let mut pacer = FramePacer::default();
            let start = Instant::now();
            let mut now = start;
            let mut actual = start;
            let mut first_paced_frame = start;
            for frame in 0..=limit * 3 + 1 {
                let deadline = pacer.deadline(limit, now);
                actual = if deadline > now {
                    deadline + oversleep
                } else {
                    now
                };
                if frame == 1 {
                    first_paced_frame = actual;
                }
                pacer.advance(limit, deadline, actual);
                now = actual + work;
            }
            let measured = f64::from(limit * 3) / (actual - first_paced_frame).as_secs_f64();
            assert!((measured - f64::from(limit)).abs() < 0.05, "{measured} FPS");
        }
    }

    #[test]
    fn a_missed_interval_resets_the_schedule_and_rate_changes_start_immediately() {
        let mut pacer = FramePacer::default();
        let start = Instant::now();
        pacer.advance(120, pacer.deadline(120, start), start);
        let stalled = start + Duration::from_millis(200);
        pacer.advance(120, pacer.deadline(120, stalled), stalled);
        assert_eq!(
            pacer.deadline(120, stalled),
            stalled + Duration::from_secs_f64(1. / 120.),
        );
        assert_eq!(pacer.deadline(90, stalled), stalled);
    }

    #[test]
    fn a_delayed_render_clock_cannot_count_paused_time_as_playback() {
        let pack = ResourcePack::decode([(
            "test.nmo".into(),
            include_bytes!("../../../fixtures/assets/two-nodes.nmo").to_vec(),
        )])
        .unwrap();
        let mut player = Player::new(pack, SimulationConfig::default());
        player.playing = true;
        let mut gui = Gui::empty(Options::default());
        gui.player = Some(player);
        let mut app = App::new();
        app.insert_non_send(gui)
            .init_resource::<Time<Real>>()
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(Update, sample::<Recording>);
        app.update();
        // Pipelined rendering can deliver the paused interval one update after
        // playback starts. It is not the interval between these host updates.
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs(5));
        app.update();
        let rates = &app.world().non_send::<Gui>().frame_rates;
        assert!(rates.render.unwrap() > 1., "{}", rates.label());
    }

    #[test]
    fn resume_does_not_reuse_a_previous_sessions_low_render_rate() {
        let mut rates = FrameRates {
            refresh_rate: Some(120.),
            ..default()
        };
        rates.record(Duration::ZERO, 0, true);
        rates.record(Duration::from_secs(5), 0, true);
        assert_eq!(rates.label(), "fps: 0(0)");
        rates.record(Duration::from_secs(5), 0, false);
        rates.record(Duration::from_secs(5), 0, true);
        assert_eq!(rates.label(), "fps: 120(0)");
    }

    #[test]
    fn the_first_continuous_interval_reports_its_rate_without_a_ramp() {
        let mut rates = FrameRates {
            refresh_rate: Some(120.),
            ..default()
        };
        let mut now = Instant::now();
        for _ in 0..3 {
            rates.record_at(now, 0, false);
            assert_eq!(rates.label(), "fps: 120(0)");
            now += Duration::from_secs(5);
            rates.record_at(now, 0, true);
            assert_eq!(rates.label(), "fps: 120(0)");
            now += Duration::from_secs_f64(1. / 120.);
            rates.record_at(now, 2, true);
            assert_eq!(rates.label(), "fps: 120(240)");
            now += Duration::from_secs(5);
        }
        // A real stall during continuous playback must still lower the rate.
        rates.record_at(now, 0, true);
        assert_eq!(rates.label(), "fps: 0(0)");
    }

    #[test]
    fn render_and_replay_rates_count_different_work_over_real_wall_time() {
        let mut rates = FrameRates::default();
        rates.record(Duration::ZERO, 0, true);
        for i in 0..60 {
            rates.record(
                Duration::from_secs_f64(1. / 60.),
                if i % 5 < 2 { 5 } else { 4 },
                true,
            );
        }
        assert_eq!(rates.label(), "fps: 60(264)");
        rates.record(Duration::from_secs(5), 0, false);
        assert_eq!(rates.label(), "fps: 60(0)");
    }

    #[test]
    fn stalls_reduce_the_reported_rate_instead_of_averaging_instantaneous_fps() {
        let mut rates = FrameRates::default();
        rates.record(Duration::ZERO, 0, true);
        for _ in 0..59 {
            rates.record(Duration::from_secs_f64(1. / 120.), 2, true);
        }
        rates.record(Duration::from_millis(500), 2, true);
        assert!((rates.render.unwrap() - 60.5).abs() < 0.1);
        assert!((rates.replay - 121.).abs() < 0.1);
    }

    #[test]
    fn vsync_skips_redundant_software_pacing_at_or_above_display_refresh() {
        // With VSync on at 120 Hz, limits >= 120 Hz defer to VSync to avoid
        // double-waiting against swapchain acquire; lower limits stay active.
        assert_eq!(effective_frame_limit(0, true, Some(120.)), 0);
        assert_eq!(effective_frame_limit(60, true, Some(120.)), 60);
        assert_eq!(effective_frame_limit(90, true, Some(120.)), 90);
        assert_eq!(effective_frame_limit(120, true, Some(120.)), 0);
        assert_eq!(effective_frame_limit(240, true, Some(120.)), 0);
        // Fractional refresh rates like 59.94 Hz still suppress a 60 FPS cap.
        assert_eq!(effective_frame_limit(60, true, Some(59.94)), 0);
        // Unknown display refresh rate preserves the user's software cap.
        assert_eq!(effective_frame_limit(120, true, None), 120);
        // With VSync off, software pacing always enforces the requested limit.
        assert_eq!(effective_frame_limit(120, false, Some(120.)), 120);
        assert_eq!(effective_frame_limit(240, false, Some(120.)), 240);
        assert_eq!(effective_frame_limit(0, false, Some(120.)), 0);
    }

    #[test]
    fn idle_uses_the_display_ceiling_and_resume_discards_the_sleep_interval() {
        let mut rates = FrameRates {
            refresh_rate: Some(120.),
            ..default()
        };
        assert_eq!(rates.label(), "fps: 120(0)");
        rates.record(Duration::from_secs(5), 0, false);
        assert_eq!(rates.label(), "fps: 120(0)");
        rates.record(Duration::from_secs(5), 0, true);
        for _ in 0..30 {
            rates.record(Duration::from_secs_f64(1. / 30.), 4, true);
        }
        assert_eq!(rates.label(), "fps: 30(120)");
        for _ in 0..3 {
            rates.record(Duration::from_secs(5), 0, false);
            assert_eq!(rates.label(), "fps: 120(0)");
        }
        rates.record(Duration::from_secs(5), 0, true);
        rates.record(Duration::from_secs_f64(1. / 60.), 4, true);
        assert_eq!(rates.label(), "fps: 60(240)");
    }

    #[test]
    fn idle_ceiling_follows_the_window_monitor_and_falls_back_to_the_primary() {
        let mut app = App::new();
        app.insert_non_send(Gui::empty(Options::default()))
            .init_resource::<Time<Real>>()
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(Update, sample::<Recording>);
        let monitor = |refresh_rate_millihertz| Monitor {
            name: None,
            physical_height: 1080,
            physical_width: 1920,
            physical_position: IVec2::ZERO,
            refresh_rate_millihertz: Some(refresh_rate_millihertz),
            scale_factor: 1.,
            video_modes: vec![],
        };
        let primary = app
            .world_mut()
            .spawn((monitor(60_000), PrimaryMonitor))
            .id();
        let second = app.world_mut().spawn(monitor(144_000)).id();
        let window = app
            .world_mut()
            .spawn((PrimaryWindow, OnMonitor(second)))
            .id();
        app.update();
        assert_eq!(
            app.world().non_send::<Gui>().frame_rates.label(),
            "fps: 144(0)"
        );
        assert_eq!(
            app.world_mut()
                .resource_mut::<Messages<bevy::window::RequestRedraw>>()
                .drain()
                .count(),
            1
        );
        app.update();
        assert_eq!(
            app.world_mut()
                .resource_mut::<Messages<bevy::window::RequestRedraw>>()
                .drain()
                .count(),
            0
        );
        app.world_mut()
            .entity_mut(window)
            .insert(OnMonitor(primary));
        app.update();
        assert_eq!(
            app.world().non_send::<Gui>().frame_rates.label(),
            "fps: 60(0)"
        );
        app.world_mut().entity_mut(window).remove::<OnMonitor>();
        app.update();
        assert_eq!(
            app.world().non_send::<Gui>().frame_rates.label(),
            "fps: 60(0)"
        );
    }
}
