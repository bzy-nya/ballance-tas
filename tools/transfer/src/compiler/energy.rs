//! Score clock and HUD resources.
use super::SceneResource;
use ballance_runtime::level::energy::Countdown;
pub(super) fn scoreboard(
    s: &SceneResource,
) -> virtools_runtime::Result<ballance_runtime::level::scoreboard::Scoreboard> {
    use ballance_host::assets::lifecycle::Dependencies;
    use ballance_runtime::level::scoreboard::Scoreboard;
    use virtools_runtime::{Error, query::Query};
    let q = Query::new(s);
    let target = |node| {
        q.behavior(node)?
            .target
            .ok_or_else(|| Error("score display has no target".into()))
    };
    let input = |node, slot: usize| {
        q.behavior(node)?
            .input_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("missing score configuration".into()))
    };
    let number = |node, slot| {
        Ok::<_, Error>(f32::from_bits(
            s.parameters.value(input(node, slot)?)?.as_word()?,
        ))
    };
    Ok(Scoreboard {
        controller: s.find(b"Gameplay_Energy", 8)?,
        timer: Countdown {
            elapsed: 4594,
            deadline: 3774,
            interval: 3815,
            table: s.find(b"Energy", 52)?,
            points: 3810,
        },
        initial_values: q
            .behavior(3821)?
            .output_parameters
            .as_slice()
            .try_into()
            .map_err(|_| Error("score settings require six columns".into()))?,
        display: display(s, 3843, 3804, 4568, 4539)?,
        life_icons: s.find(b"LifeBalls", 52)?,
        life_group: 3855,
        icon_sprite: input(3877, 1)?,
        end_sprite: target(3926)?,
        point_sprite: target(4507)?,
        point_material: target(4531)?,
        icon_start: [number(3960, 0)?, number(3909, 1)?],
        edge_start: [number(3948, 1)?, number(3936, 1)?],
        spacing: number(3919, 1)?,
        copy: Dependencies::decode(s.parameters.value(input(3877, 0)?)?)?,
    })
}

pub(super) fn display(
    s: &SceneResource,
    font_node: u32,
    style_node: u32,
    text_node: u32,
    sample: u32,
) -> virtools_runtime::Result<ballance_runtime::level::scoreboard::ScoreText> {
    use ballance_runtime::level::scoreboard::ScoreText;
    use virtools_runtime::{Error, query::Query};
    let q = Query::new(s);
    let target = |node| {
        q.behavior(node)?
            .target
            .ok_or_else(|| Error("missing text sprite".into()))
    };
    let input = |node, slot: usize| {
        q.behavior(node)?
            .input_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("missing font setting".into()))
    };
    let font = q.behavior(font_node)?;
    let mut props = std::collections::BTreeMap::new();
    for (key, &id) in ["characters", "proportional", "bounds", "first_character"]
        .into_iter()
        .zip(&font.input_parameters[2..6])
    {
        props.insert(key.into(), s.parameters.value(id)?.clone());
    }
    let style = q.behavior(style_node)?;
    for (key, &id) in [
        "leading",
        "scale",
        "italic_offset",
        "start_color",
        "end_color",
        "shadow_color",
        "shadow_angle",
        "shadow_distance",
        "shadow_scale",
        "material",
    ]
    .into_iter()
    .zip(&style.input_parameters[1..])
    {
        props.insert(key.into(), s.parameters.value(id)?.clone());
    }
    props.insert(
        "text_properties".into(),
        s.parameters.value(style.local_parameters[0])?.clone(),
    );
    let score = q.behavior(text_node)?;
    Ok(ScoreText {
        sprite: target(text_node)?,
        sample,
        font_texture: input(font_node, 1)?,
        glyph_table: input(font_node, 6)?,
        font_name: s.parameters.value(input(font_node, 0)?)?.string()?.to_vec(),
        font_handle: font.output_parameters[0],
        font_properties: props,
        style: score
            .input_parameters
            .as_slice()
            .try_into()
            .map_err(|_| Error("invalid score text style".into()))?,
        extents: score
            .output_parameters
            .as_slice()
            .try_into()
            .map_err(|_| Error("invalid score text extents".into()))?,
        flags: score.local_parameters[0],
    })
}
