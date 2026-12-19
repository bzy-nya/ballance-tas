//! Advance TAS recordings using host time for pacing and the recording's own
//! durations for simulation. Seeking replays inputs from the startup anchor.
use crate::tas::{KeyBindings, KeyboardSemantics, Recording};
use ballance_core::{
    Error, Result, Simulation, SimulationConfig,
    input::{InputFrame, InputState},
    observation::Observation,
    physics::DeltaTime,
    resources::{ResourcePack, player_hotfix},
    runtime::GameplayRuntime,
    simulation::SimulationCheckpoint,
    tas_support::{BmlCompatibility, sr_timer::SrTimerVersion, startup_input},
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const KEYFRAME_DENSE_RADIUS: usize = 64;
const KEYFRAME_MEDIUM_RADIUS: usize = 512;
const KEYFRAME_MEDIUM_STRIDE: usize = 32;
const KEYFRAME_SPARSE_STRIDE: usize = 256;
const KEYFRAME_MAX_ENTRIES: usize = 384;
const KEYFRAME_PRUNE_INTERVAL: usize = 16;

struct KeyframeEntry {
    checkpoint: SimulationCheckpoint<BmlCompatibility>,
    pinned: bool,
}

#[derive(Default)]
struct KeyframeCache {
    entries: BTreeMap<usize, KeyframeEntry>,
    inserts_since_prune: usize,
}

impl KeyframeCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.inserts_since_prune = 0;
    }

    fn invalidate_after(&mut self, frame: usize) {
        let _ = self.entries.split_off(&(frame.saturating_add(1)));
    }

    fn best_at_or_before(&self, max_frame: usize) -> Option<(usize, &KeyframeEntry)> {
        self.entries
            .range(..=max_frame)
            .next_back()
            .map(|(&frame, entry)| (frame, entry))
    }

    fn should_capture(cursor: usize, seek_target: Option<usize>, is_milestone: bool) -> bool {
        if cursor == 0 || is_milestone {
            return true;
        }
        if let Some(target) = seek_target {
            let remaining = target.saturating_sub(cursor);
            if remaining > KEYFRAME_MEDIUM_RADIUS {
                return cursor % KEYFRAME_SPARSE_STRIDE == 0;
            }
            if remaining > KEYFRAME_DENSE_RADIUS {
                return cursor % KEYFRAME_MEDIUM_STRIDE == 0;
            }
        }
        true
    }

    fn insert(
        &mut self,
        cursor: usize,
        checkpoint: SimulationCheckpoint<BmlCompatibility>,
        pinned: bool,
        focus: usize,
    ) {
        self.entries
            .insert(cursor, KeyframeEntry { checkpoint, pinned });
        self.inserts_since_prune += 1;
        if self.inserts_since_prune >= KEYFRAME_PRUNE_INTERVAL
            || self.entries.len() > KEYFRAME_MAX_ENTRIES
        {
            self.prune(focus);
            self.inserts_since_prune = 0;
        }
    }

    fn prune(&mut self, focus: usize) {
        self.entries.retain(|&frame, entry| {
            if frame == 0 || entry.pinned || frame % KEYFRAME_SPARSE_STRIDE == 0 {
                return true;
            }
            let dist = frame.abs_diff(focus);
            if dist <= KEYFRAME_DENSE_RADIUS {
                return true;
            }
            dist <= KEYFRAME_MEDIUM_RADIUS && frame % KEYFRAME_MEDIUM_STRIDE == 0
        });

        while self.entries.len() > KEYFRAME_MAX_ENTRIES {
            let Some(&victim) = self
                .entries
                .iter()
                .filter(|&(frame, _)| *frame != 0)
                .max_by_key(|&(frame, entry)| {
                    let frame = *frame;
                    let dist = frame.abs_diff(focus);
                    let tier: u8 = if entry.pinned {
                        0
                    } else if dist <= KEYFRAME_DENSE_RADIUS {
                        1
                    } else if dist <= KEYFRAME_MEDIUM_RADIUS && frame % KEYFRAME_MEDIUM_STRIDE == 0
                    {
                        2
                    } else {
                        3
                    };
                    // Within distant sparse frames, evict lower power-of-2 alignment first
                    // (e.g. odd multiples of 256 before multiples of 512/1024), farthest first.
                    let alignment_penalty = if tier == 3 {
                        u32::MAX - frame.trailing_zeros()
                    } else {
                        0
                    };
                    (tier, alignment_penalty, dist)
                })
                .map(|(frame, _)| frame)
            else {
                break;
            };
            self.entries.remove(&victim);
        }
    }
}

#[derive(Default)]
pub struct FrameClock {
    credit_ms: f64,
}

impl FrameClock {
    pub fn clear(&mut self) {
        self.credit_ms = 0.;
    }

    pub fn accumulate(&mut self, host_ms: f64, speed: f64) {
        if host_ms.is_finite() && speed.is_finite() && host_ms >= 0. && speed >= 0. {
            self.credit_ms += host_ms.min(250.) * speed;
        }
    }

    pub fn consume(&mut self, delta_ms: f32) -> bool {
        let delta = f64::from(delta_ms);
        if delta > self.credit_ms {
            return false;
        }
        self.credit_ms -= delta;
        true
    }
}

pub struct Player {
    pub pack: ResourcePack,
    pub simulation: Option<Simulation<BmlCompatibility>>,
    pub movie: Option<Recording>,
    pub level: u8,
    /// Number of recording inputs completed after the startup anchor.
    pub cursor: usize,
    pub startup_frames: usize,
    pub starting: bool,
    pub playing: bool,
    pub speed: f64,
    pub error: Option<String>,
    pub seek_target: Option<usize>,
    config: SimulationConfig,
    #[cfg(feature = "gui")]
    pub generation: u64,
    #[cfg(feature = "gui")]
    #[doc(hidden)]
    pub skip_test_startup: bool,
    gameplay_runtime: GameplayRuntime,
    replay_pack: Option<ResourcePack>,
    startup_deltas: Vec<DeltaTime>,
    clock: FrameClock,
    pending_steps: usize,
    keyframe_cache_enabled: bool,
    keyframe_cache_supported: bool,
    keyframes: KeyframeCache,
}

#[cfg(feature = "gui")]
pub struct Step<'a> {
    pub completed_input: Option<usize>,
    pub simulation: &'a Simulation<BmlCompatibility>,
    pub delta_ms: f32,
    pub audible: bool,
    pub elapsed: Duration,
}

impl Player {
    pub fn new(pack: ResourcePack, config: SimulationConfig) -> Self {
        Self {
            pack,
            config,
            #[cfg(feature = "gui")]
            generation: 0,
            #[cfg(feature = "gui")]
            skip_test_startup: false,
            #[cfg(feature = "virtools")]
            gameplay_runtime: GameplayRuntime::Virtools,
            #[cfg(not(feature = "virtools"))]
            gameplay_runtime: GameplayRuntime::Rules,
            replay_pack: None,
            simulation: None,
            movie: None,
            level: 1,
            cursor: 0,
            startup_frames: 0,
            startup_deltas: Vec::new(),
            starting: false,
            playing: false,
            speed: 1.,
            error: None,
            seek_target: None,
            clock: FrameClock::default(),
            pending_steps: 0,
            keyframe_cache_enabled: true,
            keyframe_cache_supported: true,
            keyframes: KeyframeCache::default(),
        }
    }

    pub fn with_gameplay_runtime(mut self, runtime: GameplayRuntime) -> Self {
        self.gameplay_runtime = runtime;
        self
    }

    /// Disable in-memory tiered keyframe snapshots (useful for one-shot forward scans).
    pub fn without_keyframe_cache(mut self) -> Self {
        self.keyframe_cache_enabled = false;
        self.keyframes.clear();
        self
    }

    /// Prepare the replay-specific startup graphs without modifying the original pack.
    pub fn with_replay_skip_opening(mut self) -> Result<Self> {
        self.replay_pack = Some(Self::prepare_replay_pack(self.pack.clone())?);
        Ok(self)
    }

    pub fn prepare_replay_pack(mut pack: ResourcePack) -> Result<ResourcePack> {
        player_hotfix::skip_opening(&mut pack)?;
        Ok(pack)
    }

    pub fn restart(&mut self, play: bool) -> Result<()> {
        #[cfg(feature = "gui")]
        {
            self.generation += 1;
        }
        let version = SrTimerVersion::from_env()?;
        let hooks = BmlCompatibility::with_tas_startup(version, self.level)?
            .with_replay_fixes(version.fixes_from_env(self.gameplay_runtime)?)
            .with_gameplay_runtime(self.gameplay_runtime)?;
        #[cfg(feature = "gui")]
        let hooks = hooks.with_physics_timing();
        let pack = self.replay_pack.as_ref().unwrap_or(&self.pack);
        self.simulation = Some(Simulation::with_hooks(
            pack.clone(),
            self.config.clone(),
            hooks,
        )?);
        self.cursor = 0;
        self.startup_frames = 0;
        self.starting = true;
        self.keyframes.clear();
        self.keyframe_cache_supported = self.gameplay_runtime == GameplayRuntime::Rules;
        #[cfg(feature = "gui")]
        if self.skip_test_startup {
            self.starting = false;
            self.maybe_capture_keyframe(true);
        }
        self.pause();
        self.playing = play;
        self.error = None;
        Ok(())
    }

    pub fn stop(&mut self) {
        #[cfg(feature = "gui")]
        {
            self.generation += 1;
        }
        self.pause();
        self.simulation = None;
        self.startup_deltas.clear();
        self.keyframes.clear();
        self.starting = false;
        self.cursor = 0;
        self.error = None;
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.seek_target = None;
        self.pending_steps = 0;
        self.clock.clear();
    }

    pub fn step_once(&mut self) -> Result<()> {
        if self.simulation.is_none() || self.error.is_some() {
            self.restart(false)?;
        }
        self.pause();
        self.pending_steps = 1;
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub fn queue_step(&mut self) -> Result<()> {
        let waiting = self.pending_steps;
        self.step_once()?;
        self.pending_steps = waiting.saturating_add(1);
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub fn stepping(&self) -> bool {
        self.pending_steps != 0
    }

    pub fn seek(&mut self, target: usize) -> Result<()> {
        let movie = self
            .movie
            .as_ref()
            .ok_or_else(|| Error("Open a TAS recording first".into()))?;
        let target = target.min(movie.frames().len());
        self.pause();
        if self.simulation.is_none() {
            self.restart(false)?;
            self.seek_target = Some(target);
            return Ok(());
        }
        if self.error.is_some() {
            if !self.restore_best_keyframe(target, None) {
                self.restart(false)?;
            }
        } else if self.starting {
            self.seek_target = Some(target);
            return Ok(());
        } else if target < self.cursor {
            if !self.restore_best_keyframe(target, None) {
                self.restart(false)?;
            }
        } else if target > self.cursor {
            let _ = self.restore_best_keyframe(target, Some(self.cursor.saturating_add(1)));
        }
        self.seek_target = (self.starting || self.cursor < target).then_some(target);
        Ok(())
    }

    /// Apply a recording edit, invalidating only cached keyframes after `first_change`
    /// and restoring the closest valid cached keyframe instead of replaying from frame 0.
    pub fn edit_movie(
        &mut self,
        movie: Recording,
        first_change: usize,
        target: usize,
    ) -> Result<()> {
        let target = target.min(movie.frames().len());
        self.movie = Some(movie);
        self.keyframes.invalidate_after(first_change);
        self.pause();
        if self.simulation.is_none() {
            self.restart(false)?;
            self.seek_target = Some(target);
            return Ok(());
        }
        if self.starting {
            self.seek_target = Some(target);
            return Ok(());
        }
        let dirty = self.error.is_some() || first_change < self.cursor;
        if dirty {
            let restore_limit = target.min(first_change);
            if !self.restore_best_keyframe(restore_limit, None) {
                self.restart(false)?;
            }
            self.seek_target = (self.starting || self.cursor < target).then_some(target);
            return Ok(());
        }
        if target < self.cursor {
            if !self.restore_best_keyframe(target, None) {
                self.restart(false)?;
            }
        } else if target > self.cursor {
            let _ = self.restore_best_keyframe(target, Some(self.cursor.saturating_add(1)));
        }
        self.seek_target = (self.starting || self.cursor < target).then_some(target);
        Ok(())
    }

    fn can_use_keyframe_cache(&self) -> bool {
        self.keyframe_cache_enabled
            && self.keyframe_cache_supported
            && self.gameplay_runtime == GameplayRuntime::Rules
    }

    fn maybe_capture_keyframe(&mut self, is_milestone: bool) {
        if !self.can_use_keyframe_cache() || self.starting || self.error.is_some() {
            return;
        }
        let cursor = self.cursor;
        if let Some(existing) = self.keyframes.entries.get_mut(&cursor) {
            if is_milestone {
                existing.pinned = true;
            }
            return;
        }
        if !KeyframeCache::should_capture(cursor, self.seek_target, is_milestone) {
            return;
        }
        let Some(sim) = self.simulation.as_ref() else {
            return;
        };
        match sim.checkpoint() {
            Ok(checkpoint) => {
                let focus = self.seek_target.unwrap_or(cursor);
                self.keyframes.insert(cursor, checkpoint, is_milestone, focus);
            }
            Err(_) => {
                self.keyframe_cache_supported = false;
                self.keyframes.clear();
            }
        }
    }

    fn restore_best_keyframe(&mut self, max_frame: usize, min_frame: Option<usize>) -> bool {
        if !self.can_use_keyframe_cache() {
            return false;
        }
        let Some((frame, entry)) = self.keyframes.best_at_or_before(max_frame) else {
            return false;
        };
        if min_frame.is_some_and(|min| frame < min) {
            return false;
        }
        let Some(sim) = self.simulation.as_mut() else {
            return false;
        };
        if sim.restore_checkpoint(&entry.checkpoint).is_err() {
            self.keyframes.clear();
            return false;
        }
        self.cursor = frame;
        self.starting = false;
        self.error = None;
        #[cfg(feature = "gui")]
        {
            self.generation += 1;
        }
        true
    }

    pub fn observation(&self) -> Option<&Observation> {
        self.simulation.as_ref().and_then(Simulation::observation)
    }

    pub fn has_simulation(&self) -> bool {
        self.simulation.is_some()
    }

    pub fn ended(&self) -> bool {
        self.movie
            .as_ref()
            .is_some_and(|movie| self.cursor >= movie.frames().len())
    }

    pub fn needs_update(&self) -> bool {
        self.error.is_none()
            && self.simulation.is_some()
            && (self.playing
                || self.starting
                || self.seek_target.is_some()
                || self.pending_steps > 0)
    }

    #[cfg(feature = "gui")]
    pub fn replay_wait(&self) -> Option<Duration> {
        if !self.needs_update() {
            return None;
        }
        if self.starting || self.seek_target.is_some() || self.pending_steps != 0 || self.ended() {
            return Some(Duration::ZERO);
        }
        let input = self.input_at_cursor()?;
        let until_due_ms =
            (f64::from(input.delta.millis()) - self.clock.credit_ms).max(0.) / self.speed;
        Duration::try_from_secs_f64(until_due_ms / 1000.).ok()
    }

    #[cfg(feature = "gui")]
    pub fn pending_ms(&self) -> f64 {
        self.clock.credit_ms
    }

    pub fn update(&mut self, host_ms: f64, _manual: &InputState, budget: Duration) {
        let mut host_delta = Duration::try_from_secs_f64(host_ms / 1000.)
            .ok()
            .filter(|dt| !dt.is_zero())
            .map(|elapsed| startup_input(elapsed).delta);
        self.advance(
            host_ms,
            budget,
            || host_delta.take(),
            #[cfg(feature = "gui")]
            None::<fn(Step<'_>)>,
        );
    }

    pub fn advance(
        &mut self,
        host_ms: f64,
        budget: Duration,
        mut startup_delta: impl FnMut() -> Option<DeltaTime>,
        #[cfg(feature = "gui")] mut on_step: Option<impl FnMut(Step<'_>)>,
    ) {
        if !self.needs_update() {
            return;
        }
        if self.playing && !self.starting && self.seek_target.is_none() {
            self.clock.accumulate(host_ms, self.speed);
        }
        let begin = Instant::now();

        for _ in 0..512 {
            if begin.elapsed() >= budget {
                break;
            }
            let (input, cursor) = if self.starting {
                if self.startup_frames >= 20_000 {
                    self.fail("Startup did not reach the TAS anchor after 20000 frames".into());
                    break;
                }
                let delta = match self.startup_deltas.get(self.startup_frames) {
                    Some(&delta) => delta,
                    None => {
                        let Some(delta) = startup_delta() else {
                            break;
                        };
                        self.startup_deltas.push(delta);
                        delta
                    }
                };
                (
                    InputFrame {
                        delta,
                        state: Default::default(),
                    },
                    None,
                )
            } else {
                if self.seek_target.is_some_and(|target| self.cursor >= target) {
                    self.seek_target = None;
                    self.clock.clear();
                }
                let Some(input) = self.input_at_cursor() else {
                    self.pause();
                    break;
                };
                if self.seek_target.is_none()
                    && self.pending_steps == 0
                    && (!self.playing || !self.clock.consume(input.delta.millis()))
                {
                    break;
                }
                (input, Some(self.cursor + 1))
            };

            let sim = self.simulation.as_mut().unwrap();
            #[cfg(feature = "gui")]
            let step_started = on_step.is_some().then(Instant::now);
            if let Err(error) = sim.step(&input) {
                let error = if self.starting {
                    format!("Startup frame {}: {error}", self.startup_frames)
                } else {
                    format!("Input frame {}: {error}", self.cursor)
                };
                self.fail(error);
                break;
            }
            #[cfg(feature = "gui")]
            if let Some((on_step, started)) = on_step.as_mut().zip(step_started) {
                on_step(Step {
                    completed_input: cursor,
                    simulation: sim,
                    delta_ms: input.delta.millis(),
                    audible: cursor.is_some() && self.playing && self.seek_target.is_none(),
                    elapsed: started.elapsed(),
                });
            }
            let is_milestone = cursor.is_some()
                && sim.observation().is_some_and(|o| {
                    o.events
                        .iter()
                        .any(|e| e.name == "OnPostCheckpointReached")
                });
            let startup_done = cursor.is_none() && sim.hooks().ready();
            if let Some(cursor) = cursor {
                self.cursor = cursor;
                self.pending_steps = self.pending_steps.saturating_sub(1);
                if self.seek_target.is_some_and(|target| self.cursor >= target) {
                    self.seek_target = None;
                    self.clock.clear();
                }
                self.maybe_capture_keyframe(is_milestone);
            } else {
                self.startup_frames += 1;
                self.starting = !startup_done;
                if !self.starting {
                    self.maybe_capture_keyframe(true);
                    if self.seek_target == Some(0) {
                        self.seek_target = None;
                        self.clock.clear();
                    }
                }
            }
        }
    }

    fn input_at_cursor(&self) -> Option<InputFrame> {
        self.movie.as_ref()?.input_frame(
            self.cursor,
            KeyBindings::default(),
            KeyboardSemantics::LegacyHeldOnly,
        )
    }

    pub fn fail(&mut self, error: String) {
        self.pause();
        self.starting = false;
        self.error = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::FrameClock;

    #[cfg(feature = "gui")]
    #[test]
    fn desktop_startup_and_seek_need_no_host_time() {
        use super::{GameplayRuntime, Player, Recording};
        use std::{path::Path, time::Duration};

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let movie =
            Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
        #[cfg(feature = "virtools")]
        let runtimes = [GameplayRuntime::Virtools, GameplayRuntime::Rules];
        #[cfg(not(feature = "virtools"))]
        let runtimes = [GameplayRuntime::Rules];
        for runtime in runtimes {
            let (pack, config) =
                crate::environment::load_for_runtime(&root, b"..", 1, runtime).unwrap();
            let mut player = Player::new(pack, config)
                .with_gameplay_runtime(runtime)
                .with_replay_skip_opening()
                .unwrap();
            player.movie = Some(movie.clone());
            player.restart(false).unwrap();
            assert_eq!(player.replay_wait(), Some(Duration::ZERO));

            let budget = Duration::from_millis(4);
            let mut startup = crate::replay::startup_inputs();
            for _ in 0..256 {
                if !player.starting {
                    break;
                }
                player.advance(
                    0.,
                    budget,
                    || startup.next().map(|input| input.delta),
                    None::<fn(super::Step<'_>)>,
                );
                assert!(player.error.is_none(), "{:?}", player.error);
            }
            assert!(!player.starting);
            assert_eq!(player.replay_wait(), None);
            assert_eq!(player.cursor, 0);

            let advance_to = |player: &mut Player, target| {
                for _ in 0..256 {
                    player.update(0., &Default::default(), budget);
                    assert!(player.error.is_none(), "{:?}", player.error);
                    if !player.needs_update() {
                        assert_eq!(player.cursor, target);
                        return;
                    }
                }
                panic!("failed to reach input {target}");
            };
            player.step_once().unwrap();
            advance_to(&mut player, 1);
            player.seek(1200).unwrap();
            advance_to(&mut player, 1200);
            let before = player.observation().cloned();
            assert!(before.as_ref().unwrap().ball.is_some());
            player.seek(0).unwrap();
            advance_to(&mut player, 0);
            player.seek(1200).unwrap();
            advance_to(&mut player, 1200);
            assert_eq!(player.observation(), before.as_ref());
        }
    }

    #[test]
    fn frame_clock_preserves_variable_and_zero_length_input_frames() {
        let mut c = FrameClock::default();
        c.accumulate(10., 0.5);
        assert!(c.consume(0.));
        assert!(c.consume(3.25));
        assert!(!c.consume(2.));
        c.accumulate(0.5, 0.5);
        assert!(c.consume(2.));
        assert!(!c.consume(f32::MIN_POSITIVE));
        c.accumulate(10., 1.);
        c.clear();
        assert!(!c.consume(1.));
    }

    #[test]
    fn native_tiered_keyframe_cache_rewinds_edits_and_prunes_with_exact_parity() {
        use super::{
            GameplayRuntime, KEYFRAME_DENSE_RADIUS, KEYFRAME_MAX_ENTRIES, KEYFRAME_SPARSE_STRIDE,
            Player, Recording,
        };
        use crate::tas::Button;
        use std::{path::Path, time::Duration};

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let movie =
            Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
        let (pack, config) =
            crate::environment::load_for_runtime(&root, b"..", 1, GameplayRuntime::Rules).unwrap();
        let mut player = Player::new(pack.clone(), config.clone())
            .with_gameplay_runtime(GameplayRuntime::Rules)
            .with_replay_skip_opening()
            .unwrap();
        player.movie = Some(movie.clone());
        player.restart(false).unwrap();

        let budget = Duration::from_millis(20);
        let startup_dt = super::DeltaTime::from_hz(60.).unwrap();
        while player.starting {
            player.advance(
                0.,
                budget,
                || Some(startup_dt),
                #[cfg(feature = "gui")]
                None::<fn(super::Step<'_>)>,
            );
            assert!(player.error.is_none(), "{:?}", player.error);
        }
        assert_eq!(player.cursor, 0);
        assert!(player.keyframes.entries.contains_key(&0));

        let advance_to = |player: &mut Player, target| {
            let mut steps = 0usize;
            for _ in 0..256 {
                if !player.needs_update() {
                    assert_eq!(player.cursor, target);
                    return steps;
                }
                let prev = player.cursor;
                player.update(0., &Default::default(), budget);
                assert!(player.error.is_none(), "{:?}", player.error);
                steps += player.cursor.saturating_sub(prev);
            }
            panic!("failed to reach input {target}");
        };

        // Advance to 1200 and verify tiered coverage (anchor 0, sparse 256-stride, dense window).
        player.seek(1200).unwrap();
        advance_to(&mut player, 1200);
        let obs_1200 = player.observation().cloned().unwrap();
        assert!(obs_1200.ball.is_some());
        assert!(player.keyframes.entries.contains_key(&0));
        for sparse in [256, 512, 768, 1024] {
            assert!(
                player.keyframes.entries.contains_key(&sparse),
                "missing sparse keyframe {sparse}"
            );
        }
        assert!(player.keyframes.entries.contains_key(&1199));
        assert!(player.keyframes.entries.contains_key(&1200));
        assert!(player.keyframes.entries.len() <= KEYFRAME_MAX_ENTRIES);

        // Dense rewind (-1f and -10f) restores immediately with 0 replay steps!
        player.seek(1199).unwrap();
        assert!(!player.needs_update(), "expected instant dense hit at 1199");
        assert_eq!(player.cursor, 1199);
        assert_eq!(player.seek_target, None);
        let obs_1199 = player.observation().cloned().unwrap();

        player.seek(1190).unwrap();
        assert!(!player.needs_update(), "expected instant dense hit at 1190");
        assert_eq!(player.cursor, 1190);

        // Medium/sparse rewind to 900 must restore from a cached keyframe (> 0) without restarting.
        let startup_frames_before = player.startup_frames;
        player.seek(900).unwrap();
        assert!(
            player.cursor >= 768 && player.cursor <= 900,
            "expected cached restore near 900, got cursor {}",
            player.cursor
        );
        assert!(!player.starting);
        let delta_steps = advance_to(&mut player, 900);
        assert!(delta_steps <= KEYFRAME_SPARSE_STRIDE);
        assert_eq!(player.startup_frames, startup_frames_before);
        let obs_900 = player.observation().cloned().unwrap();

        // Forward re-seek back to 1200 reuses cached 1200 directly!
        player.seek(1200).unwrap();
        assert!(!player.needs_update(), "expected cached forward jump to 1200");
        assert_eq!(player.cursor, 1200);
        assert_eq!(player.observation(), Some(&obs_1200));

        // Edit frame 1180 (inside dense window): invalidates > 1180, keeps <= 1180,
        // restores 1180 directly, and replays only 20 frames to 1200!
        let mut frames = movie.frames().to_vec();
        frames[1180].keys.0 ^= Button::Up as u32;
        let edited = Recording::new(frames).unwrap();
        player.edit_movie(edited.clone(), 1180, 1200).unwrap();
        assert_eq!(player.cursor, 1180, "expected direct restore to first_change");
        assert!(
            player
                .keyframes
                .entries
                .keys()
                .all(|&frame| frame <= 1180)
        );
        let edit_steps = advance_to(&mut player, 1200);
        assert_eq!(edit_steps, 20);
        assert_eq!(player.startup_frames, startup_frames_before);
        let edited_obs_1200 = player.observation().cloned().unwrap();

        // Verify exact bit-for-bit parity against a fresh uncached replay from frame 0.
        let mut fresh = Player::new(pack, config)
            .with_gameplay_runtime(GameplayRuntime::Rules)
            .with_replay_skip_opening()
            .unwrap()
            .without_keyframe_cache();
        fresh.movie = Some(movie);
        fresh.restart(false).unwrap();
        while fresh.starting {
            fresh.advance(
                0.,
                budget,
                || Some(startup_dt),
                #[cfg(feature = "gui")]
                None::<fn(super::Step<'_>)>,
            );
        }
        fresh.seek(900).unwrap();
        advance_to(&mut fresh, 900);
        assert_eq!(fresh.observation(), Some(&obs_900));
        fresh.seek(1199).unwrap();
        advance_to(&mut fresh, 1199);
        assert_eq!(fresh.observation(), Some(&obs_1199));

        fresh.movie = Some(edited);
        fresh.restart(false).unwrap();
        while fresh.starting {
            fresh.advance(
                0.,
                budget,
                || Some(startup_dt),
                #[cfg(feature = "gui")]
                None::<fn(super::Step<'_>)>,
            );
        }
        fresh.seek(1200).unwrap();
        advance_to(&mut fresh, 1200);
        assert_eq!(fresh.observation(), Some(&edited_obs_1200));

        // Verify tiered pruning respects KEYFRAME_MAX_ENTRIES even over a huge synthetic horizon.
        let sample_ckpt = player
            .simulation
            .as_ref()
            .unwrap()
            .checkpoint()
            .unwrap();
        let mut cache = super::KeyframeCache::default();
        cache.insert(0, sample_ckpt.try_clone().unwrap(), true, 0);
        let horizon = 120_000usize;
        for f in (KEYFRAME_SPARSE_STRIDE..=horizon).step_by(KEYFRAME_SPARSE_STRIDE) {
            cache.insert(f, sample_ckpt.try_clone().unwrap(), false, horizon);
        }
        for f in (horizon - KEYFRAME_DENSE_RADIUS)..=horizon {
            cache.insert(f, sample_ckpt.try_clone().unwrap(), false, horizon);
        }
        cache.prune(horizon);
        assert!(cache.entries.len() <= KEYFRAME_MAX_ENTRIES);
        assert!(cache.entries.contains_key(&0), "anchor 0 must never be evicted");
        assert!(
            cache.entries.contains_key(&(horizon - 1)),
            "dense neighborhood must be preserved"
        );
        assert!(cache.entries.contains_key(&horizon));
    }
}
