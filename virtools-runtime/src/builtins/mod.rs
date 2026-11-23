//! Generic authored building blocks. No Ballance rules or render loop.
mod array;
pub(crate) mod calculator;
mod database;
mod input;
mod logic;
pub(crate) mod media;
mod particles;
mod presentation;
mod proximity;
mod sky;
mod system;
mod text;
mod transform;
use crate::{
    Result,
    behavior::{BlockContext, BlockResult, Dispatch},
    host::RuntimeContext,
};
use ballance_runtime::effect::Effect;

pub(crate) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    destroy: &mut Vec<u32>,
) -> Result<Option<BlockResult>> {
    match c.dispatch() {
        Dispatch::Native(Effect::ScaleableProximity)
        | Dispatch::Legacy([0x2a2a63ca, 0x00826175], 0x10000) => {
            return proximity::execute(c, r).map(Some);
        }
        Dispatch::Native(Effect::Calculator)
        | Dispatch::Legacy([0x4bc209b8, 0x5b3679b0], 0x10000 | 0x20000) => {
            return calculator::execute(c, r).map(Some);
        }
        Dispatch::Native(Effect::TextDisplay) | Dispatch::Legacy(text::GUID, 0x10000 | 0x20000) => {
            return text::execute(c, r).map(Some);
        }
        _ => {}
    }
    if let Some(result) = input::execute(c, r)? {
        return Ok(Some(result));
    }
    let particle_effect = match c.dispatch() {
        Dispatch::Native(
            Effect::PlanarParticleSystem
            | Effect::PointParticleSystem
            | Effect::SphericalParticleSystem
            | Effect::TimedependentPointParticlesystem,
        ) => true,
        Dispatch::Legacy(guid, 0x10000) => particle(Some(guid)),
        _ => false,
    };
    if particle_effect {
        return particles::execute(c, r).map(Some);
    }
    if let Some(result) = database::execute(c, r)? {
        return Ok(Some(result));
    }
    if let Some(result) = system::execute(c, r)? {
        return Ok(Some(result));
    }
    if let Some(result) = array::execute(c, r, destroy)? {
        return Ok(Some(result));
    }
    if let Some(result) = logic::execute(c, r)? {
        return Ok(Some(result));
    }
    if let Some(result) = media::execute(c, r)? {
        return Ok(Some(result));
    }
    if let Some(result) = transform::execute(c, r)? {
        return Ok(Some(result));
    }
    presentation::execute(c, r)
}

pub(crate) fn lifecycle(
    event: crate::host::Lifecycle,
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<()> {
    if c.behavior.prototype == Some([0x1f0b52bf, 0x4c3342dd])
        && matches!(
            event,
            crate::host::Lifecycle::Load | crate::host::Lifecycle::Reset
        )
    {
        c.set_output(0, crate::assets::parameter::Value::integer(-1))?;
        c.set_local(0, crate::assets::parameter::Value::integer(0))?;
    }
    use crate::host::Lifecycle;
    if particle(c.behavior.prototype) {
        let id = r.global(c.node)?;
        if matches!(
            event,
            Lifecycle::Load | Lifecycle::Attach | Lifecycle::Delete
        ) {
            r.scene.borrow_mut().emitters.remove(&id);
        }
        if matches!(event, Lifecycle::Load | Lifecycle::Attach) {
            match c.behavior.prototype {
                Some(particles::POINT_SYSTEM) => {
                    particles::create_point_mesh(&mut r.scene.borrow_mut(), r.resource)?;
                }
                Some(particles::PLANAR_SYSTEM) => {
                    particles::create_planar_mesh(&mut r.scene.borrow_mut(), r.resource)?;
                }
                Some(particles::SPHERICAL_SYSTEM) => {
                    particles::create_spherical_mesh(&mut r.scene.borrow_mut(), r.resource)?;
                }
                _ => {}
            }
            c.set_local(
                2,
                crate::assets::parameter::Value::real(crate::assets::parameter::FLOAT, 0.0),
            )?;
        }
        if event == Lifecycle::Reset
            && let Some(emitter) = r.scene.borrow_mut().emitters.get_mut(&id)
        {
            emitter.clear_particles();
        }
        // Native ShowParticles removes the post-render callback when the
        // parent script is disabled, without destroying its frozen state.
        if matches!(event, Lifecycle::Activate | Lifecycle::Deactivate)
            && let Some(emitter) = r.scene.borrow_mut().emitters.get_mut(&id)
        {
            emitter.visible = event == Lifecycle::Activate;
        }
    }
    if matches!(
        event,
        Lifecycle::Load | Lifecycle::Attach | Lifecycle::Reset | Lifecycle::Delete
    ) && c.behavior.prototype == Some([0x36691920, 0x3b261630])
    {
        sky::reset(c, r)?;
    }
    if matches!(
        event,
        Lifecycle::Reset | Lifecycle::Deactivate | Lifecycle::Delete
    ) {
        r.scene
            .borrow_mut()
            .render_bindings
            .remove(&(r.resource.into(), c.node));
        if c.behavior.prototype == Some([0x7f0517c2, 0x52cc76bb]) {
            let key = format!("simple_shadow:{}", r.global(c.node)?);
            let value = r.scene.borrow_mut().environment.remove(&key);
            if let Some(value) = value
                && let Some(material) = value.object_id()?
            {
                r.scene.borrow_mut().delete(&[material].into());
            }
        }
    }
    if c.behavior.prototype == Some(text::GUID) {
        text::lifecycle(event, c, r)?;
    }
    Ok(())
}

fn particle(guid: Option<crate::assets::parameter::Guid>) -> bool {
    matches!(
        guid,
        Some(
            particles::POINT_SYSTEM
                | [0x569d2cc2, 0x3bcb01b9]
                | [0x49957bfe, 0x0ff27ffc]
                | [0x1f1e7188, 0x0ec26d1f]
                | [0x3d7453f9, 0x1dba691f]
                | particles::SPHERICAL_SYSTEM
                | [0x67c90f47, 0x1480721e]
                | [0x3fb65480, 0x6ca450e2]
        )
    )
}
