//! Draw descriptions for the guest's screen-space entities.
use super::scene::SceneView;
use bevy::prelude::*;
use std::collections::BTreeMap;
use virtools_runtime::{
    assets::{entity2d::Entity2d, parameter::Value},
    context::{ContextObject, SceneContext},
    parameters::ParameterContext,
};

mod text;
use text::BoundText;

pub struct Overlay {
    pub bounds: [f32; 4],
    pub image: Option<Handle<Image>>,
    pub uv: [f32; 4],
    pub color: [f32; 4],
    pub text: Option<Label>,
}

pub struct Label {
    pub text: String,
    pub color: [f32; 4],
    pub size: f32,
    pub alignment: u32,
    pub wrap: bool,
}

fn vec4(value: &Value) -> Option<[f32; 4]> {
    value.float_values().ok()?.try_into().ok()
}

pub fn collect(
    scene: &SceneContext,
    parameters: &ParameterContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
) -> Vec<Overlay> {
    collect_filtered(scene, parameters, view, images, |_| true)
}

pub fn collect_filtered(
    scene: &SceneContext,
    parameters: &ParameterContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    show: impl FnMut(u32) -> bool,
) -> Vec<Overlay> {
    collect_with_material_override(scene, parameters, view, images, show, None)
}

/// Replace one sprite's material while retaining its layer and text.
pub fn collect_with_material_override(
    scene: &SceneContext,
    parameters: &ParameterContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    mut show: impl FnMut(u32) -> bool,
    material_override: Option<(u32, u32)>,
) -> Vec<Overlay> {
    let mut labels = BTreeMap::<_, Vec<_>>::new();
    for ((resource, node), binding) in &scene.render_bindings {
        let Some(behavior) = scene
            .resources
            .get(resource)
            .and_then(|r| r.source.graph.behaviors.get(node))
        else {
            continue;
        };
        if behavior.prototype == Some([0x055b29fe, 0x662d5ca0])
            && let Some(text) = BoundText::read(
                binding,
                scene,
                parameters,
                behavior.version.unwrap_or_default(),
            )
        {
            labels.entry(binding.target).or_default().push(text);
        }
    }

    let mut layers = Vec::new();
    for (&id, entity) in &scene.entities_2d {
        if !show(id) || !scene.visible_2d(id).unwrap_or(false) {
            continue;
        }
        let (Ok(object), Ok(bounds)) = (scene.object(id), scene.rect_2d(id)) else {
            continue;
        };
        if !bounds.iter().all(|x| x.is_finite()) || bounds[2] <= bounds[0] || bounds[3] <= bounds[1]
        {
            continue;
        }

        let order = (entity.flags & 0x40 == 0, entity.z_order, id);
        let material = material_override
            .filter(|&(target, _)| target == id)
            .map(|(_, material)| material);
        let mut sprite = entity_sprite(scene, view, images, object, entity, bounds, material);
        sprite.text = object
            .properties
            .get("text")
            .and_then(|value| value.string().ok())
            .map(|text| Label {
                text: decode_text(text),
                alignment: 0,
                wrap: true,
                color: object
                    .properties
                    .get("text_color")
                    .and_then(vec4)
                    .unwrap_or([1.; 4]),
                size: object
                    .properties
                    .get("font_size")
                    .and_then(|v| v.as_int().ok())
                    .filter(|&size| size > 0)
                    .map_or(16., |size| size as f32),
            });
        if sprite.image.is_some() || sprite.text.is_some() || sprite.color[3] > 0. {
            layers.push((order, sprite));
        }
        for label in labels.remove(&id).into_iter().flatten() {
            if let Some(glyphs) = label.draw(scene, parameters, view, images, bounds) {
                layers.extend(glyphs.into_iter().map(|glyph| (order, glyph)));
            } else if !label.bytes().is_empty() {
                layers.push((
                    order,
                    Overlay {
                        bounds,
                        image: None,
                        uv: [0.; 4],
                        color: [0.; 4],
                        text: Some(Label {
                            text: decode_text(label.bytes()),
                            alignment: 0,
                            wrap: true,
                            color: label.color(),
                            size: ((bounds[3] - bounds[1]) * 0.55).clamp(10., 30.),
                        }),
                    },
                ));
            }
        }
    }
    layers.sort_by_key(|(key, _)| *key);
    layers.into_iter().map(|(_, layer)| layer).collect()
}

/// Draw a live entity's sprite at the supplied bounds, optionally with a different material.
pub fn sprite(
    scene: &SceneContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    id: u32,
    bounds: [f32; 4],
    material_override: Option<u32>,
) -> Option<Overlay> {
    let object = scene.object(id).ok()?;
    let entity = scene.entities_2d.get(&id)?;
    Some(entity_sprite(
        scene,
        view,
        images,
        object,
        entity,
        bounds,
        material_override,
    ))
}

fn entity_sprite(
    scene: &SceneContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    object: &ContextObject,
    entity: &Entity2d,
    bounds: [f32; 4],
    material_override: Option<u32>,
) -> Overlay {
    let mut image = None;
    let mut color = [0.; 4];
    let material = material_override.or_else(|| {
        if let Some(value) = object.properties.get("material") {
            value.object_id().ok().flatten()
        } else {
            entity.material
        }
    });
    if let Some(material) = material.and_then(|id| scene.object(id).ok()) {
        let source = scene.resources.get(&material.resource);
        let authored = source.and_then(|r| r.source.material(material.local).ok().flatten());
        color = material
            .properties
            .get("diffuse")
            .and_then(vec4)
            .or_else(|| authored.as_ref().map(|material| material.diffuse))
            .unwrap_or([1.; 4]);
        // A live texture property can explicitly clear the authored slot.
        let texture = if let Some(value) = material.properties.get("texture") {
            value.object_id().ok().flatten()
        } else {
            authored
                .and_then(|material| material.texture)
                .and_then(|local| source?.mapping.get(local as usize).copied())
        };
        if let Some(id) = texture {
            if let Some(handle) = view.overlay_image(scene, id, images) {
                image = Some(handle);
            } else {
                color = [0.; 4];
            }
        }
    }
    let mut uv = object
        .properties
        .get("source_rect")
        .and_then(vec4)
        .unwrap_or(entity.source);
    if object.name.starts_with(b"Interface_")
        && let Some(texture) = image.as_ref().and_then(|handle| images.get(handle))
    {
        inset_atlas_tile(&mut uv, texture.width(), texture.height());
    }
    Overlay {
        bounds,
        image,
        uv,
        color,
        text: None,
    }
}

/// Placement of host-added text within its guest rectangle.
pub enum TextAnchor {
    Center,
    BottomLeft,
}

/// Draw text in a host-added control using a font already loaded by the game.
pub fn atlas_text(
    scene: &SceneContext,
    parameters: &ParameterContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    font_name: &[u8],
    text: &str,
    bounds: [f32; 4],
) -> Vec<Overlay> {
    atlas_text_anchored(
        scene,
        parameters,
        view,
        images,
        font_name,
        text,
        bounds,
        TextAnchor::Center,
    )
}

pub fn atlas_text_anchored(
    scene: &SceneContext,
    parameters: &ParameterContext,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    font_name: &[u8],
    text: &str,
    bounds: [f32; 4],
    anchor: TextAnchor,
) -> Vec<Overlay> {
    let bytes = if text.chars().all(|ch| ch as u32 <= 255) {
        text.chars().map(|ch| ch as u8).collect()
    } else {
        text.as_bytes().to_vec()
    };
    let font = scene.fonts.iter().find(|font| font.name == font_name);
    let alignment = match anchor {
        TextAnchor::Center => 0,
        TextAnchor::BottomLeft => 1 | 8,
    };
    BoundText::for_overlay(&bytes, font, alignment)
        .draw(scene, parameters, view, images, bounds)
        .unwrap_or_default()
}

fn inset_atlas_tile(uv: &mut [f32; 4], width: u32, height: u32) {
    for (axis, size) in [width, height].into_iter().enumerate() {
        let half_texel = 0.5 / size as f32;
        let inset = half_texel
            .min((uv[axis + 2] - uv[axis]).abs() * 0.25)
            .copysign(uv[axis + 2] - uv[axis]);
        uv[axis] += inset;
        uv[axis + 2] -= inset;
    }
}

fn decode_text(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.replace('\x08', "|");
    }
    bytes
        .iter()
        .copied()
        .map(|b| if b == 8 { '|' } else { char::from(b) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use virtools_runtime::assets::parameter::COLOR;

    #[test]
    fn runtime_material_overrides_the_saved_overlay_material() {
        let mut scene = SceneContext::default();
        let button = scene.create(27, b"button".to_vec(), "test", true).unwrap();
        let base = scene.create(30, b"base".to_vec(), "test", true).unwrap();
        let hover = scene.create(30, b"hover".to_vec(), "test", true).unwrap();
        for (material, color) in [(base, [1., 0., 0., 1.]), (hover, [0., 1., 0., 1.])] {
            scene
                .object_mut(material)
                .unwrap()
                .properties
                .insert("diffuse".into(), Value::floats(COLOR, color));
        }
        scene.entities_2d.get_mut(&button).unwrap().material = Some(base);
        let params = ParameterContext::default();
        let mut view = SceneView::default();
        let mut images = Assets::default();
        assert_eq!(
            collect(&scene, &params, &mut view, &mut images)[0].color,
            [1., 0., 0., 1.]
        );

        for material in [Some(hover), None] {
            scene.object_mut(button).unwrap().properties.insert(
                "material".into(),
                Value::object([0x55ab12cd, 0x22ae6a8b], material),
            );
            let overlays = collect(&scene, &params, &mut view, &mut images);
            if material.is_some() {
                assert_eq!(overlays[0].color, [0., 1., 0., 1.]);
            } else {
                assert!(overlays.is_empty());
            }
        }
    }
}
