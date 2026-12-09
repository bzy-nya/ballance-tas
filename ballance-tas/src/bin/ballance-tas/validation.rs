//! Versioned observation traces and strict comparison. Matching observations
//! establish only the declared coverage, never equality of hidden solver state.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use ballance_core::input::InputState;
use ballance_core::observation::{BallState, GameEvent, Observation, SamplePhase};
use ballance_core::physics::DeltaTime;
use ballance_core::runtime::RuntimeIdentity;
use ballance_core::{Error, Result};
use ballance_tas::{compat::TimerState, tas::KeyBindings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObservationDetail {
    BallKinematics,
    ObservableWorld,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputCoverage {
    None,
    /// Eight channels captured by BallanceTAS. Other device state is unknown.
    LegacyKeys {
        bindings: KeyBindings,
    },
    AllDevices,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceMetadata {
    pub schema_version: u32,
    pub runtime: RuntimeIdentity,
    pub recording_sha256: String,
    pub phase: SamplePhase,
    pub detail: ObservationDetail,
    pub input_coverage: InputCoverage,
    pub includes_events: bool,
    pub includes_timers: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trace {
    pub metadata: TraceMetadata,
    pub samples: Vec<Observation>,
    /// Plugin observations remain outside core Observation.
    pub timers: Option<Vec<TimerState>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum FloatComparison {
    ExactBits,
    /// abs(a-b) <= absolute + relative * max(abs(a), abs(b)). Integer fields
    /// and delta time remain exact. Use ExactBits for parity certification.
    Tolerance {
        absolute: f64,
        relative: f64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Difference {
    pub frame: u64,
    pub input_start_ms: f64,
    pub field: String,
    pub reference: String,
    pub actual: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonReport {
    pub matches: bool,
    pub comparison: FloatComparison,
    pub detail: ObservationDetail,
    pub reference_frames: usize,
    pub actual_frames: usize,
    pub compared_frames: usize,
    pub differing_frames: usize,
    pub first_difference: Option<Difference>,
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Trace {
    /// Missing/unpinned environments and empty references are errors, not a
    /// successful zero-frame comparison. Frame numbering starts at input zero.
    pub fn validate(&self) -> Result<()> {
        let meta = &self.metadata;
        if meta.schema_version != 2
            || !is_sha256(&meta.recording_sha256)
            || meta.runtime.profile.is_empty()
            || meta.runtime.components.is_empty()
            || meta.runtime.assets.is_empty()
            || meta.runtime.floating_point_environment.is_empty()
            || meta
                .runtime
                .components
                .iter()
                .any(|c| c.name.is_empty() || c.revision.is_empty() || !is_sha256(&c.sha256))
            || meta.runtime.assets.values().any(|v| !is_sha256(v))
        {
            return Err(Error(
                "trace metadata is unsupported or the runtime/assets are unpinned".into(),
            ));
        }
        if self.samples.is_empty() {
            return Err(Error("trace contains no observations".into()));
        }
        if meta.includes_timers != self.timers.is_some()
            || self
                .timers
                .as_ref()
                .is_some_and(|values| values.len() != self.samples.len())
        {
            return Err(Error("missing/undeclared timer coverage".into()));
        }
        for (index, sample) in self.samples.iter().enumerate() {
            if sample.frame != index as u64 {
                return Err(Error(format!(
                    "trace has a gap or nonzero origin at sample {index}"
                )));
            }
            if sample.phase != meta.phase {
                return Err(Error(format!(
                    "frame {index}: sample phase differs from metadata"
                )));
            }
            if (meta.detail == ObservationDetail::ObservableWorld && sample.world.is_none())
                || (meta.detail == ObservationDetail::BallKinematics && sample.ball.is_none())
                || (meta.input_coverage != InputCoverage::None && sample.input.is_none())
                || (meta.input_coverage == InputCoverage::None && sample.input.is_some())
                || (!meta.includes_events && !sample.events.is_empty())
            {
                return Err(Error(format!(
                    "frame {index}: missing/undeclared observation coverage"
                )));
            }
            // serde_json serializes NaN/Infinity as null. Reject them before
            // conversion so two invalid physics observations cannot match.
            let mut floats = Vec::<f64>::new();
            if let Some(ball) = &sample.ball {
                floats.extend(
                    ball.position
                        .into_iter()
                        .chain(ball.velocity)
                        .map(f64::from),
                );
                if let Some(angular) = ball.angular_velocity {
                    floats.extend(angular.map(f64::from));
                }
            }
            if let Some(world) = &sample.world {
                let mut last = None;
                for body in &world.bodies {
                    if last.is_some_and(|id| id >= body.id) {
                        return Err(Error(format!(
                            "frame {index}: body IDs must be sorted and unique"
                        )));
                    }
                    last = Some(body.id);
                    floats.extend(
                        body.world_matrix
                            .into_iter()
                            .chain(body.velocity)
                            .chain(body.angular_velocity)
                            .map(f64::from),
                    );
                }
                if let Some(camera) = &world.camera {
                    floats.extend(
                        camera
                            .world_matrix
                            .into_iter()
                            .chain(camera.projection_matrix)
                            .map(f64::from),
                    );
                }
            }
            if let Some(timer) = self.timers.as_ref().map(|values| &values[index]) {
                floats.extend([f64::from(timer.sr_api_ms), timer.sr_accumulated_ms]);
                floats.extend(timer.external_elapsed_ms);
            }
            if let Some(input) = &sample.input {
                input.validate()?;
                floats.extend(input.mouse.relative_motion.map(f64::from));
                floats.push(f64::from(input.mouse.wheel));
                for joystick in &input.joysticks {
                    floats.extend(joystick.axes.map(f64::from));
                }
            }
            if floats.iter().any(|f| !f.is_finite()) {
                return Err(Error(format!("frame {index}: non-finite observation")));
            }
        }
        Ok(())
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let trace: Self = serde_json::from_slice(bytes).map_err(|e| Error(e.to_string()))?;
        trace.validate()?;
        Ok(trace)
    }

    pub fn to_json(&self) -> Result<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec_pretty(self).map_err(|e| Error(e.to_string()))
    }
}

pub fn compare(
    reference: &Trace,
    actual: &Trace,
    mode: FloatComparison,
) -> Result<ComparisonReport> {
    reference.validate()?;
    actual.validate()?;
    if reference.metadata != actual.metadata {
        return Err(Error(
            "incompatible trace environment, movie, phase, or coverage".into(),
        ));
    }
    if let FloatComparison::Tolerance { absolute, relative } = mode
        && (!absolute.is_finite() || !relative.is_finite() || absolute < 0.0 || relative < 0.0)
    {
        return Err(Error("tolerances must be finite and nonnegative".into()));
    }
    let count = reference.samples.len().min(actual.samples.len());
    let mut report = ComparisonReport {
        matches: true,
        comparison: mode,
        detail: reference.metadata.detail,
        reference_frames: reference.samples.len(),
        actual_frames: actual.samples.len(),
        compared_frames: count,
        differing_frames: 0,
        first_difference: None,
    };
    let mut input_start_ms = 0.0;
    for index in 0..count {
        let a = sample_value(
            &reference.samples[index],
            reference.metadata.input_coverage,
            reference.timers.as_ref().map(|t| &t[index]),
        )?;
        let b = sample_value(
            &actual.samples[index],
            actual.metadata.input_coverage,
            actual.timers.as_ref().map(|t| &t[index]),
        )?;
        if let Some((path, expected, got)) = first_difference(&a, &b, "", mode) {
            report.differing_frames += 1;
            report.first_difference.get_or_insert(Difference {
                frame: index as u64,
                input_start_ms,
                field: path,
                reference: expected,
                actual: got,
            });
        }
        input_start_ms += f64::from(reference.samples[index].delta.millis());
    }
    if reference.samples.len() != actual.samples.len() {
        report.differing_frames += reference.samples.len().abs_diff(actual.samples.len());
        report.first_difference.get_or_insert(Difference {
            frame: count as u64,
            input_start_ms,
            field: "samples.length".into(),
            reference: reference.samples.len().to_string(),
            actual: actual.samples.len().to_string(),
        });
    }
    report.matches = report.differing_frames == 0;
    Ok(report)
}

fn sample_value(
    sample: &Observation,
    coverage: InputCoverage,
    timer: Option<&TimerState>,
) -> Result<Value> {
    let mut sample = sample.clone();
    if let InputCoverage::LegacyKeys { bindings } = coverage
        && let Some(input) = &mut sample.input
    {
        let mut known = InputState::default();
        for code in bindings.movement.into_iter().chain([0x10, 0x01]) {
            known.keyboard.set(
                code,
                input.keyboard.is_held(code),
                input.keyboard.is_released(code),
            );
        }
        *input = known;
    }
    let mut value = serde_json::to_value(sample).map_err(|e| Error(e.to_string()))?;
    if let Some(timer) = timer {
        value.as_object_mut().unwrap().insert(
            "timer".into(),
            serde_json::to_value(timer).map_err(|e| Error(e.to_string()))?,
        );
    }
    Ok(value)
}

fn first_difference(
    a: &Value,
    b: &Value,
    path: &str,
    mode: FloatComparison,
) -> Option<(String, String, String)> {
    let different = || Some((path.to_string(), a.to_string(), b.to_string()));
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            // Avoid precision loss on entity/frame counters above 2^53.
            if x.is_i64() || x.is_u64() || y.is_i64() || y.is_u64() {
                return if x == y { None } else { different() };
            }
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            let equal = match mode {
                FloatComparison::Tolerance { absolute, relative } if path != "delta" => {
                    (x - y).abs() <= absolute + relative * x.abs().max(y.abs())
                }
                _ => x.to_bits() == y.to_bits(),
            };
            if equal { None } else { different() }
        }
        (Value::Array(xs), Value::Array(ys)) if xs.len() == ys.len() => xs
            .iter()
            .zip(ys)
            .enumerate()
            .find_map(|(i, (x, y))| first_difference(x, y, &format!("{path}[{i}]"), mode)),
        (Value::Object(xs), Value::Object(ys)) if xs.keys().eq(ys.keys()) => {
            xs.iter().find_map(|(key, x)| {
                let subpath = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                first_difference(x, &ys[key], &subpath, mode)
            })
        }
        _ if a == b => None,
        _ => different(),
    }
}

/// Import the audited BallanceTAS text dump, preserving f32 values and frame
/// indices. This format supplies ball kinematics, NOT world/timer state.
/// Runtime hashes and key remapping must come from the reference installation.
pub fn import_ballance_dump(text: &str, metadata: TraceMetadata) -> Result<Trace> {
    let InputCoverage::LegacyKeys { bindings } = metadata.input_coverage else {
        return Err(Error(
            "BallanceTAS dump requires explicit eight-key input coverage".into(),
        ));
    };
    if metadata.phase != SamplePhase::PostInput
        || metadata.detail != ObservationDetail::BallKinematics
        || !metadata.includes_events
    {
        return Err(Error(
            "BallanceTAS dump requires PostInput/BallKinematics with input/events".into(),
        ));
    }
    let mut samples: Vec<Observation> = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let result = (|| -> Result<()> {
            if let Some(event) = line.strip_prefix("EVENT: ") {
                let sample = samples
                    .last_mut()
                    .ok_or_else(|| Error("event before first sample".into()))?;
                let (name, data) = event
                    .split_once(" (data: ")
                    .ok_or_else(|| Error("malformed event".into()))?;
                let data = data
                    .strip_suffix(')')
                    .ok_or_else(|| Error("malformed event data".into()))?;
                sample.events.push(GameEvent {
                    name: name.into(),
                    data: data.into(),
                });
                return Ok(());
            }
            let fields: Vec<_> = line.split('|').map(str::trim).collect();
            if !(6..=7).contains(&fields.len()) {
                return Err(Error(
                    "expected 6 or 7 fields including ball physics".into(),
                ));
            }
            let parse = |s: &str| -> Result<f32> {
                let value = s.parse::<f32>().map_err(|e| Error(e.to_string()))?;
                if !value.is_finite() {
                    return Err(Error("non-finite dump value".into()));
                }
                Ok(value)
            };
            let vector = |s: &str| -> Result<[f32; 3]> {
                let inner = s
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
                    .ok_or_else(|| Error("invalid vector syntax".into()))?;
                let values: Vec<_> = inner
                    .split(',')
                    .map(|v| parse(v.trim()))
                    .collect::<Result<_>>()?;
                values
                    .try_into()
                    .map_err(|_| Error("vector requires three components".into()))
            };
            let _speed = parse(fields[5])?; // Redundant derived field; not solver state.
            samples.push(Observation {
                frame: fields[0]
                    .parse()
                    .map_err(|e| Error(format!("invalid frame: {e}")))?,
                phase: SamplePhase::PostInput,
                delta: DeltaTime::from_millis(parse(fields[1])?).map_err(|error| Error(error.0))?,
                ball: Some(BallState {
                    position: vector(fields[3])?,
                    velocity: vector(fields[4])?,
                    angular_velocity: fields.get(6).map(|s| vector(s)).transpose()?,
                }),
                world: None,
                input: Some(parse_dump_input(fields[2], bindings)?),
                events: vec![],
            });
            Ok(())
        })();
        result.map_err(|e| Error(format!("dump line {}: {e}", line_index + 1)))?;
    }
    let trace = Trace {
        metadata,
        samples,
        timers: None,
    };
    trace.validate()?;
    Ok(trace)
}

fn parse_dump_input(text: &str, bindings: KeyBindings) -> Result<InputState> {
    let mut input = InputState::default();
    if text == "IDLE" {
        return Ok(input);
    }
    let codes: Vec<_> = bindings.movement.into_iter().chain([0x10, 0x01]).collect();
    let names = ["U", "D", "L", "R", "S", "SP", "Q", "ESC"];
    let mut rest = text;
    let mut seen = 0u16;
    while !rest.is_empty() {
        let end = rest
            .find(['+', '-'])
            .ok_or_else(|| Error("dump key is missing flags".into()))?;
        let key = names
            .iter()
            .position(|name| *name == &rest[..end])
            .ok_or_else(|| Error("unknown dump key".into()))?;
        if seen & (1 << key) != 0 {
            return Err(Error("duplicate dump key".into()));
        }
        seen |= 1 << key;
        rest = &rest[end..];
        let end = rest.find(|c| c != '+' && c != '-').unwrap_or(rest.len());
        let flags = &rest[..end];
        input
            .keyboard
            .set(codes[key], flags.contains('+'), flags.contains('-'));
        rest = &rest[end..];
    }
    Ok(input)
}
