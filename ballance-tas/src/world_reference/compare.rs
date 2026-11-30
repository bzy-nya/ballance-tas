use super::{Error, stream::WorldFrame};
use ballance_core::{Simulation, simulation::SimulationHooks};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The format is the stored precision, not the precision of JSON's container.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub format: &'static str,
    pub bits: Vec<u64>,
}
impl Sample {
    pub fn boolean(v: bool) -> Self {
        Self {
            format: "bool",
            bits: vec![u64::from(v)],
        }
    }
    pub fn describe(&self) -> Value {
        let values: Vec<_> = self
            .bits
            .iter()
            .map(|&b| match self.format {
                "bool" => json!(b != 0),
                "f32" => json!(f64::from(f32::from_bits(b as u32))),
                _ => json!(f64::from_bits(b)),
            })
            .collect();
        json!({"format": self.format, "values": values,
            "bits":self.bits.iter().map(|b| if self.format=="f64" {format!("0x{b:016x}")} else {format!("0x{b:08x}")}).collect::<Vec<_>>()})
    }
}
#[derive(Clone, Debug)]
pub struct BodySample {
    pub id: u32,
    pub name: String,
    pub name_bytes: Vec<u8>,
    pub fields: BTreeMap<String, Sample>,
}

pub fn actual<H: SimulationHooks>(
    sim: &Simulation<H>,
    matrices: bool,
) -> Result<Vec<BodySample>, Error> {
    let shared = sim.runtime_state().scene();
    let scene = shared.borrow();
    sim.physics_world()
        .bodies()
        .map(|b| {
            let name_bytes = scene.object(b.id)?.name.clone();
            let name = String::from_utf8_lossy(&name_bytes).into_owned();
            let mut fields = BTreeMap::from([("fixed".into(), Sample::boolean(b.fixed))]);
            if !b.fixed {
                fields.insert("sleeping".into(), Sample::boolean(b.sleeping));
                let state = serde_json::to_value(b.integration_state())?;
                for field in super::stream::CORE_FIELDS {
                    fn flatten(v: &Value, out: &mut Vec<f64>) -> Result<(), Error> {
                        if let Some(a) = v.as_array() {
                            for v in a {
                                flatten(v, out)?;
                            }
                        } else {
                            out.push(v.as_f64().ok_or("missing/nonfinite integration field")?);
                        }
                        Ok(())
                    }
                    let mut values = Vec::new();
                    flatten(&state[field.name], &mut values)?;
                    let bits = values
                        .into_iter()
                        .map(|v| {
                            if field.format == "f32" {
                                u64::from((v as f32).to_bits())
                            } else {
                                v.to_bits()
                            }
                        })
                        .collect();
                    fields.insert(
                        format!("core.{}", field.name),
                        Sample {
                            format: field.format,
                            bits,
                        },
                    );
                }
            }
            if matrices {
                fields.insert(
                    "world_matrix".into(),
                    Sample {
                        format: "f32",
                        bits: scene
                            .matrix(b.id)?
                            .into_iter()
                            .flatten()
                            .map(|v| u64::from(v.to_bits()))
                            .collect(),
                    },
                );
            }
            Ok(BodySample {
                id: b.id,
                name,
                name_bytes,
                fields,
            })
        })
        .collect()
}

fn identities(bodies: &[BodySample]) -> Result<BTreeMap<&[u8], &BodySample>, Error> {
    let mut result = BTreeMap::new();
    for b in bodies {
        if let Some(previous) = result.insert(b.name_bytes.as_slice(), b) {
            return Err(format!("ambiguous physical body name {:?}: IDs {} and {}; an explicit identity mapping is required",b.name,previous.id,b.id).into());
        }
    }
    Ok(result)
}

/// Return every differing object/field at the earliest differing input.
/// Native addresses and process-local object IDs are diagnostics, never keys.
pub fn compare(reference: &WorldFrame, actual: &[BodySample]) -> Result<Option<Value>, Error> {
    let expected = identities(&reference.bodies)?;
    let actual = identities(actual)?;
    let identity_hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let missing: Vec<_> = expected
        .iter()
        .filter(|(n, _)| !actual.contains_key(**n))
        .map(|(n, b)| json!({"name":b.name,"identity_hex":identity_hex(n),"original_id":b.id}))
        .collect();
    let unexpected: Vec<_> = actual
        .iter()
        .filter(|(n, _)| !expected.contains_key(**n))
        .map(|(n, b)| json!({"name":b.name,"identity_hex":identity_hex(n),"actual_id":b.id}))
        .collect();
    let mut bodies = Vec::new();
    for (name, a) in &actual {
        let Some(e) = expected.get(name) else {
            continue;
        };
        let mut fields = BTreeMap::new();
        for (field, expected) in &e.fields {
            let got = a.fields.get(field);
            if got != Some(expected) {
                fields.insert(
                    field,
                    json!({"actual":got.map(Sample::describe),"original":expected.describe()}),
                );
            }
        }
        for (field, got) in &a.fields {
            if !e.fields.contains_key(field) {
                fields.insert(field, json!({"actual":got.describe(),"original":null}));
            }
        }
        if !fields.is_empty() {
            bodies.push(json!({"name":a.name,"identity_hex":identity_hex(name),"actual_id":a.id,"original_id":e.id,"fields":fields}));
        }
    }
    Ok((!missing.is_empty()||!unexpected.is_empty()||!bodies.is_empty()).then(||json!({
        "input_index":reference.input_index,"display_frame":reference.display_frame,"original_sequence":reference.sequence,
        "missing_bodies":missing,"unexpected_bodies":unexpected,"bodies":bodies})))
}
