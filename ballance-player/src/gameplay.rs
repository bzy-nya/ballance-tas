//! Live game input sampling and fixed-step simulation.
use crate::player_language::Language;
use ballance_client::gui::replay::{AudioCapture, UpdateTimings};
use ballance_core::{
    Result, Simulation, SimulationConfig,
    input::{InputFrame, InputState},
    physics::DeltaTime,
    resources::ResourcePack,
    runtime::GameplayRuntime,
    tas_support::{BmlCompatibility, sr_timer::SrTimerVersion},
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    Original,
    Menu,
    Level,
}

pub(crate) struct Gameplay {
    pub pack: ResourcePack,
    pub simulation: Simulation<BmlCompatibility>,
    pub entry: Entry,
    pub cursor: usize,
    pub error: Option<String>,
    pub audio: AudioCapture,
    pub timings: UpdateTimings,
    pub level_selection: Option<u8>,
    pub next_level: Option<u8>,
    pub return_to_menu: bool,
    transitioning_level: bool,
    config: SimulationConfig,
    runtime: GameplayRuntime,
    level: u8,
    credit_ms: f64,
    pending: InputState,
    hud_visible: bool,
}

// A display tick at 120 Hz is rarely *exactly* one simulation step. A
// strict floor can alternate 0 and 2 even when the display never missed a
// refresh. Prefer the observed cadence inside a small hysteresis band. Keep
// the signed remainder so drift, lower refresh rates and real stalls are paid
// for on subsequent updates, without changing the engine's fixed delta.
fn steps_due(credit_ms: f64, elapsed_ms: f64, step_ms: f64, sync: bool) -> usize {
    let steps = credit_ms / step_ms;
    if !sync {
        return steps.floor() as usize;
    }
    let cadence = (elapsed_ms / step_ms).round();
    if (steps - cadence).abs() <= 0.75 {
        cadence as usize
    } else {
        steps.round() as usize
    }
}

impl Gameplay {
    pub const TICKS_PER_SECOND: u32 = 120;

    pub fn needs_interpolation(cadence_hz: Option<f64>) -> bool {
        let Some(hz) = cadence_hz else { return true };
        let ticks = f64::from(Self::TICKS_PER_SECOND) / hz;
        // Allow millihertz rounding, but keep e.g. 59.94 Hz fractional.
        ticks.round() < 1. || (ticks - ticks.round()).abs() > 0.0001
    }

    pub fn new(
        pack: ResourcePack,
        config: SimulationConfig,
        runtime: GameplayRuntime,
        entry: Entry,
        level: u8,
    ) -> Result<Self> {
        let timer = SrTimerVersion::BmlPlusA6300084;
        let hooks = match entry {
            Entry::Original => {
                BmlCompatibility::with_level_startup(timer, level)?.with_manual_menu()
            }
            Entry::Menu => BmlCompatibility::desktop_menu(timer),
            Entry::Level => BmlCompatibility::with_desktop_level_entry(timer, level)?,
        }
        .with_gameplay_runtime(runtime)?
        .with_physics_timing();
        let simulation = Simulation::with_hooks(pack.clone(), config.clone(), hooks)?;
        Ok(Self {
            pack,
            simulation,
            entry,
            cursor: 0,
            error: None,
            audio: Default::default(),
            timings: Default::default(),
            level_selection: None,
            next_level: None,
            return_to_menu: false,
            transitioning_level: false,
            config,
            runtime,
            level,
            credit_ms: 0.,
            pending: Default::default(),
            hud_visible: false,
        })
    }

    pub fn restart(&mut self) -> Result<()> {
        *self = Self::new(
            self.pack.clone(),
            self.config.clone(),
            self.runtime,
            self.entry,
            self.level,
        )?;
        Ok(())
    }

    pub fn set_language(
        &mut self,
        language: Language,
        assets: Option<&std::path::Path>,
    ) -> Result<()> {
        language.apply_in_menu(self.simulation.runtime_state_mut())?;
        language.apply_at_startup(&mut self.config, assets);
        Ok(())
    }

    pub fn set_database_tables(
        &mut self,
        tables: std::sync::Arc<
            std::collections::BTreeMap<Vec<u8>, ballance_host::assets::table::Table>,
        >,
    ) {
        self.config.system.database_tables = Some(tables);
    }

    pub fn timer_millis(&self) -> Option<f64> {
        self.hud_visible
            .then(|| self.simulation.hooks().timer_state().sr_accumulated_ms)
    }

    pub fn exit_requested(&self) -> bool {
        self.simulation
            .runtime_state()
            .scene()
            .borrow()
            .exit_requested()
    }

    pub fn needs_update(&self) -> bool {
        self.error.is_none()
            && !self.exit_requested()
            && !self.return_to_menu
            && !self.transitioning_level
    }

    pub fn tick_fraction(&self) -> f32 {
        (self.credit_ms * f64::from(Self::TICKS_PER_SECOND) / 1000.).clamp(0., 1.) as f32
    }

    pub fn update(
        &mut self,
        host_delta: Duration,
        manual: &InputState,
        budget: Duration,
        align_to_refresh: bool,
    ) {
        self.timings = Default::default();
        if !self.needs_update() {
            return;
        }

        let elapsed_ms = host_delta.as_secs_f64() * 1000.;
        self.credit_ms = (self.credit_ms + elapsed_ms).min(50.);
        self.pending.keyboard.held = manual.keyboard.held;
        for i in 0..4 {
            self.pending.keyboard.released[i] |= manual.keyboard.released[i];
        }
        self.pending.mouse.buttons = manual.mouse.buttons;
        self.pending.mouse.released_buttons |= manual.mouse.released_buttons;
        self.pending.mouse.absolute_position = manual.mouse.absolute_position;
        for i in 0..2 {
            self.pending.mouse.relative_motion[i] += manual.mouse.relative_motion[i];
        }
        self.pending.mouse.wheel += manual.mouse.wheel;
        self.pending.joysticks.clone_from(&manual.joysticks);

        let begin = Instant::now();
        let delta = DeltaTime::from_hz(Self::TICKS_PER_SECOND as f32).unwrap();
        let millis = f64::from(delta.millis());
        let due = steps_due(self.credit_ms, elapsed_ms, millis, align_to_refresh);
        for _ in 0..due {
            if begin.elapsed() >= budget {
                break;
            }
            self.credit_ms -= millis;
            let input = InputFrame {
                delta,
                state: self.pending.clone(),
            };
            let step = Instant::now();
            let result = self.simulation.step(&input).map(|observation| {
                for event in &observation.events {
                    match event.name.as_str() {
                        "OnPreLoadLevel" | "OnPostStartMenu" => self.hud_visible = false,
                        "OnStartLevel" => self.hud_visible = true,
                        "OnPostExitLevel" => {
                            self.hud_visible = false;
                            self.return_to_menu |= self.entry == Entry::Level;
                        }
                        "OnPreNextLevel" if self.entry == Entry::Level => {
                            self.hud_visible = false;
                            self.next_level = Some(self.level.saturating_add(1));
                            self.transitioning_level = true;
                        }
                        "OnDesktopSelectLevel"
                            if self.entry == Entry::Menu && self.level_selection.is_none() =>
                        {
                            self.level_selection = event.data.parse().ok();
                        }
                        _ => {}
                    }
                }
            });
            self.timings.record_step(
                Some(self.cursor),
                step.elapsed(),
                self.simulation.hooks().physics_elapsed(),
            );
            if let Err(error) = result {
                self.error = Some(format!("Input frame {}: {error}", self.cursor));
                self.audio.mute();
                self.credit_ms = 0.;
                self.pending = Default::default();
                break;
            }
            self.cursor += 1;
            let audio_started = Instant::now();
            self.audio.observe_scene(
                &self.simulation.runtime_state().scene().borrow(),
                delta.millis(),
                true,
            );
            self.timings.record_audio(audio_started.elapsed());
            self.pending.keyboard.released = [0; 4];
            self.pending.mouse.released_buttons = 0;
            self.pending.mouse.relative_motion = [0.; 2];
            self.pending.mouse.wheel = 0.;
            if self.return_to_menu || self.transitioning_level || self.exit_requested() {
                break;
            }
        }
        self.timings.pending_ms = self.credit_ms.max(0.);
    }
}

#[cfg(all(test, feature = "virtools"))]
mod tests {
    use super::*;

    fn fixture() -> Gameplay {
        let pack = ResourcePack::empty_native(["test", "Level_01"]);
        let config = SimulationConfig {
            entry_resource: "test".into(),
            ..Default::default()
        };
        Gameplay::new(pack, config, GameplayRuntime::Rules, Entry::Original, 1).unwrap()
    }

    #[test]
    fn level_timer_appears_after_the_start_callback() {
        use ballance_core::observation::LevelPhase;
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let (pack, config) = ballance_core::resources::load(&assets, b"..").unwrap();
        let mut game = Gameplay::new(
            pack.clone(),
            config.clone(),
            GameplayRuntime::Virtools,
            Entry::Original,
            2,
        )
        .unwrap();
        let hooks =
            BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 2).unwrap();
        game.simulation = Simulation::with_hooks(pack, config, hooks).unwrap();
        let input = InputState::default();
        let mut loading = false;
        for _ in 0..4000 {
            assert!(game.timer_millis().is_none());
            game.update(
                Duration::from_nanos(8_333_334),
                &input,
                Duration::from_secs(1),
                false,
            );
            assert!(game.error.is_none(), "{:?}", game.error);
            let phase = game.simulation.hooks().phase();
            loading |= phase == Some(LevelPhase::Loading);
            if phase == Some(LevelPhase::Playing) {
                assert!(loading);
                assert!(game.timer_millis().is_some());
                game.restart().unwrap();
                assert!(game.timer_millis().is_none());
                return;
            }
        }
        panic!("level did not start");
    }

    #[test]
    fn manual_batch_holds_buttons_and_consumes_relative_input_once() {
        let mut p = fixture();
        let mut input = InputState::default();
        input.keyboard.set(0xc8, true, true);
        input.mouse.relative_motion = [3., 4.];
        input.mouse.wheel = 1.;
        p.update(
            Duration::from_millis(17),
            &input,
            Duration::from_secs(1),
            false,
        );
        assert_eq!(p.cursor, 2);
        let observation = p.simulation.observation().unwrap();
        let sampled = observation.input.as_ref().unwrap();
        assert!(sampled.keyboard.is_held(0xc8));
        assert!(!sampled.keyboard.is_released(0xc8));
        assert_eq!(sampled.mouse.relative_motion, [0.; 2]);
        assert_eq!(sampled.mouse.wheel, 0.);
        assert_eq!(
            observation.delta.millis().to_bits(),
            DeltaTime::from_hz(120.).unwrap().millis().to_bits()
        );
    }
    #[test]
    fn device_motion_is_retained_until_the_next_simulation_sample() {
        let mut p = fixture();
        let mut input = InputState::default();
        input.mouse.relative_motion = [1., 2.];
        p.update(
            Duration::from_millis(1),
            &input,
            Duration::from_secs(1),
            false,
        );
        assert_eq!(p.cursor, 0);
        p.update(
            Duration::from_millis(8),
            &input,
            Duration::from_secs(1),
            false,
        );
        assert_eq!(p.cursor, 1);
        assert_eq!(
            p.simulation
                .observation()
                .unwrap()
                .input
                .as_ref()
                .unwrap()
                .mouse
                .relative_motion,
            [2., 4.]
        );
        p.restart().unwrap();
        p.update(
            Duration::from_millis(9),
            &input,
            Duration::from_secs(1),
            false,
        );
        assert_eq!(
            p.simulation
                .observation()
                .unwrap()
                .input
                .as_ref()
                .unwrap()
                .mouse
                .relative_motion,
            [1., 2.]
        );
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    #[test]
    fn fractional_vsync_advances_the_display_evenly_between_physics_ticks() {
        let step = f64::from(DeltaTime::from_hz(120.).unwrap().millis());
        assert!(Gameplay::needs_interpolation(None));
        for hz in [59.94, 60., 90., 120., 144., 165., 240.] {
            let blend = Gameplay::needs_interpolation(Some(hz));
            assert_eq!(blend, hz != 60. && hz != 120.);
            let elapsed = Duration::from_secs_f64(1. / hz).as_secs_f64() * 1000.;
            let mut credit = 0.;
            let mut ticks = 0;
            let mut previous = None;
            for _ in 0..hz as usize {
                credit += elapsed;
                let count = steps_due(credit, elapsed, step, !blend);
                credit -= count as f64 * step;
                ticks += count;
                let pose = if blend {
                    ticks as f64 - 1. + (credit / step).clamp(0., 1.)
                } else {
                    ticks as f64
                };
                if let Some(last) = previous {
                    let delta: f64 = pose - last;
                    assert!((delta - 120. / hz).abs() < 1e-5, "{hz} Hz advanced {delta}");
                }
                previous = Some(pose);
            }
            assert!((ticks as f64 * step - elapsed * hz.floor()).abs() < step);
        }
    }

    #[test]
    fn synced_steps_absorb_wakeup_jitter_without_drift() {
        let step = f64::from(DeltaTime::from_hz(120.).unwrap().millis());
        for ticks in [1, 2] {
            let mut credit = 0.;
            for i in 0..240 {
                let elapsed = step * ticks as f64 + if i % 2 == 0 { -0.68 } else { 0.68 };
                credit += elapsed;
                let count = steps_due(credit, elapsed, step, true);
                assert_eq!(count, ticks);
                credit -= count as f64 * step;
            }
            assert!(credit.abs() < 0.0001);
        }
        assert_eq!(steps_due(step - 0.1, step - 0.1, step, false), 0);
        assert_eq!(steps_due(3. * step, 3. * step, step, true), 3);
        assert_eq!(steps_due(4. * step, step, step, true), 4);
    }

    #[test]
    fn fractional_refresh_and_mode_changes_keep_elapsed_time() {
        let step = f64::from(DeltaTime::from_hz(120.).unwrap().millis());
        let mut credit = 0.;
        for hz in [59.94, 90., 120., 144., 165., 240.] {
            for i in 0..2000 {
                let elapsed = 1000. / hz;
                credit += elapsed;
                credit -= steps_due(credit, elapsed, step, i % 130 < 100) as f64 * step;
                assert!(credit.abs() < step);
            }
        }
    }
}
