//! Explicit BML+ callbacks and optional TASSupport startup, selected by callers.
//! Merely constructing a core Simulation enables none of these policies.
mod bootstrap;
#[doc(hidden)]
pub use {bootstrap::prepare_ball_explosions, play_minion::prepare as prepare_play_minion};
#[doc(hidden)]
pub mod events;
mod play_minion;
pub mod sr_timer;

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
use ballance_runtime::level::{FramePlan, Phase};
use ballance_runtime::rules::{Action, CounterEvent, LoadAction, Machine, State};
use events::EventHooks;
use serde::{Deserialize, Serialize};
use sr_timer::{SrTimer, SrTimerVersion, TimerEvent};
use std::{collections::BTreeMap, sync::Arc};
use virtools_runtime::{
    behavior::{BlockContext, BlockResult, FlowPoint},
    host::{Command, RuntimeContext},
    media::{PLAY_MINION, execute_play_minion},
};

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

pub struct BmlCompatibility {
    timer: SrTimer,
    phase: Option<LevelPhase>,
    events: Vec<GameEvent>,
    hooks: BTreeMap<String, Arc<EventHooks>>,
    native_events: BTreeMap<usize, Arc<EventHooks>>,
    selected_level: Option<u8>,
    auto_select_level: bool,
    desktop_level_entry: bool,
    desktop_menu: Option<FramePlan>,
    tas_startup: bool,
    font_atlas_registered: bool,
    tas_link_endpoint_registered: bool,
    ready: bool,
    tick: u64,
    load_at: Option<u64>,
    load_actions: Option<Vec<LoadAction>>,
    clock_reset_at: Option<u64>,
    restore_menu_movement_phase: bool,
    level_owner: Option<u32>,
    commands: Vec<Command>,
    physics_timer: Option<PhysicsTimer>,
    play_minion_mode: PlayMinionMode,
    suppressed_sound_calls: u64,
    rewritten_play_minion_nodes: usize,
    use_rules: bool,
    rules: Option<(Machine, String)>,
}
#[derive(Default)]
struct PhysicsTimer {
    start: Option<std::time::Instant>,
    pub elapsed: std::time::Duration,
}
impl BmlCompatibility {
    /// BML callback/timer emulation without automatic level selection.
    pub fn new(timer: SrTimerVersion) -> Self {
        Self {
            timer: SrTimer::new(timer),
            phase: None,
            events: vec![],
            hooks: BTreeMap::new(),
            native_events: BTreeMap::new(),
            selected_level: None,
            auto_select_level: false,
            desktop_level_entry: false,
            desktop_menu: None,
            tas_startup: false,
            font_atlas_registered: false,
            tas_link_endpoint_registered: false,
            ready: false,
            tick: 0,
            load_at: None,
            load_actions: None,
            clock_reset_at: None,
            restore_menu_movement_phase: false,
            level_owner: None,
            commands: vec![],
            physics_timer: None,
            play_minion_mode: PlayMinionMode::Original,
            suppressed_sound_calls: 0,
            rewritten_play_minion_nodes: 0,
            use_rules: false,
            rules: None,
        }
    }
    /// Use the Env_A TASSupport startup and the legacy ball explosion script edits.
    /// This constructor does not execute a frame or wait for an anchor.
    pub fn with_tas_startup(timer: SrTimerVersion, level: u8) -> Result<Self> {
        let mut hooks = Self::with_level_startup(timer, level)?;
        hooks.tas_startup = true;
        Ok(hooks)
    }
    /// Select a level through the authored menu's game-event hooks, without
    /// installing the legacy TAS physics-clock reset.
    pub fn with_level_startup(timer: SrTimerVersion, level: u8) -> Result<Self> {
        if !(1..=13).contains(&level) {
            return Err(Error("expected original level 1 through 13".into()));
        }
        let mut hooks = Self::new(timer);
        hooks.selected_level = Some(level);
        hooks.auto_select_level = true;
        Ok(hooks)
    }
    /// Keep the level binding for native scene assets while letting the
    /// authored menu handle the user's input and request level loads.
    pub fn with_manual_menu(mut self) -> Self {
        self.auto_select_level = false;
        self
    }
    /// Start gameplay with a selection supplied by the desktop player's menu.
    pub fn with_desktop_level_entry(timer: SrTimerVersion, level: u8) -> Result<Self> {
        let mut hooks = Self::with_level_startup(timer, level)?.with_manual_menu();
        hooks.desktop_level_entry = true;
        Ok(hooks)
    }
    pub fn desktop_menu(timer: SrTimerVersion) -> Self {
        let mut hooks = Self::new(timer);
        hooks.desktop_menu = Some(FramePlan {
            entry: "base".into(),
            scene: "Menu".into(),
            phases: Phase::ORDER,
        });
        hooks.use_rules = true;
        hooks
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
    /// Select the authored Virtools or native rules backend.
    pub fn with_gameplay_runtime(mut self, runtime: GameplayRuntime) -> Result<Self> {
        self.use_rules = runtime == GameplayRuntime::Rules;
        if self.use_rules && self.selected_level.is_none() && self.desktop_menu.is_none() {
            return Err(Error("level rules require a selected level".into()));
        }
        Ok(self)
    }
    pub fn rule_checkpoints(&self) -> Option<u32> {
        self.rules
            .as_ref()
            .map(|(machine, _)| machine.checkpoints())
    }
    pub fn suppressed_sound_calls(&self) -> u64 {
        self.suppressed_sound_calls
    }
    pub fn phase(&self) -> Option<LevelPhase> {
        self.phase
    }
    pub fn timer_state(&self) -> TimerState {
        TimerState {
            sr_api_ms: self.timer.api_millis(),
            sr_accumulated_ms: self.timer.accumulated_millis(),
            sr_running: self.timer.is_running(),
            external_elapsed_ms: None,
        }
    }

    fn apply_rule_event(&mut self, event: &str) {
        let (machine, _) = self.rules.as_mut().expect("prepared level rules");
        let actions = machine.signal(event).to_vec();
        self.phase = match machine.state() {
            State::Boot => None,
            State::Menu => Some(LevelPhase::Menu),
            State::Loading => Some(LevelPhase::Loading),
            State::Starting | State::Playing => Some(LevelPhase::Playing),
            State::Paused => Some(LevelPhase::Paused),
            State::Dead => Some(LevelPhase::Dead),
            State::Finished => Some(LevelPhase::Finished),
        };
        for action in actions {
            match action {
                Action::LoadSelectedLevel { frames, actions } => {
                    if self.auto_select_level && !self.ready {
                        self.load_at = Some(self.tick + u64::from(frames));
                        self.load_actions = Some(actions);
                    }
                }
                Action::ResetReplayClock { frames } => {
                    if self.tas_startup {
                        self.restore_menu_movement_phase |= !self.ready;
                        self.clock_reset_at = Some(self.tick + u64::from(frames));
                    }
                }
                Action::ReachInputAnchor => self.ready = true,
                Action::Counter { event } => self.timer.event(match event {
                    CounterEvent::StartLevel => TimerEvent::LevelStart,
                    CounterEvent::Pause => TimerEvent::PauseLevel,
                    CounterEvent::Resume => TimerEvent::UnpauseLevel,
                    CounterEvent::Enable => TimerEvent::CounterActive,
                    CounterEvent::Disable => TimerEvent::CounterInactive,
                }),
                Action::BeginCheckpoint => machine.begin_checkpoint(),
                Action::CommitCheckpoint => machine.commit_checkpoint(),
            }
        }
    }
}
impl SimulationHooks for BmlCompatibility {
    fn level_rules(&self) -> Option<(&FramePlan, &str)> {
        if let Some(menu) = &self.desktop_menu {
            return Some((menu, "builtin-desktop-menu-v1"));
        }
        self.rules
            .as_ref()
            .map(|(machine, hash)| (machine.frame(), hash.as_str()))
    }
    fn override_block(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        if self.play_minion_mode == PlayMinionMode::Intercept
            && (c.behavior.prototype, c.behavior.version)
                == (Some(PLAY_MINION.0), Some(PLAY_MINION.1))
        {
            let result = execute_play_minion(c, r, false)?;
            self.suppressed_sound_calls += 1;
            return Ok(Some(result));
        }
        Ok(None)
    }
    fn prepare_resources(&mut self, resources: &mut ResourcePack) -> Result<()> {
        if self.use_rules && resources.rule_assets_sha256().is_none() {
            return Err(Error(
                "rule execution requires a native scene archive".into(),
            ));
        }
        if self.tas_startup {
            prepare_ball_explosions(resources)?;
        }
        if self.play_minion_mode == PlayMinionMode::Rewrite {
            self.rewritten_play_minion_nodes = prepare_play_minion(resources)?;
        }
        if self.desktop_level_entry {
            let level = self
                .selected_level
                .ok_or_else(|| Error("missing desktop level selection".into()))?;
            crate::resources::player_hotfix::start_selected_level(resources, level)?;
        }
        if self.desktop_menu.is_some() {
            crate::resources::player_hotfix::redirect_menu_selection(resources)?;
        }
        if self.use_rules && self.desktop_menu.is_none() {
            let level = self
                .selected_level
                .ok_or_else(|| Error("level rules require a selected level".into()))?;
            self.rules = Some(resources.load_level_rules(level)?);
        }
        if self.use_rules {
            for entry in resources.entries() {
                let events = entry
                    .native_events
                    .as_ref()
                    .ok_or_else(|| Error("scene has no native event bindings".into()))?
                    .bind(&entry.scene)?;
                self.native_events
                    .insert(Arc::as_ptr(&entry.scene) as usize, Arc::new(events));
            }
        }
        Ok(())
    }
    fn commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }
    fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        self.register_tas_link_endpoint(r)?;
        let scene = r.scene.borrow();
        let source = &scene.resources[r.resource].source;
        let events = if self.use_rules {
            let id = Arc::as_ptr(source) as usize;
            self.native_events
                .get(&id)
                .cloned()
                .ok_or_else(|| Error("scene has no native event bindings".into()))?
        } else {
            Arc::new(EventHooks::bind(source)?)
        };
        drop(scene);
        if let Some(entry) = events.level_owner_entry {
            self.level_owner = Some(r.owner(entry)?);
            bootstrap::register_bml_on_load(r)?;
            events.register_level_event_blocks(r)?;
        }
        match r.resource.split('#').next() {
            Some("Gameplay") => EventHooks::register_gameplay_event_blocks(r)?,
            Some("Menu") if self.tas_startup => EventHooks::register_options_menu(r)?,
            Some("Levelinit") if self.tas_startup => EventHooks::register_level_loading_branch(r)?,
            Some("P_Extra_Life") => EventHooks::fix_extra_life_emitter_inputs(r)?,
            _ => (),
        }
        self.hooks.insert(r.resource.into(), events);
        Ok(())
    }
    fn trace_unbound_flow(&self) -> bool {
        !self.use_rules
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
                if event == "OnDesktopSelectLevel" && self.desktop_menu.is_some() {
                    let scene = r.scene.borrow();
                    let selection = scene
                        .find_global(b"CurrentLevel", 52)
                        .and_then(|id| scene.tables.get(&id))
                        .and_then(|table| {
                            let column =
                                table.columns.iter().position(|c| c.name == b"Level ID")?;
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
                    continue;
                }
                if event == "OnPreLoadLevel" && self.desktop_level_entry && !self.ready {
                    // Gameplay loading waits for the menu backdrop's unload
                    // acknowledgement. The desktop menu never instantiates it.
                    let owner = self
                        .level_owner
                        .ok_or_else(|| Error("game event handler has no level owner".into()))?;
                    self.commands
                        .push(bootstrap::send(b"Deleted_LoadID", owner));
                }
                if self.rules.is_some() {
                    self.apply_rule_event(event);
                } else {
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
                            if self.auto_select_level && !self.ready {
                                self.load_at = Some(self.tick + 2);
                            }
                        }
                        "OnPreLoadLevel" => {
                            self.phase = Some(LevelPhase::Loading);
                            if self.tas_startup {
                                self.restore_menu_movement_phase |= !self.ready;
                                self.clock_reset_at = Some(self.tick + 1);
                            }
                            self.ready = true;
                        }
                        "OnDead" | "OnGameOver" => self.phase = Some(LevelPhase::Dead),
                        "OnLevelFinish" => self.phase = Some(LevelPhase::Finished),
                        _ => (),
                    }
                }
                self.events.push(GameEvent {
                    name: event.into(),
                    data: format!("{}:{point:?}", r.resource),
                });
            }
        }
        Ok(())
    }
    fn before_scripts(&mut self, frame: FrameContext<'_>) -> Result<()> {
        if self.tas_startup && !self.font_atlas_registered && self.level_owner.is_some() {
            // BML PreProcess calls ImGui_ImplCK2_NewFrame before the
            // Screen Modes graph can allocate its owned row parameters.
            // BMLPlus.dll 0x100ded46 registers the font atlas as CKTexture.
            frame
                .scene
                .borrow_mut()
                .create(31, b"ImGuiFonts".to_vec(), "base", false)?;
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
    fn observe(&mut self, observation: &mut Observation) -> Result<()> {
        if let Some(level) = observation.world.as_mut().and_then(|w| w.level.as_mut()) {
            level.phase = self.phase;
        }
        observation.events.extend(std::mem::take(&mut self.events));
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
    if !simulation.hooks().tas_startup {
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
