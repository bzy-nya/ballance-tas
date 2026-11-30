//! Convert object chunks into live scene assets and initial values.
use super::{
    animation, appearance, curve3d, entity2d, geometry,
    lifecycle::{InitialState, SavedScene},
    media,
    nmo::{Cursor, Object},
    table,
};
use crate::{Error, Result};
use ballance_host::assets::scene::{Initial, Presentation};
use std::collections::BTreeMap;
pub(super) fn decode(objects: &[Object], lifecycle: &SavedScene) -> Result<Presentation> {
    let mut presentation = Presentation::default();
    let saved_slots: BTreeMap<_, _> = objects
        .iter()
        .enumerate()
        .map(|(slot, object)| (object.saved_id, slot as u32))
        .collect();
    for (id, object) in objects.iter().enumerate() {
        let id = id as u32;
        let deps = deletion_dependencies(object)?;
        if !deps.is_empty() {
            presentation.deletion_dependencies.insert(id, deps);
        }
        if hidden(object) {
            presentation.hidden.insert(id);
        }
        if let Some(value) = media::sound(object)? {
            presentation.sounds.insert(id, value);
        }
        if let Some(value) = entity2d::overlay(object)? {
            presentation.overlays.insert(id, value);
        }
        if let Some(value) = appearance::material(object)? {
            presentation.materials.insert(id, value);
        }
        if let Some(value) = appearance::texture(object)? {
            presentation.textures.insert(id, value);
        }
        if let Some(value) = appearance::sprite_3d(object)? {
            presentation.sprites_3d.insert(id, value);
        }
        if let Some(value) = appearance::camera(object)? {
            presentation.cameras.insert(id, value);
        }
        if let Some(target) = appearance::camera_target(object)? {
            presentation.camera_targets.insert(id, target);
        }
        if let Some(value) = appearance::light(object)? {
            presentation.lights.insert(id, value);
        }
        match animation::animation(object) {
            Ok(Some(value)) => {
                presentation.animations.insert(id, Ok(value));
            }
            Err(error) => {
                presentation.animations.insert(id, Err(error.0));
            }
            Ok(None) => (),
        }
        if object.class_id == 18 {
            let tracks = object
                .chunk
                .as_ref()
                .map(|chunk| chunk.section(0x1000))
                .transpose()?
                .flatten()
                .map(|data| super::nmo::Cursor::new(data).list(true))
                .transpose()?
                .unwrap_or_default();
            let tracks = tracks
                .into_iter()
                .filter_map(super::geometry::reference)
                .collect::<Vec<_>>();
            if tracks
                .iter()
                .any(|&slot| objects.get(slot as usize).is_none_or(|o| o.class_id != 15))
            {
                return Err(crate::Error("invalid keyed animation member".into()));
            }
            presentation.animation_groups.insert(id, tracks);
        }
        if object.class_id == 43
            && let Some(value) = curve3d::path(object)?
        {
            presentation.paths.insert(id, value);
        }
        if object.class_id == 36
            && let Some(value) = curve3d::waypoint(object)?
        {
            presentation.waypoints.insert(id, value);
        }
        if let Some(initial) = lifecycle
            .descriptors
            .get(&id)
            .and_then(|d| d.initial.as_ref())
        {
            let decoded = initial_state(object, initial, &saved_slots)
                .unwrap_or_else(|error| Initial::Unavailable(error.0));
            presentation.initial.insert(id, decoded);
        }
    }
    Ok(presentation)
}
pub fn hidden(object: &Object) -> bool {
    object.chunk.as_ref().is_some_and(|chunk| {
        chunk.section(4).ok().flatten().is_some() || chunk.section(0x18).ok().flatten().is_some()
    })
}

fn initial_state(
    object: &Object,
    saved: &InitialState,
    saved_slots: &BTreeMap<u32, u32>,
) -> Result<Initial> {
    let local_slot = |id: u32| -> Result<u32> {
        if saved.file_relative {
            return ((id as usize) < saved_slots.len())
                .then_some(id)
                .ok_or_else(|| Error(format!("initial slot {id} outside scene")));
        }
        saved_slots
            .get(&id)
            .copied()
            .ok_or_else(|| Error(format!("unknown initial object {id}")))
    };
    let mut object = object.clone();
    object.chunk = Some(saved.chunk.clone());
    if object.class_id == 52 {
        let mut table = table::table(&object)?;
        for cell in table.rows.iter_mut().flatten() {
            if let table::Cell::Object(Some(id)) | table::Cell::Parameter(Some(id)) = cell {
                *id = local_slot(*id)?;
            }
        }
        Ok(Initial::Table(table))
    } else if crate::value::is_child_class(object.class_id, 27) {
        let mut overlay =
            entity2d::overlay(&object)?.ok_or_else(|| Error("missing 2D initial state".into()))?;
        overlay.parent = overlay.parent.map(local_slot).transpose()?;
        overlay.material = overlay.material.map(local_slot).transpose()?;
        Ok(Initial::Overlay(overlay, hidden(&object)))
    } else if crate::value::is_child_class(object.class_id, 33) {
        Ok(Initial::Matrix(geometry::entity(&object)?.world_matrix))
    } else {
        Err(Error(format!(
            "initial state restoration for class {} is not implemented",
            object.class_id
        )))
    }
}

fn deletion_dependencies(object: &Object) -> Result<Vec<u32>> {
    let Some(chunk) = &object.chunk else {
        return Ok(Vec::new());
    };
    // RCKMaterial::PrepareDependencies calls the effect parameter's
    // dependency method even when no texture dependency is selected
    // (CK2_3D.dll 0x10065e61–0x10065e85).
    if object.class_id == 30 {
        return chunk.section(0x10000)?.map_or(Ok(Vec::new()), |section| {
            let parameter = Cursor::new(section).word()?;
            Ok(geometry::reference(parameter).into_iter().collect())
        });
    }
    // RCK3dEntity::PrepareDependencies visits the saved object animation
    // array under dependency bit 4 (CK2_3D.dll 0x1000b5b2–0x1000b605).
    if crate::value::is_child_class(object.class_id, 33) {
        if let Some(section) = chunk.section(0x2000)? {
            let mut cursor = Cursor::new(section);
            let count = cursor.count(4)?;
            let mut dependencies = Vec::with_capacity(count);
            for _ in 0..count {
                dependencies.extend(geometry::reference(cursor.word()?));
            }
            return Ok(dependencies);
        }
    }
    Ok(Vec::new())
}
