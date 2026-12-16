//! Export free-standing particle sources, including the trails of reward pieces.
use super::SceneResource;
use ballance_host::binding::Effect;
use ballance_runtime::particles::{ParticleSource, Shape};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn extract(
    scene: &SceneResource,
    covered: &mut BTreeSet<u32>,
) -> BTreeMap<u32, ParticleSource> {
    let graph = &scene.graph;
    let mut sources = BTreeMap::new();
    for (&entity, owner) in &scene.owners {
        for &actor in &owner.scripts {
            let scope = &graph.behaviors[&actor];
            let [handle] = *scope.children.as_slice() else {
                continue;
            };
            let b = &graph.behaviors[&handle];
            let shape = match b.effect() {
                Some(Effect::PointParticleSystem) => Shape::Point,
                Some(Effect::PlanarParticleSystem) => Shape::Planar,
                Some(Effect::SphericalParticleSystem) => Shape::Spherical,
                Some(Effect::TimedependentPointParticlesystem) => Shape::Trail,
                _ => continue,
            };
            if !b.children.is_empty()
                || b.target.is_some()
                || !b.links.is_empty()
                || scope.input_ports.len() != 1
                || !scope.output_ports.is_empty()
                || b.input_ports.len() < 2
                || b.output_ports.is_empty()
            {
                continue;
            }
            let port = scope.input_ports[0];
            let mut edges = scope
                .links
                .iter()
                .map(|id| &graph.links[id])
                .collect::<Vec<_>>();
            let Some(start) = edges.iter().position(|e| {
                e.source_port == Some(port)
                    && e.destination_port == Some(b.input_ports[0])
                    && e.initial_delay == 0
                    && e.current_delay == 0
            }) else {
                continue;
            };
            edges.swap_remove(start);
            let burst_frames = match edges.as_slice() {
                [] => None,
                [e] if e.source_port == Some(b.output_ports[0])
                    && e.destination_port == Some(b.input_ports[1])
                    && (e.current_delay == 0 || e.current_delay == e.initial_delay)
                    && e.initial_delay > 0 =>
                {
                    std::num::NonZeroU16::new(e.initial_delay as u16)
                }
                _ => continue,
            };
            sources.insert(
                actor,
                ParticleSource {
                    handle,
                    entity,
                    shape,
                    burst_frames,
                    properties: b.input_parameters.iter().copied().map(Some).collect(),
                    settings: b.local_parameters.clone(),
                    initially_requested: graph.ports[&port].flags & 0x100 != 0,
                },
            );
            covered.extend([actor, handle]);
        }
    }
    sources
}
