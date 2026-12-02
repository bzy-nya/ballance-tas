//! Decode object owners, groups, parameters and the original behavior graph.
use super::{
    geometry::{self, reference},
    nmo::{Cursor, Document},
    table,
};
use crate::{Error, Result};
pub use ballance_host::assets::scene::{Attribute, AttributeType, BehaviorOwner, MESSAGE_MANAGER};
pub const ATTRIBUTE_MANAGER: [u32; 2] = [0x3d242466, 0];
use std::collections::BTreeMap;

use ballance_host::{
    assets::scene::SceneResource as SceneData,
    binding::{SceneAction, SceneBindings},
};
use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
};

#[derive(Debug, Clone, Default)]
pub struct SceneResource {
    pub scene: Arc<SceneData>,
    pub graph: super::behavior::Graph,
    pub operations: BTreeMap<u32, super::operation::Operation>,
}
impl Deref for SceneResource {
    type Target = SceneData;
    fn deref(&self) -> &Self::Target {
        &self.scene
    }
}
impl DerefMut for SceneResource {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.scene)
    }
}
impl SceneResource {
    pub(crate) fn main_menu_exit(&self, menu: u32) -> Result<u32> {
        let query = crate::query::Query::new(self);
        query.unique(
            query
                .behavior(menu)?
                .children
                .iter()
                .copied()
                .filter(|&id| {
                    let child = &self.graph.behaviors[&id];
                    query.name(id).is_ok_and(|name| name == b"Exit")
                        && child.input_ports.len() == 1
                        && child.output_ports.is_empty()
                }),
            "Menu_Main exit",
        )
    }

    /// Rebind after an editor or a player patch changes the original graph.
    pub fn bind(&mut self) -> Result<()> {
        let slots = self.objects.len();
        super::behavior::validate(&self.graph, |slot| self.objects.get(slot).map(|o| o.class))?;
        let mut parents = vec![None; slots];
        for (&id, actor) in &self.graph.behaviors {
            for &child in &actor.children {
                if parents[child as usize].replace(id).is_some() {
                    return Err(Error("duplicate behavior parent".into()));
                }
            }
        }
        let mut owners = BTreeMap::new();
        for (&id, owner) in &self.owners {
            for &script in &owner.scripts {
                owners.entry(script).or_insert(id);
            }
        }
        let mut actions = BTreeMap::new();
        for (&id, actor) in &self.graph.behaviors {
            let mut ancestors = Vec::new();
            let mut root = id;
            while let Some(parent) = parents[root as usize] {
                if ancestors.len() == 256 {
                    return Err(Error("cyclic or excessively deep graph hierarchy".into()));
                }
                ancestors.push(parent);
                root = parent;
            }
            let owner = owners.get(&root).copied();
            actions.insert(
                id,
                SceneAction {
                    operands: actor.operands.clone(),
                    effect: actor.effect(),
                    owner,
                    parameter_owner: owner,
                    ancestors,
                    owned: actor.owned_slots().collect(),
                    ..SceneAction::default()
                },
            );
        }
        let reserved = self
            .objects
            .iter()
            .enumerate()
            .filter_map(|(i, object)| {
                let id = i as u32;
                match object.class {
                    6 => self.graph.links.contains_key(&id),
                    8 => self.graph.behaviors.contains_key(&id),
                    9 => self.graph.ports.contains_key(&id),
                    _ => true,
                }
                .then_some(id)
            })
            .collect();
        let expressions = self
            .operations
            .iter()
            .map(|(&id, op)| (id, op.into()))
            .collect();
        let game = game_bindings(self)?;
        self.bindings = Arc::new(SceneBindings::new(
            slots,
            actions,
            expressions,
            reserved,
            self.graph.links.keys().copied().collect(),
            game,
        )?);
        self.scene.validate()
    }
}

pub fn decode(bytes: &[u8]) -> Result<SceneResource> {
    from_document(Document::decode(bytes)?)
}

pub fn from_document(document: Document) -> Result<SceneResource> {
    let graph = super::behavior::decode(&document)?;
    let operations = super::operation::decode(&document)?;
    let parameters = super::parameter::decode(&document)?;
    let lifecycle = super::lifecycle::decode(&document)?;
    let mut structures = BTreeMap::new();
    let mut meshes = BTreeMap::new();
    let mut entities = BTreeMap::new();
    let mut groups = BTreeMap::new();
    let mut tables = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let mut attribute_types = Vec::new();
    let mut messages = Vec::new();
    for manager in &document.managers {
        let Some(chunk) = &manager.chunk else {
            continue;
        };
        if manager.guid == ATTRIBUTE_MANAGER {
            let Some(data) = chunk.section(0x52)? else {
                continue;
            };
            let mut cursor = Cursor::new(data);
            let category_count = cursor.count(4)?;
            let attribute_count = cursor.count(4)?;
            for _ in 0..category_count {
                if cursor.word()? != 0 {
                    cursor.string()?;
                    cursor.word()?;
                }
            }
            for _ in 0..attribute_count {
                attribute_types.push(if cursor.word()? == 0 {
                    None
                } else {
                    Some(AttributeType {
                        name: cursor.string()?,
                        parameter_type: [cursor.word()?, cursor.word()?],
                        category: cursor.word()? as i32,
                        compatible_class: cursor.word()?,
                        flags: cursor.word()?,
                    })
                });
            }
            cursor.finish()?;
        } else if manager.guid == MESSAGE_MANAGER {
            let Some(data) = chunk.section(0x53)? else {
                continue;
            };
            let mut cursor = Cursor::new(data);
            let count = cursor.count(4)?;
            for _ in 0..count {
                messages.push(cursor.string()?);
            }
            cursor.finish()?;
        }
    }
    for (index, object) in document.objects.iter().enumerate() {
        let index = index as u32;
        if let Some(structure) = super::parameter::structure(object)? {
            structures.insert(index, structure);
        }
        if object.class_id == 32 {
            meshes.insert(index, geometry::mesh(object)?);
        }
        if crate::value::is_child_class(object.class_id, 33) {
            entities.insert(index, geometry::entity(object)?);
        }
        if object.class_id == 52 {
            tables.insert(index, table::table(object)?);
        }
        // These classes derive from CKBeObject. Other classes reuse the
        // same section identifiers for unrelated purposes.
        if !matches!(object.class_id, 19 | 21 | 23 | 25 | 27 | 33..=43 | 52) {
            continue;
        }
        let Some(chunk) = &object.chunk else { continue };
        if object.class_id == 23 {
            let mut members = Vec::new();
            if let Some(data) = chunk.section(0xfffff)? {
                let mut cursor = Cursor::new(data);
                members = cursor.list(true)?;
                cursor.finish()?;
            }
            groups.insert(index, members);
        }
        let scripts = if let Some(data) = chunk.section(0x800)? {
            let mut cursor = Cursor::new(data);
            let scripts = cursor.list(true)?;
            cursor.finish()?;
            scripts
        } else {
            Vec::new()
        };
        let mut attributes = Vec::new();
        if let Some(data) = chunk.section(0x11)? {
            let mut cursor = Cursor::new(data);
            let refs = cursor.list(true)?;
            if cursor.word()? as usize != refs.len()
                || [cursor.word()?, cursor.word()?] != ATTRIBUTE_MANAGER
            {
                return invalid("invalid object attribute manager sequence");
            }
            for r in refs {
                attributes.push(Attribute {
                    kind: cursor.word()?,
                    parameter: reference(r),
                });
            }
            cursor.finish()?;
        }
        let priority = if let Some(data) = chunk.section(0x40)? {
            let mut cursor = Cursor::new(data);
            let version = cursor.word()?;
            let priority = if version & 0x10000000 != 0 {
                cursor.word()? as i32
            } else {
                0
            };
            cursor.finish()?;
            priority
        } else {
            0
        };
        let scene_flags = if let Some(data) = chunk.section(0x400)? {
            let mut cursor = Cursor::new(data);
            let flags = cursor.word()?;
            cursor.finish()?;
            Some(flags)
        } else {
            None
        };
        owners.insert(
            index,
            BehaviorOwner {
                scripts,
                attributes,
                priority,
                scene_flags,
            },
        );
    }
    let presentation = super::presentation::decode(&document.objects, &lifecycle)?;
    let objects = document
        .objects
        .into_iter()
        .map(|object| ballance_host::assets::scene::ObjectSlot {
            class: object.class_id,
            name: object.name,
        })
        .collect();
    let data = SceneData {
        objects,
        meshes,
        entities,
        groups,
        tables,
        parameters,
        structures,
        bindings: Default::default(),
        lifecycle: ballance_host::assets::lifecycle::SavedScene {
            descriptors: lifecycle
                .descriptors
                .into_iter()
                .map(|(id, d)| (id, d.flags))
                .collect(),
            settings: lifecycle.settings,
            environment: lifecycle.environment,
            level: lifecycle.level,
        },
        owners,
        attribute_types,
        messages,
        presentation,
    };
    let mut result = SceneResource {
        scene: Arc::new(data),
        graph,
        operations,
    };
    result.bind()?;
    Ok(result)
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO scene: {why}")))
}

pub fn game_bindings(source: &SceneResource) -> Result<ballance_host::binding::GameBindings> {
    let graph = &source.graph;
    let query = crate::query::Query::new(source);
    let mut game = ballance_host::binding::GameBindings {
        ball_fade: graph
            .behaviors
            .keys()
            .filter(|&&id| source.objects[id as usize].name == b"Fadeout Manager")
            .count()
            == 1,
        ..Default::default()
    };
    if let Ok(id) = query.script(b"Menu_Init")
        && let init = query.behavior(id)?
        && let Some(&language) = init
            .local_parameters
            .iter()
            .find(|&&p| query.name(p).is_ok_and(|name| name == b"Language ID"))
    {
        let mut labels = Vec::new();
        for &group in &init.children {
            if !query.name(group)?.starts_with(b"Strings ") {
                continue;
            }
            for &id in &query.behavior(group)?.children {
                let b = query.behavior(id)?;
                if b.effect() != Some(ballance_host::binding::Effect::GetCell)
                    || b.input_parameters
                        .get(1)
                        .and_then(|&id| query.source(id).ok())
                        != Some(language)
                {
                    continue;
                }
                let row = source.parameters.value(b.input_parameters[0])?.as_int()?;
                labels.push((row, b.output_parameters[0]));
            }
        }
        game.menu_text = Some(ballance_host::binding::MenuText { language, labels });
    }
    for (&id, script) in &graph.behaviors {
        if script.flags & 2 != 0
            && matches!(
                query.name(id)?,
                b"P_Extra_Life_Particle_Blob Script" | b"P_Extra_Life_Particle_Fizz Script"
            )
        {
            let emitter = query.unique(
                query.descendants(id)?.into_iter().filter(|n| {
                    graph.behaviors[n].effect()
                        == Some(ballance_host::binding::Effect::SphericalParticleSystem)
                }),
                "extra-life particle emitter",
            )?;
            game.extra_life_emitters.push((id, emitter));
        }
    }
    Ok(game)
}
