//! Explicit BML+ callbacks and optional TASSupport startup, selected by callers.
//! Merely constructing a core Simulation enables none of these policies.
mod bootstrap;
#[doc(hidden)]
pub use {bootstrap::prepare_ball_explosions, play_minion::prepare as prepare_play_minion};
#[doc(hidden)]
pub mod events;
mod play_minion;
mod search;
pub mod sr_timer;
pub use sr_timer::SrTimerVersion as BmlVersion;
pub use ballance_runtime::ReplayFixes;

pub use search::{FrameEventFlags, SearchTracker};

use crate::{
    Error, Result, Simulation,
    error::physics_error,
    input::InputFrame,
    observation::{GameEvent, LevelPhase, Observation},
    physics::DeltaTime,
    resources::ResourcePack,
    runtime::GameplayRuntime,
    simulation::{FrameContext, SimulationHooks},
};
use ballance_host::{
    action::play_sound_instance,
    action::{BlockContext, BlockResult, FlowPoint},
    binding::Effect,
    host::{Command, RuntimeContext},
};
use events::{EventHooks, ScriptEdits};
use serde::{Deserialize, Serialize};
use sr_timer::{SrTimer, SrTimerVersion, TimerEvent};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimerState {
    pub sr_api_ms: f32,
    pub sr_accumulated_ms: f64,
    pub sr_running: bool,
    pub external_elapsed_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayMinionMode {
    #[default]
    Original,
    Intercept,
    Rewrite,
}

/// Mutually exclusive startup and menu policy for `BmlCompatibility`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupPolicy {
    /// Leave menu and level selection to caller/scene inputs.
    Manual { expected_level: Option<u8> },
    /// Desktop player standalone menu; delegates level selection back to the host.
    DesktopMenu,
    /// Desktop player direct level entry from the external menu.
    DesktopLevelEntry { level: u8 },
    /// Automatically enter a stock level via the authored menu without Env_A clock reset.
    AutoLevel { level: u8 },
    /// Env_A TASSupport startup with ball explosion edits and physics-clock reset handoff.
    TasEnvA { level: u8 },
}

impl Default for StartupPolicy {
    fn default() -> Self {
        Self::Manual {
            expected_level: None,
        }
    }
}

impl StartupPolicy {
    pub const fn level(self) -> Option<u8> {
        match self {
            Self::Manual { expected_level } => expected_level,
            Self::DesktopMenu => None,
            Self::DesktopLevelEntry { level }
            | Self::AutoLevel { level }
            | Self::TasEnvA { level } => Some(level),
        }
    }

    pub const fn auto_select_level(self) -> bool {
        matches!(self, Self::AutoLevel { .. } | Self::TasEnvA { .. })
    }

    pub const fn is_tas_startup(self) -> bool {
        matches!(self, Self::TasEnvA { .. })
    }

    pub const fn is_desktop_menu(self) -> bool {
        matches!(self, Self::DesktopMenu)
    }

    pub const fn is_desktop_level_entry(self) -> bool {
        matches!(self, Self::DesktopLevelEntry { .. })
    }

    fn validate_level(level: u8) -> Result<u8> {
        if !(1..=13).contains(&level) {
            return Err(Error("expected original level 1 through 13".into()));
        }
        Ok(level)
    }
}

#[derive(Clone)]
pub struct BmlCompatibility {
    timer: SrTimer,
    fixes: ReplayFixes,
    phase: Option<LevelPhase>,
    events: Vec<GameEvent>,
    hooks: BTreeMap<String, Arc<EventHooks>>,
    event_bindings: BTreeMap<usize, Arc<EventHooks>>,
    startup: StartupPolicy,
    expected_runtime: Option<GameplayRuntime>,
    native: bool,
    font_atlas_registered: bool,
    tas_link_endpoint_registered: bool,
    edits: ScriptEdits,
    ready: bool,
    tick: u64,
    load_at: Option<u64>,
    clock_reset_at: Option<u64>,
    restore_menu_movement_phase: bool,
    level_owner: Option<u32>,
    commands: Vec<Command>,
    physics_timer: Option<PhysicsTimer>,
    play_minion_mode: PlayMinionMode,
    suppressed_sound_calls: u64,
    rewritten_play_minion_nodes: usize,
    checkpoint_pending: bool,
    checkpoints: u32,
}
#[derive(Clone, Default)]
struct PhysicsTimer {
    start: Option<std::time::Instant>,
    pub elapsed: std::time::Duration,
}
impl BmlVersion {
    /// Defaults for the headless TAS tools. The 0.3.14 verification build
    /// clears obsolete input-force handles. Plain retail can be selected by
    /// explicitly disabling that fix. The legacy 0.3.4 preset is unchanged.
    pub fn default_fixes(self, runtime: GameplayRuntime) -> ReplayFixes {
        ReplayFixes {
            release_held_forces: self == Self::BmlPlusA6300084 && runtime == GameplayRuntime::Rules,
            lossless_turns_264: false,
        }
    }

    /// Resolve process-level defaults once, never during a frame or restore.
    pub fn fixes_from_env(self, runtime: GameplayRuntime) -> Result<ReplayFixes> {
        fn flag(name: &str, default: bool) -> Result<bool> {
            match std::env::var(name).as_deref() {
                Ok("0") => Ok(false),
                Ok("1") => Ok(true),
                Err(std::env::VarError::NotPresent) => Ok(default),
                _ => Err(Error(format!("{name} must be 0 or 1"))),
            }
        }
        let defaults = self.default_fixes(runtime);
        Ok(ReplayFixes {
            release_held_forces: flag("BALLANCE_RELEASE_HELD_FORCES", defaults.release_held_forces)?,
            lossless_turns_264: flag("BALLANCE_LOSSLESS_TURN", defaults.lossless_turns_264)?,
        })
    }

    /// Mirror the public GetHSScore call. In 0.3.14 LevelFinish leaves
    /// the active level before the score animation consumes its energy.
    /// Final settlement still uses energy, lives and the level bonus.
    pub fn hs_api_score(self, phase: Option<LevelPhase>, points: i32, lives: i32) -> i32 {
        if self == Self::BmlPlusA6300084
            && !matches!(
                phase,
                Some(LevelPhase::Playing | LevelPhase::Paused | LevelPhase::Dead)
            )
        {
            return 0;
        }
        i32::try_from(i64::from(points) + 200 * i64::from(lives)).unwrap_or(0)
    }
}

impl BmlCompatibility {
    /// Specify both native playback options without mutating the environment.
    pub fn with_replay_fixes(mut self, fixes: ReplayFixes) -> Self {
        self.fixes = fixes;
        self
    }

    pub fn replay_fixes(&self) -> ReplayFixes {
        self.fixes
    }

    /// Loader revision selected for both callbacks and scene registration.
    pub fn version(&self) -> BmlVersion {
        self.timer.version()
    }

    /// BML callback/timer emulation without automatic level selection.
    pub fn new(timer: SrTimerVersion) -> Self {
        Self::with_startup_policy(timer, StartupPolicy::default())
    }

    /// Construct with an explicit startup policy.
    pub fn with_startup_policy(timer: SrTimerVersion, startup: StartupPolicy) -> Self {
        Self {
            timer: SrTimer::new(timer),
            fixes: ReplayFixes::default(),
            phase: None,
            events: vec![],
            hooks: BTreeMap::new(),
            event_bindings: BTreeMap::new(),
            startup,
            expected_runtime: None,
            native: startup.is_desktop_menu(),
            font_atlas_registered: false,
            tas_link_endpoint_registered: false,
            edits: ScriptEdits::default(),
            ready: false,
            tick: 0,
            load_at: None,
            clock_reset_at: None,
            restore_menu_movement_phase: false,
            level_owner: None,
            commands: vec![],
            physics_timer: None,
            play_minion_mode: PlayMinionMode::Original,
            suppressed_sound_calls: 0,
            rewritten_play_minion_nodes: 0,
            checkpoint_pending: false,
            checkpoints: 0,
        }
    }

    /// Use the Env_A TASSupport startup and the legacy ball explosion script edits.
    /// This constructor does not execute a frame or wait for an anchor.
    pub fn with_tas_startup(timer: SrTimerVersion, level: u8) -> Result<Self> {
        let level = StartupPolicy::validate_level(level)?;
        Ok(Self::with_startup_policy(
            timer,
            StartupPolicy::TasEnvA { level },
        ))
    }
    /// Select a level through the authored menu's game-event hooks, without
    /// installing the legacy TAS physics-clock reset.
    pub fn with_level_startup(timer: SrTimerVersion, level: u8) -> Result<Self> {
        let level = StartupPolicy::validate_level(level)?;
        Ok(Self::with_startup_policy(
            timer,
            StartupPolicy::AutoLevel { level },
        ))
    }
    /// Keep the level binding for native scene assets while letting the
    /// authored menu handle the user's input and request level loads.
    pub fn with_manual_menu(mut self) -> Self {
        self.startup = StartupPolicy::Manual {
            expected_level: self.startup.level(),
        };
        self
    }
    /// Start gameplay with a selection supplied by the desktop player's menu.
    pub fn with_desktop_level_entry(timer: SrTimerVersion, level: u8) -> Result<Self> {
        let level = StartupPolicy::validate_level(level)?;
        Ok(Self::with_startup_policy(
            timer,
            StartupPolicy::DesktopLevelEntry { level },
        ))
    }
    pub fn desktop_menu(timer: SrTimerVersion) -> Self {
        Self::with_startup_policy(timer, StartupPolicy::DesktopMenu)
    }
    pub fn startup_policy(&self) -> StartupPolicy {
        self.startup
    }
    pub fn with_physics_timing(mut self) -> Self {
        self.physics_timer = Some(PhysicsTimer::default());
        self
    }
    pub fn physics_elapsed(&self) -> std::time::Duration {
        self.physics_timer
            .as_ref()
            .map_or(Default::default(), |timer| timer.elapsed)
    }
    pub fn ready(&self) -> bool {
        self.ready
    }
    /// Suppress transient PlayMinion transports for headless diagnostics.
    /// Script ports, parameter reads and WavePlay timing are retained.
    pub fn with_suppressed_sound_instances(self, enabled: bool) -> Self {
        self.with_play_minion_mode(if enabled {
            PlayMinionMode::Intercept
        } else {
            PlayMinionMode::Original
        })
    }
    /// Select original execution, interception, or pre-load graph pruning.
    /// The rewrite only removes nodes whose control and parameter shape is safe.
    pub fn with_play_minion_mode(mut self, mode: PlayMinionMode) -> Self {
        self.play_minion_mode = mode;
        self
    }
    pub fn rewritten_play_minion_nodes(&self) -> usize {
        self.rewritten_play_minion_nodes
    }
    /// Optionally enforce the expected gameplay backend for the supplied scene assets.
    pub fn with_gameplay_runtime(mut self, runtime: GameplayRuntime) -> Result<Self> {
        self.expected_runtime = Some(runtime);
        self.native = runtime == GameplayRuntime::Rules;
        if self.native && self.startup.level().is_none() && !self.startup.is_desktop_menu() {
            return Err(Error("native gameplay requires a selected level".into()));
        }
        Ok(self)
    }

    /// Produce an allocation-free `SearchTracker` once startup has reached the
    /// recording anchor on a native simulation.
    pub fn to_search_tracker(&self) -> Result<SearchTracker> {
        if !self.native {
            return Err(Error(
                "SearchTracker requires the native ballance-runtime backend".into(),
            ));
        }
        if !self.ready || self.load_at.is_some() || self.restore_menu_movement_phase {
            return Err(Error(
                "cannot hand off to SearchTracker before TAS startup reaches the anchor".into(),
            ));
        }
        if let Some(reset_tick) = self.clock_reset_at
            && reset_tick != self.tick
        {
            return Err(Error(
                "unexpected pending physics-clock reset offset during SearchTracker handoff".into(),
            ));
        }
        Ok(SearchTracker::from_bootstrap(
            self.timer,
            self.edits,
            self.phase,
            self.checkpoints,
            self.checkpoint_pending,
            self.startup.is_tas_startup(),
            self.tas_link_endpoint_registered,
            self.clock_reset_at.is_some(),
        ))
    }
    pub fn checkpoints(&self) -> u32 {
        self.checkpoints
    }
    pub fn suppressed_sound_calls(&self) -> u64 {
        self.suppressed_sound_calls
    }
    pub fn phase(&self) -> Option<LevelPhase> {
        self.phase
    }
    pub fn hs_api_score(&self, points: i32, lives: i32) -> i32 {
        self.version().hs_api_score(self.phase, points, lives)
    }

    pub fn timer_state(&self) -> TimerState {
        TimerState {
            sr_api_ms: self.timer.api_millis(),
            sr_accumulated_ms: self.timer.accumulated_millis(),
            sr_running: self.timer.is_running(),
            external_elapsed_ms: None,
        }
    }
}
impl BmlCompatibility {
    fn publish_game_event(
        &mut self,
        event: &str,
        point: FlowPoint,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        if event == "OnDesktopSelectLevel" && self.startup.is_desktop_menu() {
            let scene = r.scene.borrow();
            let selection = scene
                .find_global(b"CurrentLevel", 52)
                .and_then(|id| scene.tables.get(&id))
                .and_then(|table| {
                    let column = table.columns.iter().position(|c| c.name == b"Level ID")?;
                    table
                        .cell_value(0, column as i32, r.parameters)
                        .ok()
                        .flatten()
                })
                .ok_or_else(|| Error("missing menu level selection".into()))?
                .as_int()?;
            self.events.push(GameEvent {
                name: event.into(),
                data: selection.to_string(),
            });
            return Ok(());
        }
        if event == "OnPreLoadLevel" && self.startup.is_desktop_level_entry() && !self.ready {
            // Gameplay loading waits for the menu backdrop's unload
            // acknowledgement. The desktop menu never instantiates it.
            let owner = self
                .level_owner
                .ok_or_else(|| Error("game event handler has no level owner".into()))?;
            self.commands
                .push(bootstrap::send(b"Deleted_LoadID", owner));
        }
        match event {
            "OnStartLevel" => {
                self.phase = Some(LevelPhase::Playing);
                self.timer.event(TimerEvent::LevelStart);
            }
            "OnPauseLevel" => {
                self.phase = Some(LevelPhase::Paused);
                self.timer.event(TimerEvent::PauseLevel);
            }
            "OnUnpauseLevel" => {
                self.phase = Some(LevelPhase::Playing);
                self.timer.event(TimerEvent::UnpauseLevel);
            }
            "OnCounterActive" => self.timer.event(TimerEvent::CounterActive),
            "OnCounterInactive" => self.timer.event(TimerEvent::CounterInactive),
            "OnPostStartMenu" => {
                self.phase = Some(LevelPhase::Menu);
                if self.startup.auto_select_level() && !self.ready {
                    self.load_at = Some(self.tick + 2);
                }
            }
            "OnPreLoadLevel" => {
                self.phase = Some(LevelPhase::Loading);
                if self.startup.is_tas_startup() {
                    self.restore_menu_movement_phase |= !self.ready;
                    self.clock_reset_at = Some(self.tick + 1);
                }
                self.ready = true;
            }
            "OnDead" | "OnGameOver" => self.phase = Some(LevelPhase::Dead),
            "OnLevelFinish" => self.phase = Some(LevelPhase::Finished),
            "OnPreCheckpointReached" => self.checkpoint_pending = true,
            "OnPostCheckpointReached" if std::mem::take(&mut self.checkpoint_pending) => {
                self.checkpoints += 1;
            }
            _ => (),
        }
        self.events.push(GameEvent {
            name: event.into(),
            data: format!("{}:{point:?}", r.resource),
        });
        Ok(())
    }
}
impl SimulationHooks for BmlCompatibility {
    fn configure_runtime(
        &self,
        runtime: &mut crate::simulation::RuntimeState,
        settings: &mut std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        runtime.set_replay_fixes(self.fixes)?;
        settings.insert("bml_version".into(), self.version().release().into());
        settings.insert("release_held_forces".into(), self.fixes.release_held_forces.to_string());
        settings.insert("lossless_turns_264".into(), self.fixes.lossless_turns_264.to_string());
        Ok(())
    }

    fn has_commands(&self) -> bool {
        !self.commands.is_empty()
    }

    fn allow_sound_instance(&mut self) -> bool {
        if self.play_minion_mode == PlayMinionMode::Intercept {
            self.suppressed_sound_calls += 1;
            false
        } else {
            true
        }
    }
    fn override_block(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        if self.play_minion_mode == PlayMinionMode::Intercept {
            if c.effect() != Some(Effect::PlaySoundInstance) {
                return Ok(None);
            }
            let result = play_sound_instance(c, r, false)?;
            self.suppressed_sound_calls += 1;
            return Ok(Some(result));
        }
        Ok(None)
    }
    fn prepare_resources(&mut self, resources: &mut ResourcePack) -> Result<()> {
        let pack_is_native = resources.native_sha256().is_some();
        if let Some(expected) = self.expected_runtime {
            if (expected == GameplayRuntime::Rules) != pack_is_native {
                return Err(Error("gameplay backend and scene archive disagree".into()));
            }
        }
        self.native = pack_is_native;
        if self.startup.is_tas_startup() {
            prepare_ball_explosions(resources)?;
        }
        if self.play_minion_mode == PlayMinionMode::Rewrite {
            self.rewritten_play_minion_nodes = prepare_play_minion(resources)?;
        }
        if self.startup.is_desktop_level_entry() {
            let level = self
                .startup
                .level()
                .ok_or_else(|| Error("missing desktop level selection".into()))?;
            crate::resources::player_hotfix::start_selected_level(resources, level)?;
        }
        if self.startup.is_desktop_menu() && !self.native {
            crate::resources::player_hotfix::redirect_menu_selection(resources)?;
        }
        if self.native && !self.startup.is_desktop_menu() {
            let level = self
                .startup
                .level()
                .ok_or_else(|| Error("native gameplay requires a selected level".into()))?;
            resources.resource(&format!("Level_{level:02}"))?;
        }
        self.event_bindings.clear();
        for entry in resources.entries() {
            let mut bindings = entry.event_hooks()?;
            if self.startup.is_desktop_menu() && !self.native && entry.namespace == "Menu" {
                for point in
                    crate::resources::player_hotfix::desktop_level_selection(entry.scene())?
                {
                    bindings
                        .points
                        .entry(point)
                        .or_default()
                        .push("OnDesktopSelectLevel".into());
                }
            }
            self.event_bindings
                .insert(Arc::as_ptr(entry.scene()) as usize, Arc::new(bindings));
        }
        Ok(())
    }
    fn commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }
    fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        let modern = self.version() == BmlVersion::BmlPlusA6300084;
        self.register_tas_link_endpoint(r)?;
        let scene = r.scene.borrow();
        let source = &scene.resources[r.resource].source;
        let events = self
            .event_bindings
            .get(&(Arc::as_ptr(source) as usize))
            .cloned()
            .ok_or_else(|| Error("scene has no game event bindings".into()))?;
        drop(scene);
        if let Some(entry) = events.level_owner_entry {
            let scene = r.scene.borrow();
            let resource = &scene.resources[r.resource];
            let owner = resource
                .source
                .owners
                .iter()
                .find(|(_, o)| o.scripts.contains(&entry))
                .ok_or_else(|| Error("missing level event owner".into()))?;
            self.level_owner = Some(resource.mapping[*owner.0 as usize]);
            drop(scene);
            bootstrap::register_bml_on_load(r, modern)?;
            events.register_level_event_blocks(r, modern)?;
        }
        self.edits
            .after_load(r, modern, self.startup.is_tas_startup())?;
        self.hooks.insert(r.resource.into(), events);
        Ok(())
    }
    fn trace_unbound_flow(&self) -> bool {
        !self.native
    }
    fn select_menu_level(&mut self, level: i32) -> bool {
        if self.startup.is_desktop_menu() {
            self.events.push(GameEvent {
                name: "OnDesktopSelectLevel".into(),
                data: level.to_string(),
            });
        }
        self.startup.is_desktop_menu()
    }

    fn level_event(
        &mut self,
        event: ballance_host::host::LevelEvent,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        // Archived BML observations include the original game's location in their
        // diagnostic payload. Preserve that public trace format at the BML boundary.
        use ballance_host::host::LevelEvent::*;
        let (name, location) = match event {
            PreStartMenu => ("OnPreStartMenu", FlowPoint::Link(4659)),
            PostStartMenu => (
                "OnPostStartMenu",
                FlowPoint::Output {
                    node: 3617,
                    slot: 0,
                },
            ),
            PreLoad => ("OnPreLoadLevel", FlowPoint::Link(4679)),
            PostLoad => (
                "OnPostLoadLevel",
                FlowPoint::Output {
                    node: 3540,
                    slot: 0,
                },
            ),
            Start => (
                "OnStartLevel",
                FlowPoint::Output {
                    node: 4588,
                    slot: 0,
                },
            ),
            Pause => (
                "OnPauseLevel",
                FlowPoint::Output {
                    node: 3039,
                    slot: 0,
                },
            ),
            Resume => (
                "OnUnpauseLevel",
                FlowPoint::Output {
                    node: 2363,
                    slot: 0,
                },
            ),
            Dead => (
                "OnDead",
                FlowPoint::Output {
                    node: 4165,
                    slot: 0,
                },
            ),
            Quit => ("OnExitGame", FlowPoint::Link(4642)),
            PreReset => ("OnPreResetLevel", FlowPoint::Link(3475)),
            PostReset => (
                "OnPostResetLevel",
                FlowPoint::Output {
                    node: 3049,
                    slot: 0,
                },
            ),
            PreExit => ("OnPreExitLevel", FlowPoint::Link(4667)),
            PostExit => ("OnPostExitLevel", FlowPoint::Link(4688)),
            PreNext => ("OnPreNextLevel", FlowPoint::Link(4657)),
            PostNext => ("OnPostNextLevel", FlowPoint::Link(4658)),
            PreEnd => ("OnPreEndLevel", FlowPoint::Link(4653)),
            EndMenu => (
                "OnPostEndLevel",
                FlowPoint::Output {
                    node: 3913,
                    slot: 0,
                },
            ),
            HighScore => (
                "OnPostEndLevel",
                FlowPoint::Output {
                    node: 3906,
                    slot: 0,
                },
            ),
            CounterActive => ("OnCounterActive", FlowPoint::Link(4959)),
            CounterInactive => ("OnCounterInactive", FlowPoint::Link(4957)),
            CheckpointReached => ("OnPreCheckpointReached", FlowPoint::Link(5912)),
            CheckpointReady => (
                "OnPostCheckpointReached",
                FlowPoint::Output {
                    node: 5249,
                    slot: 0,
                },
            ),
            FinishReached => ("OnLevelFinish", FlowPoint::Link(5901)),
            GameOver => ("OnGameOver", FlowPoint::Link(5903)),
        };
        self.publish_game_event(name, location, r)
    }
    fn flow(&mut self, point: FlowPoint, r: &RuntimeContext<'_>) -> Result<()> {
        if let Some(events) = self
            .hooks
            .get(r.resource)
            .and_then(|h| h.points.get(&point))
            .cloned()
        {
            for event in events {
                let event = event.as_str();
                self.publish_game_event(event, point, r)?;
            }
        }
        Ok(())
    }
    fn before_scripts(&mut self, frame: FrameContext<'_>) -> Result<()> {
        self.events.clear();
        self.edits.flush(&frame)?;
        if self.startup.is_tas_startup()
            && !self.font_atlas_registered
            && self.level_owner.is_some()
        {
            // BML PreProcess calls ImGui_ImplCK2_NewFrame before the
            // Screen Modes graph can allocate its owned row parameters.
            // BMLPlus.dll 0x100ded46 registers the font atlas as CKTexture.
            let atlas = match self.version() {
                BmlVersion::BmlPlus034 => b"ImGuiFonts".as_slice(),
                BmlVersion::BmlPlusA6300084 => b"ImGuiDynamicTexture".as_slice(),
            };
            frame
                .scene
                .borrow_mut()
                .create(31, atlas.to_vec(), "base", false)?;
            self.font_atlas_registered = true;
        }
        Ok(())
    }
    fn before_physics(&mut self, _frame: FrameContext<'_>) -> Result<()> {
        if let Some(timer) = &mut self.physics_timer {
            timer.start = Some(std::time::Instant::now());
            timer.elapsed = std::time::Duration::ZERO;
        }
        Ok(())
    }
    fn after_physics(&mut self, frame: FrameContext<'_>) -> Result<()> {
        if let Some(timer) = &mut self.physics_timer {
            timer.elapsed = timer
                .start
                .take()
                .map_or(std::time::Duration::ZERO, |start| start.elapsed());
        }
        let delta = DeltaTime::from_millis(frame.input.delta_millis()).map_err(physics_error)?;
        self.plugin_process(frame)?;
        self.timer.on_hud_process(delta);
        Ok(())
    }
    fn finish_frame(
        &mut self,
        _frame: u64,
        output: &mut crate::observation::FrameOutput,
    ) -> Result<()> {
        output.phase = self.phase;
        std::mem::swap(&mut self.events, &mut output.events);
        Ok(())
    }
}

/// Construct an empty pre-recording input from the host frame interval.
pub fn startup_input(elapsed: std::time::Duration) -> InputFrame {
    // Env_A's CKTimeManager clamps the pre-recording delta to 1–1000 ms,
    // as observed in the original world captures. Movie input bypasses it.
    let millis = (elapsed.as_secs_f32() * 1000.).clamp(1., 1000.);
    InputFrame {
        delta: DeltaTime::from_millis(millis).unwrap(),
        state: Default::default(),
    }
}

/// Caller-side startup. Each provided input is explicitly consumed by `step`,
/// and its observation is delivered to the sink, including the anchor frame.
/// No first movie input is borrowed as an implicit startup timestep. The next
/// input after success is the first recorded playback frame.
pub fn advance_to_tas_start(
    simulation: &mut Simulation<BmlCompatibility>,
    inputs: impl IntoIterator<Item = InputFrame>,
    mut sink: impl FnMut(&Observation),
) -> Result<u64> {
    if !simulation.hooks().startup.is_tas_startup() {
        return Err(Error("TAS startup was not selected".into()));
    }
    let mut frames = 0;
    if simulation.hooks().ready() {
        return Ok(frames);
    }
    for input in inputs {
        let observation = simulation.step(&input)?;
        frames += 1;
        sink(observation);
        if simulation.hooks().ready() {
            return Ok(frames);
        }
    }
    Err(Error(format!(
        "TAS anchor not reached after {frames} caller-provided startup frames"
    )))
}
