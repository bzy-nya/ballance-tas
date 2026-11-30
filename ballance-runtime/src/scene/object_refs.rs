//! Object names that a loaded game resource resolves when it is initialized.
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{SceneContext, parameters::ParameterView, value::is_child_class},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedObject {
    pub name: Vec<u8>,
    pub class: u32,
    pub output: u32,
}
impl NamedObject {
    pub(crate) fn bind(&self, p: &mut ParameterView<'_>, scene: &SceneContext) -> Result<()> {
        let kind = p.read_with(self.output, |v| Ok(v.guid))?;
        let id = scene.find_global(&self.name, self.class);
        p.write(self.output, Value::object(kind, id))
    }
}

/// Some resources bind the current ball through CurrentLevel before looking up
/// their remaining game objects. The table may still be empty during loading.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BallReference {
    pub class: u32,
    pub level_table: u32,
    pub output: u32,
    pub objects: Vec<NamedObject>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectReferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<Startup>,

    pub objects: Vec<NamedObject>,
    pub ball: Option<BallReference>,
    pub initially_requested: bool,
}

/// Additional state initialized by the two shared managers at startup.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Startup {
    Sound {
        manager: u32,
    },
    Gameplay {
        settings: u32,
        god_mode: u32,
        debug_mode: u32,
        interface: Vec<NamedObject>,
    },
}

impl ObjectReferences {
    pub(crate) fn validate(&self, scene: &SceneResource) -> bool {
        let valid = |id| scene.parameters.entries.contains_key(&id);
        self.objects
            .iter()
            .all(|r| !r.name.is_empty() && valid(r.output))
            && self.ball.as_ref().is_none_or(|b| {
                valid(b.level_table)
                    && valid(b.output)
                    && b.objects
                        .iter()
                        .all(|r| !r.name.is_empty() && valid(r.output))
            })
            && match &self.startup {
                None => true,
                Some(Startup::Sound { manager }) => scene
                    .owners
                    .values()
                    .any(|owner| owner.scripts.contains(manager)),
                Some(Startup::Gameplay {
                    settings,
                    god_mode,
                    debug_mode,
                    interface,
                }) => {
                    [settings, god_mode, debug_mode]
                        .iter()
                        .all(|&&id| valid(id))
                        && interface
                            .iter()
                            .all(|r| !r.name.is_empty() && valid(r.output))
                }
            }
    }
    pub(crate) fn bind(
        &self,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let scene = game.scene.borrow();
        for r in &self.objects {
            r.bind(p, &scene)?;
        }
        if let Some(ball) = &self.ball {
            let Some(table) = p.read_with(ball.level_table, Value::object_id)? else {
                return Ok(());
            };
            let table = scene
                .tables
                .get(&table)
                .ok_or_else(|| Error("missing CurrentLevel table".into()))?;
            let Some(value) = table.cell_value(0, 2, game.parameters)? else {
                return Ok(());
            };
            let kind = p.read_with(ball.output, |v| Ok(v.guid))?;
            let object = value.object_id()?.filter(|&id| {
                scene
                    .object(id)
                    .is_ok_and(|v| is_child_class(v.class, ball.class))
            });
            p.write(ball.output, Value::object(kind, object))?;
            for r in &ball.objects {
                r.bind(p, &scene)?;
            }
        }
        match &self.startup {
            Some(Startup::Sound { manager }) => {
                let actor = scene.resolve(game.key, *manager)?;
                drop(scene);
                game.request(actor, true, true, true)?;
            }
            Some(Startup::Gameplay {
                settings,
                god_mode,
                debug_mode,
                interface,
            }) => {
                let Some(settings) = p
                    .read_with(*settings, Value::object_id)?
                    .and_then(|id| scene.tables.get(&id))
                else {
                    return Ok(());
                };
                for (column, output) in [(6, *god_mode), (7, *debug_mode)] {
                    let Some(value) = settings.cell_value(0, column, game.parameters)? else {
                        return Ok(());
                    };
                    p.write(output, value)?;
                }
                for object in interface {
                    object.bind(p, &scene)?;
                }
            }
            None => {}
        }
        Ok(())
    }
}
