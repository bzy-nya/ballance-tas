//! Objects, game resources and behavior definitions for one native scene.
mod look_at;
pub mod object_refs;
pub(crate) use look_at::orient;

use crate::mechanism::{
    extra_life::ExtraLife, fan::Fan, moving_fixture::MovingFixture, platform::Platform,
    point::PointCrystal, transformation::Transformation,
};
use ballance_host::{
    Error, Result,
    assets::{
        geometry::{Entity, Mesh},
        lifecycle::SavedScene,
        parameter::{Parameters, Structure},
        scene::{AttributeType, BehaviorOwner, ObjectSlot, Presentation, SceneResource},
        table::Table,
    },
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Debug)]
pub struct NativeScene {
    pub(crate) scene: Arc<SceneResource>,
    pub(crate) map: Option<Arc<crate::level::placement::MapLayout>>,
    pub(crate) mechanism: Option<Mechanism>,
    pub(crate) ball: Option<Arc<crate::ball::BallEffects>>,
    pub(crate) sound: Option<Arc<crate::sound::SoundEffects>>,
    pub(crate) music: Option<Arc<crate::music::Music>>,
    pub(crate) menu: Option<Arc<crate::menu::Menu>>,
    pub(crate) menu_background: Option<Arc<crate::menu_background::MenuBackground>>,
    pub(crate) opening: Option<Arc<crate::opening::Opening>>,
    pub(crate) setup: Option<Arc<crate::level::setup::LevelSetup>>,
    pub(crate) level_gameplay: Option<Arc<crate::level::LevelGameplay>>,
    pub(crate) base: Option<Arc<crate::game::Base>>,
    pub(crate) emitters: BTreeMap<u32, crate::particles::ParticleSource>,
    pub(crate) references: BTreeMap<u32, object_refs::ObjectReferences>,
}

impl std::ops::Deref for NativeScene {
    type Target = SceneResource;
    fn deref(&self) -> &SceneResource {
        &self.scene
    }
}

impl NativeScene {
    /// Construct an empty native scene with no authored objects or controllers.
    pub fn empty() -> Self {
        Self {
            scene: Arc::new(SceneResource::default()),
            map: None,
            mechanism: None,
            ball: None,
            sound: None,
            music: None,
            menu: None,
            menu_background: None,
            opening: None,
            setup: None,
            level_gameplay: None,
            base: None,
            emitters: BTreeMap::new(),
            references: BTreeMap::new(),
        }
    }

    pub fn scene(&self) -> &Arc<SceneResource> {
        &self.scene
    }

    /// Base controller which receives game flow messages.
    pub fn level_event_owner(&self) -> Option<u32> {
        self.base.as_ref().map(|base| base.startup.events)
    }

    /// Edit scene data while preserving the object slots and bindings used by the level controllers.
    pub fn prepare(
        &mut self,
        transform: impl FnOnce(&mut SceneResource) -> Result<()>,
    ) -> Result<()> {
        let mut scene = (*self.scene).clone();
        transform(&mut scene)?;
        if scene.objects.len() != self.objects.len()
            || scene.owners != self.owners
            || !Arc::ptr_eq(&scene.bindings, &self.bindings)
            || self
                .map
                .as_ref()
                .is_some_and(|layout| !layout.valid(&scene))
        {
            return Err(Error(
                "scene topology edits require transfer for native assets".into(),
            ));
        }
        self.scene = Arc::new(scene);
        Ok(())
    }

    pub(crate) fn is_entry(&self, slot: u32) -> bool {
        if self.sound.as_ref().is_some_and(|d| d.controller == slot)
            || self.setup.as_ref().is_some_and(|d| d.controller == slot)
        {
            return true;
        }
        if self.music.as_ref().is_some_and(|d| d.controller == slot)
            || self
                .menu
                .as_ref()
                .is_some_and(|d| d.controllers().contains(&slot))
            || self
                .base
                .as_ref()
                .is_some_and(|d| d.controllers().contains(&slot))
            || self
                .opening
                .as_ref()
                .is_some_and(|intro| intro.actors().contains(&slot))
            || self
                .menu_background
                .as_ref()
                .is_some_and(|menu| menu.actors().contains(&slot))
            || self
                .ball
                .as_ref()
                .is_some_and(|d| d.actors().any(|id| id == slot))
            || self
                .level_gameplay
                .as_ref()
                .is_some_and(|l| l.controllers().contains(&slot))
            || self.emitters.contains_key(&slot)
            || self.references.contains_key(&slot)
        {
            return true;
        }
        match &self.mechanism {
            Some(Mechanism::ExtraLife(life)) => life.actors().contains(&slot),
            Some(Mechanism::PointCrystal(c)) => c.controller == slot,
            Some(Mechanism::Transformation(t)) => t.controller == slot,
            Some(Mechanism::Finish(f)) => f.controller == slot,
            Some(Mechanism::Fan(f)) => f.actors().contains(&slot),
            Some(Mechanism::MovingFixture(f)) => f.controller == slot,
            Some(Mechanism::Platform(p)) => p.controller == slot,
            None => false,
        }
    }
}

/// Object IDs and references are local to this scene until Core instantiates it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<ObjectSlot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meshes: BTreeMap<u32, Mesh>,
    pub entities: BTreeMap<u32, Entity>,
    pub groups: BTreeMap<u32, Vec<u32>>,
    pub tables: BTreeMap<u32, Table>,
    pub parameters: Parameters,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub structures: BTreeMap<u32, Structure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::level::placement::MapLayout>,
    #[serde(default, skip_serializing_if = "Gameplay::is_empty")]
    pub gameplay: Gameplay,
    pub descriptors: BTreeMap<u32, u32>,
    pub settings: Option<[u32; 9]>,
    pub environment: u32,
    pub level: Option<u32>,
    pub owners: BTreeMap<u32, BehaviorOwner>,
    pub attribute_types: Vec<Option<AttributeType>>,
    pub messages: Vec<Vec<u8>>,
    pub presentation: Presentation,
}

impl Scene {
    pub fn load(self) -> Result<NativeScene> {
        if (self.gameplay.setup.is_some() || self.gameplay.level_gameplay.is_some() || self.gameplay.base.is_some())
            && self.parameters.entries.values().any(|p| !matches!(p,
                ballance_host::assets::parameter::Parameter::Data { destinations, .. } if destinations.is_empty()))
        {
            return Err(Error("native level state requires directly stored values".into()));
        }
        let resource = SceneResource {
            objects: self.slots,
            meshes: self.meshes,
            entities: self.entities,
            groups: self.groups,
            tables: self.tables,
            parameters: self.parameters,
            structures: self.structures,
            bindings: Default::default(),
            lifecycle: SavedScene {
                descriptors: self.descriptors,
                settings: self.settings,
                environment: self.environment,
                level: self.level,
            },
            owners: self.owners,
            attribute_types: self.attribute_types,
            messages: self.messages,
            presentation: self.presentation,
        };
        if self
            .layout
            .as_ref()
            .is_some_and(|map| !map.valid(&resource))
        {
            return Err(Error("invalid map sector or respawn references".into()));
        }
        let mut scene = self.gameplay.bind(resource)?;
        scene.map = self.layout.map(Arc::new);
        Ok(scene)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mechanism {
    Finish(Arc<crate::mechanism::finish::FinishBalloon>),
    Transformation(Arc<Transformation>),
    ExtraLife(Arc<ExtraLife>),
    PointCrystal(Arc<PointCrystal>),
    Fan(Arc<Fan>),
    Platform(Arc<Platform>),
    MovingFixture(Arc<MovingFixture>),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gameplay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanism: Option<Mechanism>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ball: Option<Arc<crate::ball::BallEffects>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<Arc<crate::opening::Opening>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<Arc<crate::music::Music>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<Arc<crate::sound::SoundEffects>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vacant_slots: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<Arc<crate::menu::Menu>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_background: Option<Arc<crate::menu_background::MenuBackground>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Arc<crate::level::setup::LevelSetup>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_gameplay: Option<Arc<crate::level::LevelGameplay>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<Arc<crate::game::Base>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<u32, Vec<u32>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub emitters: BTreeMap<u32, crate::particles::ParticleSource>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub references: BTreeMap<u32, object_refs::ObjectReferences>,
}

impl Gameplay {
    pub fn is_empty(&self) -> bool {
        self.setup.is_none()
            && self.level_gameplay.is_none()
            && self.music.is_none()
            && self.sound.is_none()
            && self.vacant_slots.is_empty()
            && self.menu.is_none()
            && self.base.is_none()
            && self.opening.is_none()
            && self.menu_background.is_none()
            && self.mechanism.is_none()
            && self.ball.is_none()
            && self.emitters.is_empty()
            && self.references.is_empty()
            && self.members.is_empty()
    }

    pub fn bind(self, resource: SceneResource) -> Result<NativeScene> {
        if self.setup.as_ref().is_some_and(|d| !d.valid(&resource)) {
            return Err(Error("invalid level initialization resources".into()));
        }
        let mut handles = std::collections::BTreeSet::new();
        if self.emitters.iter().any(|(&actor, e)| {
            !handles.insert(e.handle)
                || !e.valid(actor, &resource)
                || self.references.contains_key(&actor)
        }) {
            return Err(Error("invalid scene particle source".into()));
        }
        if !self.references.iter().all(|(&slot, refs)| {
            resource.owners.values().any(|o| o.scripts.contains(&slot)) && refs.validate(&resource)
        }) {
            return Err(Error("invalid scene object references".into()));
        }
        if self.ball.as_ref().is_some_and(|p| {
            !p.valid(&resource)
                || p.actors()
                    .any(|id| self.references.contains_key(&id) || self.emitters.contains_key(&id))
        }) {
            return Err(Error("invalid ball fragment resources".into()));
        }
        if self.level_gameplay.as_ref().is_some_and(|d| {
            !d.valid(&resource)
                || d.controllers()
                    .iter()
                    .any(|id| self.references.contains_key(id) || self.emitters.contains_key(id))
        }) {
            return Err(Error("invalid in-game controller bindings".into()));
        }
        if self.base.as_ref().is_some_and(|d| {
            !d.valid(&resource)
                || self.level_gameplay.is_some()
                || d.controllers()
                    .iter()
                    .any(|id| self.references.contains_key(id) || self.emitters.contains_key(id))
        }) {
            return Err(Error("invalid resource loading definitions".into()));
        }
        if self.sound.as_ref().is_some_and(|d| {
            !d.valid(&resource)
                || self
                    .music
                    .as_ref()
                    .is_none_or(|m| m.owner != d.owner || m.controller == d.controller)
        }) || !self.vacant_slots.windows(2).all(|ids| ids[0] < ids[1])
            || self
                .vacant_slots
                .iter()
                .any(|&id| id as usize >= resource.objects.len())
        {
            return Err(Error("invalid game sound or reserved object slots".into()));
        }
        if self.music.as_ref().is_some_and(|m| {
            !m.valid(&resource)
                || self.menu.is_some()
                || self.references.contains_key(&m.controller)
                || self.emitters.contains_key(&m.controller)
        }) {
            return Err(Error("invalid music resources".into()));
        }
        if self.menu.as_ref().is_some_and(|m| {
            !m.valid(&resource)
                || self.base.is_some()
                || self.level_gameplay.is_some()
                || m.controllers()
                    .iter()
                    .any(|id| self.references.contains_key(id) || self.emitters.contains_key(id))
        }) {
            return Err(Error("invalid menu setup resources".into()));
        }
        let mut resource = resource;
        if !self
            .references
            .keys()
            .chain(self.emitters.keys())
            .chain(self.emitters.values().map(|e| &e.handle))
            .all(|id| self.members.contains_key(id))
            || self.members.iter().any(|(&id, v)| {
                id as usize >= resource.objects.len()
                    || v.iter().any(|&n| n as usize >= resource.objects.len())
            })
        {
            return Err(Error("invalid scene template ownership".into()));
        }
        let mut game = ballance_host::binding::GameBindings::default();
        game.ball_fade = self.level_gameplay.is_some();
        game.startup_message = self.base.as_ref().map(|d| d.startup.message);
        game.menu_text = self.menu.as_ref().map(|m| m.setup.labels.clone());
        let mut controllers = match &self.mechanism {
            Some(Mechanism::ExtraLife(life)) => {
                if !life.valid(&resource) {
                    return Err(Error("invalid extra life resources".into()));
                }
                for actor in life.bursts {
                    let emitter = self
                        .emitters
                        .get(&actor)
                        .filter(|e| e.shape == crate::particles::Shape::Spherical)
                        .ok_or_else(|| Error("missing life pickup burst emitter".into()))?;
                    game.extra_life_emitters.push((actor, emitter.handle));
                }
                life.actors().to_vec()
            }
            Some(Mechanism::Platform(def)) => {
                if !def.valid(&resource, &self.emitters) {
                    return Err(Error("invalid platform definition".into()));
                }
                vec![def.controller]
            }
            Some(Mechanism::MovingFixture(def)) => {
                def.validate(&resource)?;
                vec![def.controller]
            }
            Some(Mechanism::Finish(def)) => {
                if !def.valid(&resource) {
                    return Err(Error("invalid finish balloon".into()));
                }
                vec![def.controller]
            }
            Some(Mechanism::Transformation(def)) => {
                if !def.valid(&resource) {
                    return Err(Error("invalid transformation resources".into()));
                }
                vec![def.controller]
            }
            Some(Mechanism::PointCrystal(def)) => {
                if !def.valid(&resource) {
                    return Err(Error("invalid point crystal resources".into()));
                }
                vec![def.controller]
            }
            Some(Mechanism::Fan(def)) => {
                if !def.valid(&resource) {
                    return Err(Error("invalid fan resources".into()));
                }
                def.actors().to_vec()
            }
            None => Vec::new(),
        };
        controllers.extend(self.setup.iter().map(|d| d.controller));
        controllers.extend(self.music.iter().map(|d| d.controller));
        controllers.extend(self.sound.iter().map(|d| d.controller));
        controllers.extend(self.menu.iter().flat_map(|d| d.controllers()));
        controllers.extend(self.level_gameplay.iter().flat_map(|d| d.controllers()));
        controllers.extend(self.base.iter().flat_map(|d| d.controllers()));
        if let Some(pieces) = &self.ball {
            controllers.extend(pieces.actors());
        }
        if let Some(bg) = &self.menu_background {
            if self.mechanism.is_some() || self.opening.is_some() || !bg.valid(&resource) {
                return Err(Error("invalid menu background".into()));
            }
            controllers.extend(bg.actors());
        }
        if let Some(intro) = &self.opening {
            if self.mechanism.is_some() || !intro.valid(&resource) {
                return Err(Error("invalid opening scene".into()));
            }
            controllers.extend(intro.actors());
        }
        if resource
            .owners
            .values()
            .flat_map(|owner| &owner.scripts)
            .any(|id| {
                !controllers.contains(id)
                    && !self.references.contains_key(id)
                    && !self.emitters.contains_key(id)
            })
        {
            return Err(Error("unbound scene controller".into()));
        }
        // Controllers with no dependent template objects still have a scene identity.
        let mut members = self.members;
        for id in controllers {
            members.entry(id).or_default();
        }
        resource.bindings = Arc::new(ballance_host::binding::SceneBindings {
            reserved: (0..resource.objects.len() as u32)
                .filter(|id| self.vacant_slots.binary_search(id).is_err())
                .collect(),
            trail_actors: self
                .emitters
                .iter()
                .filter_map(|(&actor, e)| {
                    (e.shape == crate::particles::Shape::Trail).then_some(actor)
                })
                .collect(),
            template_members: members,
            game,
            ..Default::default()
        });
        resource.validate()?;
        Ok(NativeScene {
            scene: Arc::new(resource),
            map: None,
            emitters: self.emitters,
            mechanism: self.mechanism,
            ball: self.ball,
            opening: self.opening,
            menu_background: self.menu_background,
            setup: self.setup,
            level_gameplay: self.level_gameplay,
            sound: self.sound,
            music: self.music,
            menu: self.menu,
            base: self.base,
            references: self.references,
        })
    }
}
