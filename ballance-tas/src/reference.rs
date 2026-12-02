//! Process-isolated external physics diagnostics. Protocol data crosses this
//! boundary; no third-party behavior interpreter is involved.
use ballance_core::{
    Error, Result,
    physics::{self, world::*},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
};

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct ReferenceStats {
    pub frames: u64,
    pub native_steps: u64,
    pub native_step_ms: f64,
    pub exchange_ms: f64,
}

pub struct PhysicsProcess {
    child: Child,
    input: BufWriter<ChildStdin>,
    output: Mutex<mpsc::Receiver<std::io::Result<String>>>,
    name: String,
    pub stats: Arc<Mutex<ReferenceStats>>,
}
impl PhysicsProcess {
    pub fn ivp(script: &Path, library: &Path) -> Result<Self> {
        Self::start(Command::new("python3").arg("-u").arg(script).arg(library))
    }

    /// Launch a host executable that loads the retail plugin and speaks the
    /// physics protocol over stdin and stdout.
    pub fn physics_rt(launcher: &Path, dll: &Path) -> Result<Self> {
        if !dll.is_file() {
            return Err(Error(format!("missing Physics_RT.dll: {}", dll.display())));
        }
        Self::start(Command::new(launcher).arg(dll))
    }

    fn start(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| Error(format!("start IVP bridge: {e}")))?;
        let input = BufWriter::new(child.stdin.take().unwrap());
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut process = Self {
            child,
            input,
            output: Mutex::new(receiver),
            name: String::new(),
            stats: Default::default(),
        };
        let hello = process.receive()?;
        if hello["protocol"] != 1 {
            return Err(Error("unexpected IVP bridge protocol".into()));
        }
        process.name = hello["name"]
            .as_str()
            .ok_or_else(|| Error("missing solver identity".into()))?
            .into();
        Ok(process)
    }
    fn receive(&mut self) -> Result<Value> {
        let line = self
            .output
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|e| {
                Error(format!(
                    "IVP bridge response failed ({e}); child {:?}",
                    self.child.try_wait()
                ))
            })?
            .map_err(|e| Error(format!("read IVP bridge: {e}")))?;
        let result: Value =
            serde_json::from_str(&line).map_err(|e| Error(format!("decode IVP bridge: {e}")))?;
        if let Some(error) = result.get("error") {
            return Err(Error(format!("IVP bridge: {error}")));
        }
        Ok(result)
    }
}
impl Drop for PhysicsProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn shape(value: &Shape) -> Value {
    match value {
        Shape::Sphere(r) => json!({"sphere":r}),
        Shape::Convex(m) => json!({"convex":m.vertices}),
        Shape::TriangleMesh(m) => {
            json!({"triangles":m.triangles().iter().map(|t|t.vertices).collect::<Vec<_>>()})
        }
        Shape::Compound(parts) => json!({"compound":parts.iter().map(shape).collect::<Vec<_>>()}),
    }
}
fn command(c: &WorldCommand) -> Value {
    match c {
        WorldCommand::Reset(c) => json!(["reset", c.gravity, c.psi_seconds, c.random_seed]),
        WorldCommand::Insert(d) => json!(["insert",d.id,{
            "position":d.body.position,"orientation":d.body.orientation,"velocity":d.body.velocity,
            "angular_velocity":d.body.angular_velocity,"mass":d.body.mass,"inertia":d.body.inertia,
            "damping":d.body.linear_damping,"angular_damping":d.body.angular_damping,
            "friction":d.material.friction,"elasticity":d.material.elasticity,"fixed":d.fixed,
            "frozen":d.frozen,"collision":d.collision_enabled,"group":d.group,"shape":shape(&d.shape)}]),
        WorldCommand::MassCenter(id, p) => json!(["center", id, p]),
        WorldCommand::Remove(id) => json!(["remove", id]),
        WorldCommand::Wake(id) => json!(["wake", id]),
        WorldCommand::Force(id, f) => json!(["force", id, f.id, f.position_cs, f.impulse_ws]),
        WorldCommand::RemoveForce(id, f) => json!(["remove_force", id, f]),
        WorldCommand::Impulse(id, p, v) => json!(["impulse", id, p, v]),
        WorldCommand::Globals(g) => json!(["gravity", g]),
        WorldCommand::Joint(id, j) => {
            let (kind, axis) = match j.kind {
                JointKind::Ball => ("ball", [0.0; 3]),
                JointKind::Fixed => ("fixed", [0.0; 3]),
                JointKind::Hinge { axis_a, .. } => ("hinge", axis_a),
                JointKind::Slider { axis_a } => ("slider", axis_a),
            };
            json!([
                "joint",
                id.value(),
                kind,
                j.anchors.a,
                j.anchors.b,
                j.anchors.anchor_a,
                j.anchors.anchor_b,
                axis
            ])
        }
        WorldCommand::Spring(id, s) => json!([
            "spring",
            id.value(),
            s.anchors.a,
            s.anchors.b,
            s.anchors.anchor_a,
            s.anchors.anchor_b,
            s.rest_length,
            s.stiffness,
            s.damping,
            s.global_damping
        ]),
        WorldCommand::Limits(id, l, u) => json!(["limits", id.value(), l, u]),
        WorldCommand::RemoveConstraint(id) => json!(["remove_constraint", id.value()]),
        WorldCommand::ResetClock => json!(["reset_clock"]),
    }
}
fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> physics::Result<T> {
    serde_json::from_value(v.clone()).map_err(|e| physics::Error(format!("invalid IVP state: {e}")))
}
impl PhysicsDriver for PhysicsProcess {
    fn name(&self) -> &str {
        &self.name
    }
    fn advance(&mut self, commands: &[WorldCommand], dt: f32) -> physics::Result<DriverOutput> {
        let start = std::time::Instant::now();
        serde_json::to_writer(
            &mut self.input,
            &json!({"commands":commands.iter().map(command).collect::<Vec<_>>(),"dt":dt}),
        )
        .map_err(|e| physics::Error(format!("encode IVP commands: {e}")))?;
        self.input
            .write_all(b"\n")
            .and_then(|_| self.input.flush())
            .map_err(|e| physics::Error(format!("write IVP commands: {e}")))?;
        let response = self.receive().map_err(|error| physics::Error(error.0))?;
        let mut output = DriverOutput {
            time_seconds: decode(&response["time"])?,
            last_psi_seconds: decode(&response["last_psi"])?,
            psi_steps: decode(&response["psi_steps"])?,
            ..Default::default()
        };
        for row in response["bodies"]
            .as_array()
            .ok_or_else(|| physics::Error("missing IVP bodies".into()))?
        {
            output.bodies.push(DriverBody {
                id: decode(&row[0])?,
                position: decode(&row[1])?,
                orientation: decode(&row[2])?,
                velocity: decode(&row[3])?,
                angular_velocity: decode(&row[4])?,
                sleeping: decode(&row[5])?,
                object_matrix: decode(&row[6])?,
                core_matrix: decode(&row[7])?,
            });
        }
        for row in response["collisions"]
            .as_array()
            .ok_or_else(|| physics::Error("missing IVP collisions".into()))?
        {
            output.collisions.push(CollisionEvent {
                a: decode(&row[0])?,
                b: decode(&row[1])?,
                point: decode(&row[2])?,
                normal: decode(&row[3])?,
                relative_velocity: decode(&row[4])?,
                time_seconds: decode(&row[5])?,
            });
        }
        for row in response["contacts"]
            .as_array()
            .ok_or_else(|| physics::Error("missing IVP contacts".into()))?
        {
            output.contacts.push(Contact::from_driver(
                ContactKey {
                    region: ContactRegion::Face,
                    a: decode(&row[0])?,
                    b: decode(&row[1])?,
                    feature: decode(&row[2])?,
                },
                decode(&row[3])?,
                decode(&row[4])?,
                output.time_seconds,
            ));
        }
        let mut stats = self.stats.lock().unwrap();
        stats.frames += 1;
        stats.native_steps += u64::from(dt > 0.0);
        stats.native_step_ms += decode::<f64>(&response["native_ms"])?;
        stats.exchange_ms += start.elapsed().as_secs_f64() * 1000.0;
        Ok(output)
    }
}
