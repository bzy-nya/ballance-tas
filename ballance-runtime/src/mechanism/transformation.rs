//! The four-part ring, lift and flashing field at a ball transformation.
use crate::{Error, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    scene::{self, SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Motion {
    pub duration_ms: f32,
    pub curve: Curve,
    pub offset: [[f32; 3]; 2],
}
impl Motion {
    fn sample(&self, elapsed: f32) -> f32 {
        self.curve.y((elapsed / self.duration_ms).min(1.))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transformation {
    pub controller: u32,
    pub table: u32,
    pub origin: u32,
    pub bars: u32,
    pub field: u32,
    pub field_mesh: u32,
    pub ring_material: u32,
    pub source_material_index: usize,
    /// Movable petal and its local coordinate frame, in drawing order.
    pub petals: [[u32; 2]; 4],
    pub open: Motion,
    pub lift: Motion,
    pub close: Motion,
    pub shadow_colors: [[f32; 4]; 2],
    pub shadow_materials: [Vec<u8>; 3],
    pub flash_ms: f32,
    pub flash_offset: [[f32; 2]; 2],
}
impl Transformation {
    pub(crate) fn valid(&self, r: &SceneResource) -> bool {
        r.owners
            .get(&self.origin)
            .is_some_and(|o| o.scripts.contains(&self.controller))
            && [self.bars, self.field, self.field_mesh, self.ring_material]
                .into_iter()
                .chain(self.petals.into_iter().flatten())
                .all(|id| (id as usize) < r.objects.len())
            && r.parameters.entries.contains_key(&self.table)
            && [
                self.open.duration_ms,
                self.lift.duration_ms,
                self.close.duration_ms,
                self.flash_ms,
            ]
            .into_iter()
            .all(|v| v.is_finite() && v > 0.)
    }
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Begin,
    Opening,
    Lifting,
    Closing,
}
#[derive(Clone, Default)]
pub(crate) struct TransformationState {
    pub(crate) active: bool,
    phase: Phase,
    time: f32,
    pad: Option<u32>,
    shadow: Option<u32>,
    flash_time: Option<f32>,
    next_flash: usize,
    scroll: bool,
}

fn interpolate<const N: usize>(range: [[f32; N]; 2], t: f32) -> [f32; N] {
    std::array::from_fn(|i| range[0][i] + (range[1][i] - range[0][i]) * t)
}
fn place(
    s: &mut SceneContext,
    key: &str,
    entity: u32,
    frame: u32,
    pos: [f32; 3],
    children: bool,
) -> Result<()> {
    let entity = s.resolve(key, entity)?;
    let pos = scene::point(s.matrix(s.resolve(key, frame)?)?, pos);
    let mut m = s.matrix(entity)?;
    m[3] = [pos[0], pos[1], pos[2], 1.];
    s.set_matrix(entity, m, children)
}
fn material_color(s: &SceneContext, id: u32, key: &str) -> Result<[f32; 4]> {
    let object = s.object(id)?;
    if let Some(value) = object.properties.get(key) {
        return value
            .float_values()?
            .try_into()
            .map_err(|_| Error("invalid transformation material color".into()));
    }
    let material = s.resources[&object.resource]
        .source
        .material(object.local)
        .ok_or_else(|| Error("missing transformation material".into()))?;
    Ok(if key == "diffuse" {
        material.diffuse
    } else {
        material.emissive
    })
}
impl TransformationState {
    pub(crate) fn activate(&mut self, enabled: bool, reset: bool) {
        self.active = enabled;
        if reset {
            self.phase = Phase::Begin;
            self.time = 0.;
            self.flash_time = None;
            self.scroll = false;
        }
    }
    pub(crate) fn advance(
        &mut self,
        def: &Transformation,
        dt: f32,
        params: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let key = game.key;
        let mut s = game.scene.borrow_mut();
        let bars = s.resolve(key, def.bars)?;
        let field = s.resolve(key, def.field)?;
        if matches!(self.phase, Phase::Begin) {
            let table = params.read_with(def.table, Value::object_id)?;
            self.pad = if let Some(table) = table.and_then(|id| s.tables.get(&id)) {
                table
                    .cell_value(0, 0, game.parameters)?
                    .map(|v| v.object_id())
                    .transpose()?
                    .flatten()
            } else {
                None
            };
            let Some(pad) = self.pad else {
                self.active = false;
                return Ok(false);
            };
            let origin = s.resolve(key, def.origin)?;
            let matrix = s.matrix(pad)?;
            s.set_matrix(origin, matrix, true)?;
            if let Some(mesh) = s.object(pad)?.current_mesh {
                let (data, mapping) = s.mesh(mesh)?;
                if let Some(id) = def
                    .source_material_index
                    .checked_add(1)
                    .and_then(|i| data.materials.get(i))
                    .copied()
                    .flatten()
                {
                    let from = *mapping
                        .get(id as usize)
                        .ok_or_else(|| Error("invalid transformation pad material".into()))?;
                    let to = s.resolve(key, def.ring_material)?;
                    let mut color = material_color(&s, from, "diffuse")?;
                    color[3] = material_color(&s, to, "diffuse")?[3];
                    let light = material_color(&s, from, "emissive")?;
                    let props = &mut s.object_mut(to)?.properties;
                    props.insert("diffuse".into(), Value::floats(COLOR, color));
                    props.insert("emissive".into(), Value::floats(COLOR, light));
                }
            }
            s.set_visibility(bars, true, true)?;
            s.set_visibility(pad, false, false)?;
            s.set_visibility(field, false, false)?;
            self.phase = Phase::Opening;
            self.time = 0.;
            return Ok(true);
        }
        let mut finished = false;
        loop {
            self.time += dt;
            match self.phase {
                Phase::Begin => unreachable!(),
                Phase::Opening | Phase::Closing => {
                    let opening = matches!(self.phase, Phase::Opening);
                    let motion = if opening { &def.open } else { &def.close };
                    let offset = interpolate(motion.offset, motion.sample(self.time));
                    for [part, frame] in def.petals {
                        place(&mut s, key, part, frame, offset, false)?;
                    }
                    if self.time <= motion.duration_ms {
                        break;
                    }
                    if !opening {
                        s.set_visibility(bars, false, true)?;
                        if let Some(pad) = self.pad {
                            s.set_visibility(pad, true, false)?;
                        }
                        finished = true;
                        break;
                    }
                    let material = self
                        .pad
                        .and_then(|id| {
                            s.object(id)
                                .ok()?
                                .attributes
                                .get(b"TrafoType".as_slice())
                                .copied()
                                .flatten()
                        })
                        .map(|id| game.parameters.read(id))
                        .transpose()?;
                    let material = material.as_ref().map(Value::string).transpose()?;
                    let i = [b"paper".as_slice(), b"stone", b"wood"]
                        .iter()
                        .position(|&m| Some(m) == material);
                    if let Some(index) = i {
                        self.shadow = s.find_global(&def.shadow_materials[index], 30);
                    } else if s
                        .environment
                        .get("debug_enabled")
                        .map(Value::boolean)
                        .transpose()?
                        .unwrap_or(false)
                    {
                        s.diagnostics.push((
                            key.into(),
                            def.controller,
                            b"Trafo Material not found".to_vec(),
                        ));
                    }
                    s.set_visibility(field, true, false)?;
                    self.scroll = true;
                    self.phase = Phase::Lifting;
                }
                Phase::Lifting => {
                    let t = def.lift.sample(self.time);
                    place(
                        &mut s,
                        key,
                        def.bars,
                        def.origin,
                        interpolate(def.lift.offset, t),
                        true,
                    )?;
                    if let Some(id) = self.shadow {
                        s.object_mut(id)?.properties.insert(
                            "diffuse".into(),
                            Value::floats(COLOR, interpolate(def.shadow_colors, t)),
                        );
                    }
                    if self.time <= def.lift.duration_ms {
                        break;
                    }
                    s.set_visibility(field, false, false)?;
                    self.phase = Phase::Closing;
                }
            }
            self.time = 0.;
        }
        if self.scroll {
            let target = s.resolve(key, def.field_mesh)?;
            s.scroll_uvs(target, def.flash_offset[self.next_flash])?;
            self.next_flash ^= 1;
            self.flash_time = Some(0.);
            self.scroll = false;
        }
        if let Some(elapsed) = &mut self.flash_time {
            *elapsed += dt;
            if *elapsed >= def.flash_ms {
                self.scroll = true;
                self.flash_time = None;
            }
        }
        if finished {
            self.active = false;
            self.phase = Phase::Begin;
            let controller = s.resolve(key, def.controller)?;
            drop(s);
            game.request(controller, false, false, false)?;
        }
        Ok(self.active)
    }
}
