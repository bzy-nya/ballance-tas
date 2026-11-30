//! Read the original opening's logo, sprites, materials and animation tracks.
use super::SceneResource;
use ballance_runtime::{
    opening::{Cloud, ColorFade, Opening},
    scene::Gameplay,
};
use virtools_runtime::{Error, Result};
pub fn opening(source: &SceneResource) -> Result<Gameplay> {
    extract(source).ok_or_else(|| Error("unrecognized opening animation".into()))
}
fn extract(s: &SceneResource) -> Option<Gameplay> {
    if !s.operations.is_empty() {
        return None;
    }
    let root = |n: &[u8]| s.find(n, 8).ok();
    let node = |id| s.graph.behaviors.get(&id);
    let val = |id, i: usize| s.parameters.value(*node(id)?.input_parameters.get(i)?).ok();
    let duration = |n| Some(f32::from_bits(val(n, 0)?.as_word().ok()?));
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let fade = |material, progress, interp| {
        Some(ColorFade {
            material: target(material)?,
            duration_ms: duration(progress)?,
            colors: [
                val(interp, 0)?.float_values().ok()?.try_into().ok()?,
                val(interp, 1)?.float_values().ok()?.try_into().ok()?,
            ],
        })
    };
    let motion = |i, j| val(i, j)?.float_values().ok()?.try_into().ok();
    let cloud = |sprite, progress, xy, wh| {
        Some(Cloud {
            sprite: target(sprite)?,
            duration_ms: duration(progress)?,
            curve: val(progress, 3)?.clone().into_curve().ok()?,
            position: [motion(xy, 0)?, motion(xy, 1)?],
            size: [motion(wh, 0)?, motion(wh, 1)?],
        })
    };
    let def = Opening {
        initialize: root(b"Intro_Init")?,
        play: root(b"Intro_Start")?,
        exit: root(b"Intro_End")?,
        movie_texture: target(562)?,
        logo_sound: target(385)?,
        mode: *node(646)?.output_parameters.first()?,
        media_modes: [
            val(646, 0)?.as_int().ok()?,
            val(646, 1)?.as_int().ok()?,
            val(646, 2)?.as_int().ok()?,
        ],
        video_path: val(655, 1)?.string().ok()?.to_vec(),
        still_path: val(554, 1)?.string().ok()?.to_vec(),
        lead_ms: duration(83)?,
        video_ms: duration(361)?,
        still_ms: duration(495)?,
        cover: target(461)?,
        logo: [target(513)?, target(506)?],
        cloud_layers: [
            target(111)?,
            target(97)?,
            target(132)?,
            target(118)?,
            target(104)?,
            target(125)?,
            target(90)?,
        ],
        exit_layers: [target(57)?, target(71)?, target(64)?],
        logo_reveal: fade(370, 489, 417)?,
        logo_cover: fade(429, 445, 454)?,
        cloud_reveal: fade(296, 318, 288)?,
        exit_cover: fade(15, 31, 40)?,
        clouds: [cloud(153, 171, 204, 251)?, cloud(260, 222, 242, 269)?],
        title_delay: duration(177)?,
        title_fade: fade(277, 195, 232)?,
        title_curve: val(195, 3)?.clone().into_curve().ok()?,
    };
    Some(Gameplay {
        opening: Some(def.into()),
        members: super::template_members(s),
        ..Default::default()
    })
}
