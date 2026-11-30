//! Extract the ring geometry, animation curves and shadow materials for a transformation.
use super::{SceneResource, object_refs, swing::wired};
use ballance_runtime::{
    mechanism::transformation::{Motion, Transformation},
    scene::{Gameplay, Mechanism},
};
use virtools_runtime::{Error, Result, query::Query};

pub fn transformation(s: &SceneResource) -> Result<Gameplay> {
    extract(s).ok_or_else(|| Error("unrecognized transformation animation".into()))
}
fn extract(s: &SceneResource) -> Option<Gameplay> {
    let controller = s.find(b"AnimTrafo_MF Script", 8).ok()?;
    if s.operations.len() != 5
        || !wired(
            s,
            controller,
            &[
                (482, 0, 93, 0, 1),
                (93, 0, 241, 0, 0),
                (93, 0, 303, 0, 0),
                (241, 0, 383, 0, 0),
                (383, 0, 265, 0, 0),
                (controller, 0, 392, 0, 0),
                (392, 0, 482, 0, 0),
            ],
        )?
    {
        return None;
    }
    let q = Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let val = |id, i: usize| s.parameters.value(*node(id)?.input_parameters.get(i)?).ok();
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let object = |id, i| val(id, i)?.object_id().ok()?;
    let duration = |id| Some(f32::from_bits(val(id, 0)?.as_word().ok()?));
    let motion = |p, i| {
        if val(p, 1)?.float().ok()? != 0. || val(p, 2)?.float().ok()? != 1. {
            return None;
        }
        Some(Motion {
            duration_ms: duration(p)?,
            curve: val(p, 3)?.clone().into_curve().ok()?,
            offset: [val(i, 0)?.vector().ok()?, val(i, 1)?.vector().ok()?],
        })
    };
    let mut petals = [[0; 2]; 4];
    for ((o, c), petal) in [(24, 314), (81, 371), (71, 361), (61, 351)]
        .into_iter()
        .zip(&mut petals)
    {
        *petal = [target(o)?, object(o, 1)?];
        if *petal != [target(c)?, object(c, 1)?]
            || val(o, 2)?.boolean().ok()?
            || val(c, 2)?.boolean().ok()?
        {
            return None;
        }
    }
    let bars = target(405)?;
    let field = target(421)?;
    let origin = target(414)?;
    if [target(173)?, target(254)?] != [bars; 2]
        || [target(132)?, target(180)?] != [field; 2]
        || object(173, 1)? != origin
        || target(445)? != target(436)?
        || val(392, 0)?.as_int().ok()? != 0
        || val(392, 1)?.as_int().ok()? != 0
        || val(295, 1)?.as_int().ok()? != -1
        || !val(445, 1)?.boolean().ok()?
        || val(207, 1)?.boolean().ok()?
        || [
            val(163, 1)?.string().ok()?,
            val(163, 2)?.string().ok()?,
            val(163, 3)?.string().ok()?,
        ] != [b"paper".as_slice(), b"stone", b"wood"]
    {
        return None;
    }
    let shadows = |i| Some(val(105, i)?.string().ok()?.to_vec());
    let vector2 = |i| val(287, i)?.float_values().ok()?.try_into().ok();
    let rgba = |i| val(200, i)?.float_values().ok()?.try_into().ok();
    let mut removed = Default::default();
    let references = object_refs::extract(s, &mut removed);
    let def = Transformation {
        controller,
        table: q.source(node(392)?.target?).ok()?,
        origin,
        bars,
        field,
        field_mesh: target(295)?,
        ring_material: target(445)?,
        source_material_index: usize::try_from(s.parameters.value(455).ok()?.as_int().ok()?)
            .ok()?,
        petals,
        open: motion(42, 51)?,
        lift: motion(149, 116)?,
        close: motion(332, 341)?,
        shadow_colors: [rgba(0)?, rgba(1)?],
        shadow_materials: [shadows(0)?, shadows(1)?, shadows(2)?],
        flash_ms: duration(278)?,
        flash_offset: [vector2(0)?, vector2(1)?],
    };
    Some(Gameplay {
        mechanism: Some(Mechanism::Transformation(def.into())),
        references,
        members: super::template_members(s),
        ..Default::default()
    })
}
