//! Read menu artwork, text, font and high-score bindings from the retail resource.
use super::{SceneResource, object_refs};
use ballance_host::assets::{lifecycle::Dependencies, parameter::Value};
use ballance_runtime::menu::{
    ButtonList, Buttons, Dialogs, Label, Menu, MenuSetup, Navigation, TextureFont,
};
use std::collections::BTreeMap;
use virtools_runtime::{Error, Result};

pub fn extract(s: &SceneResource) -> Result<ballance_runtime::scene::Gameplay> {
    let controller = s.find(b"Menu_Init", 8)?;
    let mut bindings = virtools_runtime::assets::scene::game_bindings(s)?;
    let mut bind = || -> Option<MenuSetup> {
        let node = |id| s.graph.behaviors.get(&id);
        let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
        let value = |id, i| s.parameters.value(input(id, i)?).ok();
        let output = |id| node(id)?.output_parameters.first().copied();
        let object = |id, i| value(id, i)?.object_id().ok()?;
        let target = |id| {
            s.parameters
                .value(node(id)?.target?)
                .ok()?
                .object_id()
                .ok()?
        };
        let policy = |id| Dependencies::decode(value(id, 1)?).ok();
        let deleted = [1737, 1528, 1777];
        let delete_policy = policy(deleted[0])?;
        if !deleted
            .iter()
            .all(|&id| policy(id) == Some(delete_policy.clone()))
        {
            return None;
        }
        let objects = [
            892, 1770, 1274, 2092, 2102, 871, 1263, 1389, 2113, 2124, 861, 1730, 2070, 2081, 2135,
            881, 1788, 1335, 1317,
        ]
        .into_iter()
        .map(|id| object_refs::named(s, input(id, 0)?, output(id)?))
        .collect::<Option<_>>()?;
        let font = |id, style: Option<u32>| {
            let mut properties = BTreeMap::<String, Value>::new();
            for (slot, key) in [
                "characters",
                "proportional",
                "bounds",
                "first_character",
                "coordinates",
            ]
            .into_iter()
            .enumerate()
            {
                properties.insert(key.into(), value(id, slot + 2)?.clone());
            }
            if let Some(style) = style {
                for (slot, key) in [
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
                .enumerate()
                {
                    if let Some(v) = value(style, slot + 1) {
                        properties.insert(key.into(), v.clone());
                    }
                }
                properties.insert(
                    "text_properties".into(),
                    s.parameters
                        .value(*node(style)?.local_parameters.first()?)
                        .ok()?
                        .clone(),
                );
            }
            Some(TextureFont {
                name: value(id, 0)?.string().ok()?.to_vec(),
                texture: object(id, 1)?,
                properties,
                handle: output(id)?,
            })
        };
        let fonts = [
            (1855, Some(1814)),
            (1961, Some(1881)),
            (1943, Some(1838)),
            (1925, Some(1907)),
            (1980, Some(2005)),
            (2024, None),
            (2043, None),
        ]
        .into_iter()
        .map(|(id, style)| font(id, style))
        .collect::<Option<_>>()?;
        let extra_scores = (0..node(2323)?.input_parameters.len())
            .map(|i| object(2323, i))
            .collect::<Option<Vec<_>>>()?;
        if (0..node(2239)?.input_parameters.len())
            .map(|i| object(2239, i))
            .ne(extra_scores.iter().skip(1).copied().map(Some))
        {
            return None;
        }
        Some(MenuSetup {
            controller,
            labels: bindings.menu_text.take()?,
            objects,
            settings_outputs: [output(1748)?, output(1759)?],
            surplus: [
                object(deleted[0], 0)?,
                object(deleted[1], 0)?,
                object(deleted[2], 0)?,
            ],
            delete_policy,
            level_count: value(1463, 0)?.as_int().ok()?,
            high_scores: target(1451)?,
            keys: target(1286)?,
            key_names: target(1364)?,
            levels: target(2185)?,
            last_level_row: output(2215)?,
            fonts,
            extra_scores,
        })
    };
    let menu = bind().ok_or_else(|| Error("incomplete menu initialization resources".into()))?;
    let navigation = navigation(s).ok_or_else(|| Error("incomplete main menu artwork".into()))?;
    let dialogs =
        dialogs(s).ok_or_else(|| Error("incomplete confirmation or game-over menu".into()))?;
    let name_entry =
        name_entry(s).ok_or_else(|| Error("missing high-score name entry resources".into()))?;
    let credits = credits(s).ok_or_else(|| Error("missing credits artwork or timing".into()))?;
    let high_scores =
        high_scores(s).ok_or_else(|| Error("incomplete high-score display".into()))?;
    let zone = zone(s).ok_or_else(|| Error("incomplete Twilight Zone portal".into()))?;
    let level_select = level_select(s).ok_or_else(|| Error("incomplete level selector".into()))?;
    let audio = audio_settings(s).ok_or_else(|| Error("incomplete sound options".into()))?;
    let graphics =
        graphics_settings(s).ok_or_else(|| Error("incomplete graphics options".into()))?;
    let keys = key_settings(s).ok_or_else(|| Error("incomplete keyboard options".into()))?;
    let score = settlement(s).ok_or_else(|| Error("incomplete settlement resources".into()))?;
    let menu = Menu {
        setup: menu,
        navigation,
        dialogs,
        name_entry,
        credits,
        high_scores,
        zone,
        level_select,
        audio,
        graphics,
        keys,
        score,
    };
    if s.owners
        .values()
        .flat_map(|owner| &owner.scripts)
        .any(|id| !menu.controllers().contains(id))
    {
        return Err(Error("unexpected script or event in menu resource".into()));
    }
    Ok(ballance_runtime::scene::Gameplay {
        menu: Some(menu.into()),
        vacant_slots: super::vacant_slots(s),
        ..Default::default()
    })
}

fn navigation(s: &SceneResource) -> Option<Navigation> {
    use virtools_runtime::query::Query;
    let q = Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let source = |id, i: usize| q.source(*node(id)?.input_parameters.get(i)?).ok();
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let dest = |id| s.parameters.value(source(id, 1)?).ok()?.object_id().ok()?;
    let list =
        |name: &[u8], background, title: Option<u32>, table, ids: &[u32], normal, focused| {
            Some(ButtonList {
                controller: s.find(name, 8).ok()?,
                background: target(background)?,
                title: match title {
                    Some(id) => Some(label(s, id)?),
                    None => None,
                },
                buttons: target(table)?,
                labels: ids.iter().map(|&id| label(s, id)).collect::<Option<_>>()?,
                normal_material: source(normal, 0)?,
                focused_material: source(focused, 0)?,
            })
        };
    let tab = |i| {
        s.parameters
            .value(source(10252, i)?)
            .ok()?
            .object_id()
            .ok()?
    };
    Some(Navigation {
        home: list(
            b"Menu_Main",
            576,
            None,
            191,
            &[78, 105, 132, 51, 172],
            178,
            139,
        )?,
        pause: list(
            b"Menu_Pause",
            4716,
            None,
            4320,
            &[4208, 4234, 4260, 4183, 4299],
            4305,
            4267,
        )?,
        options: list(
            b"Menu_Options",
            10860,
            Some(10891),
            10506,
            &[10419, 10445, 10471, 10393],
            10493,
            10478,
        )?,
        end: list(
            b"Menu_End",
            6350,
            None,
            5986,
            &[5871, 5897, 5923, 5845, 5962],
            5968,
            5930,
        )?,
        all_levels: source(6483, 0)?,
        current_level: q.source(node(6504)?.target?).ok()?,
        settings: q.source(node(6559)?.target?).ok()?,
        graphics: tab(0)?,
        keyboard: tab(1)?,
        audio: tab(2)?,
        restart_prompt: source(4811, 1)?,
        leave_prompt: source(4925, 1)?,
        gameplay: source(4989, 1)?,
        balls: source(4855, 1)?,
        dialog: target(698)?,
        quit_prompt: source(698, 1)?,
        sounds: source(589, 1)?,
        level: source(746, 1)?,
        start: dest(760)?,
        high_scores: dest(773)?,
        credits: dest(651)?,
        confirm: dest(723)?,
    })
}

fn label(s: &SceneResource, id: u32) -> Option<Label> {
    use ballance_host::binding::Effect;

    let n = s.graph.behaviors.get(&id)?;
    let &[
        font,
        text,
        alignment,
        margins,
        offset,
        indent,
        background,
        caret_size,
        caret_material,
    ] = n.input_parameters.as_slice()
    else {
        return None;
    };
    let &[extents, line_count] = n.output_parameters.as_slice() else {
        return None;
    };
    Some(Label {
        sprite: s.parameters.value(n.target?).ok()?.object_id().ok()??,
        font,
        text,
        alignment,
        margins,
        offset,
        indent,
        background,
        caret_size,
        caret_material,
        extents,
        line_count,
        flags: *n.local_parameters.first()?,
        proportional: n.effect() == Some(Effect::Ui2TextV2),
    })
}
fn dialogs(s: &SceneResource) -> Option<Dialogs> {
    let q = virtools_runtime::query::Query::new(s);
    let input = |id| {
        q.source(*s.graph.behaviors.get(&id)?.input_parameters.first()?)
            .ok()
    };
    Some(Dialogs {
        confirm: s.find(b"Menu_YesNo", 8).ok()?,
        game_over: s.find(b"Menu_Dead", 8).ok()?,
        question: label(s, 5264)?,
        question_text: *s.graph.behaviors.get(&5205)?.output_parameters.first()?,
        choices: Buttons {
            labels: [label(s, 5238)?, label(s, 5188)?],
            highlight: input(5086)?,
            normal: input(5020)?,
        },
        game_over_choices: Buttons {
            labels: [label(s, 5448)?, label(s, 5610)?],
            highlight: input(5463)?,
            normal: input(5563)?,
        },
    })
}

fn name_entry(s: &SceneResource) -> Option<ballance_runtime::menu::NameEntry> {
    use ballance_runtime::menu::NameEntry;
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let source = |id| q.source(node(id)?.target?).ok();
    Some(NameEntry {
        controller: s.find(b"Menu_HighscoreEntry", 8).ok()?,
        title: label(s, 11112)?,
        score: label(s, 11148)?,
        field: label(s, 10982)?,
        accept: label(s, 11008)?,
        settings: source(11121)?,
        results: source(11158)?,
        points_unit: q.source(node(11171)?.input_parameters[2]).ok()?,
        score_text: node(11171)?.output_parameters[0],
        field_text: node(11027)?.output_parameters[0],
        limit: s
            .parameters
            .value(node(11027)?.local_parameters[0])
            .ok()?
            .as_word()
            .ok()? as usize,
    })
}

fn credits(s: &SceneResource) -> Option<ballance_runtime::menu::Credits> {
    use ballance_runtime::menu::{Credits, Logo};
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let param = |id, i: usize| node(id)?.input_parameters.get(i).copied();
    let val = |id, i| s.parameters.value(param(id, i)?).ok();
    let scalar = |id| Some(f32::from_bits(val(id, 0)?.as_word().ok()?));
    let color = |id, i| val(id, i)?.float_values().ok()?.try_into().ok();
    let colors = |id| Some([color(id, 0)?, color(id, 1)?]);
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let logo = |show, material, initial, interp, fade, hold, fade_out| {
        Some(Logo {
            sprite: target(show)?,
            material: target(material)?,
            initial: color(initial, 0)?,
            colors: colors(interp)?,
            fade_ms: [scalar(fade)?, scalar(fade_out)?],
            hold_ms: scalar(hold)?,
        })
    };
    let font = |id| font_style(s, id);
    Some(Credits {
        controller: s.find(b"Menu_Credits", 8).ok()?,
        back: label(s, 8277)?,
        title: label(s, 8841)?,
        body: label(s, 8800)?,
        cards: target(8629)?,
        lines: node(8629)?.output_parameters.as_slice().try_into().ok()?,
        fonts: [font(8597)?, font(8533)?],
        colors: colors(8543)?,
        fade_ms: [scalar(8575)?, scalar(8559)?],
        logos: [
            logo(8758, 8720, 8419, 8735, 8704, 8726, 8751)?,
            logo(8912, 8874, 8404, 8889, 8858, 8880, 8905)?,
        ],
        repeat_ms: scalar(8806)?,
        password: val(8470, 2)?.string().ok()?.to_vec(),
        max_password: s
            .parameters
            .value(node(8461)?.local_parameters[0])
            .ok()?
            .as_word()
            .ok()? as usize,
        unlocks: q.source(node(8492)?.target?).ok()?,
    })
}

fn high_scores(s: &SceneResource) -> Option<ballance_runtime::menu::HighScores> {
    use ballance_runtime::menu::{HighScores, ScoreRow};
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let input = |id, index: usize| q.source(*node(id)?.input_parameters.get(index)?).ok();
    let rows = [
        (9404, 9380),
        (9934, 9966),
        (9866, 9898),
        (9798, 9830),
        (9730, 9762),
        (9662, 9694),
        (9227, 9261),
        (9517, 9549),
        (9594, 9626),
        (9449, 9481),
    ]
    .into_iter()
    .map(|(name, points)| {
        Some(ScoreRow {
            name: label(s, name)?,
            points: label(s, points)?,
            name_text: input(name, 1)?,
            points_text: input(points, 1)?,
        })
    })
    .collect::<Option<_>>()?;
    Some(HighScores {
        controller: s.find(b"Menu_Highscore", 8).ok()?,
        back: label(s, 10202)?,
        title: label(s, 10228)?,
        arrows: [target(9281)?, target(9301)?],
        materials: [input(10022, 0)?, input(10041, 0)?],
        sprites: target(9009)?,
        rows,
        titles: [input(9075, 0)?, input(9075, 1)?],
        back_text: input(10202, 1)?,
        heading: input(10015, 0)?,
        title_text: input(10228, 1)?,
        indent: s
            .parameters
            .value(input(9045, 0)?)
            .ok()?
            .float_values()
            .ok()?
            .try_into()
            .ok()?,
        name_offset: node(9045)?.output_parameters[2],
    })
}

fn zone(s: &SceneResource) -> Option<ballance_runtime::menu::Portal> {
    use ballance_runtime::menu::{Portal, PortalFade};
    let node = |i| s.graph.behaviors.get(&i);
    let val = |i, j: usize| s.parameters.value(*node(i)?.input_parameters.get(j)?).ok();
    let target = |i| {
        s.parameters
            .value(node(i)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let color = |i, j| val(i, j)?.float_values().ok()?.try_into().ok();
    let time = |i| Some(f32::from_bits(val(i, 0)?.as_word().ok()?));
    let fade = |prog, inter| {
        Some(PortalFade {
            duration_ms: time(prog)?,
            curve: val(prog, 3)?.clone().into_curve().ok()?,
            colors: [color(inter, 0)?, color(inter, 1)?],
        })
    };
    let fog = |i| {
        (0..5)
            .map(|j| val(i, j).cloned())
            .collect::<Option<Vec<_>>>()?
            .try_into()
            .ok()
    };
    Some(Portal {
        controller: s.find(b"Menu_Zone", 8).ok()?,
        curtain: target(15507)?,
        curtain_material: target(15545)?,
        fades: [
            fade(15449, 15458)?,
            fade(15381, 15398)?,
            fade(16058, 16067)?,
        ],
        enter_fog: fog(15667)?,
        exit_fog: fog(15757)?,
        light: color(15653, 0)?,
        emissive: color(15595, 0)?,
        picking: [color(15821, 0)?, color(15804, 0)?, color(15853, 0)?],
        level: val(15981, 2)?.as_int().ok()?,
        loading_ms: time(15993)?,
    })
}
fn level_select(s: &SceneResource) -> Option<ballance_runtime::menu::LevelSelect> {
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, n: usize| q.source(*node(id)?.input_parameters.get(n)?).ok();
    let buttons = [
        3283, 3234, 3332, 3370, 3419, 3468, 3523, 3572, 3621, 3670, 3806, 3865, 3925, 3722,
    ]
    .map(|text| label(s, text))
    .into_iter()
    .collect::<Option<Vec<_>>>()?;
    let font_handles = buttons[..buttons.len() - 1]
        .iter()
        .map(|l| q.source(l.font).ok())
        .collect::<Option<Vec<_>>>()?;
    Some(ballance_runtime::menu::LevelSelect {
        controller: s.find(b"Menu_Start", 8).ok()?,
        unlocks: q.source(node(2533)?.target?).ok()?,
        buttons,
        font_handles,
        fonts: [input(3209, 0)?, input(3209, 1)?],
        normal: input(3186, 0)?,
        focused: input(2565, 0)?,
        locked: input(3746, 0)?,
    })
}

fn audio_settings(s: &SceneResource) -> Option<ballance_runtime::menu::AudioSettings> {
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, i: usize| q.source(*node(id)?.input_parameters.get(i)?).ok();
    let dest = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    Some(ballance_runtime::menu::AudioSettings {
        controller: s.find(b"Menu_Opt_Sound", 8).ok()?,
        group: s
            .parameters
            .value(input(15270, 0)?)
            .ok()?
            .object_id()
            .ok()??,
        labels: [
            label(s, 15129)?,
            label(s, 15155)?,
            label(s, 15181)?,
            label(s, 15207)?,
        ],
        arrows: [dest(14744)?, dest(14701)?],
        styles: [input(14653, 0)?, input(14639, 0)?],
        settings: q.source(node(15225)?.target?).ok()?,
        cue: q.source(node(14851)?.target?).ok()?,
        volume_text: input(15181, 1)?,
        title_offset: input(15207, 4)?,
        indent: s
            .parameters
            .value(input(15246, 0)?)
            .ok()?
            .float_values()
            .ok()?
            .try_into()
            .ok()?,
    })
}

fn graphics_settings(s: &SceneResource) -> Option<ballance_runtime::menu::GraphicsSettings> {
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, i: usize| q.source(*node(id)?.input_parameters.get(i)?).ok();
    let table = |id| q.source(node(id)?.target?).ok();
    let sprite = |id| s.parameters.value(table(id)?).ok()?.object_id().ok()?;
    Some(ballance_runtime::menu::GraphicsSettings {
        controller: s.find(b"Menu_Opt_Graphics", 8).ok()?,
        group: s
            .parameters
            .value(input(12564, 0)?)
            .ok()?
            .object_id()
            .ok()??,
        labels: [
            12175, 12277, 12225, 12200, 12303, 12149, 12123, 12329, 12355, 12251,
        ]
        .map(|id| label(s, id))
        .into_iter()
        .collect::<Option<_>>()?,
        fields: [
            sprite(11519)?,
            sprite(11529)?,
            sprite(11454)?,
            sprite(11547)?,
        ],
        choices: [
            [sprite(11330)?, sprite(11377)?],
            [sprite(11612)?, sprite(11630)?],
            [sprite(12644)?, sprite(12679)?],
        ],
        button_styles: [input(11320, 0)?, input(11314, 0)?, input(11587, 0)?],
        cloud_field_styles: [input(12658, 0)?, input(12626, 0)?],
        modes: table(12404)?,
        settings: table(12391)?,
        options: table(12469)?,
        mode_text: input(12175, 1)?,
        title_offset: input(12225, 4)?,
        indent: s
            .parameters
            .value(input(12573, 0)?)
            .ok()?
            .float_values()
            .ok()?
            .try_into()
            .ok()?,
    })
}

fn key_settings(s: &SceneResource) -> Option<ballance_runtime::menu::KeySettings> {
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, i: usize| q.source(*node(id)?.input_parameters.get(i)?).ok();
    let table = |id| q.source(node(id)?.target?).ok();
    let object = |id| s.parameters.value(id).ok()?.object_id().ok()?;
    let offset = |layout, label| {
        Some((
            input(label, 4)?,
            s.parameters
                .value(input(layout, 0)?)
                .ok()?
                .float_values()
                .ok()?
                .try_into()
                .ok()?,
        ))
    };
    Some(ballance_runtime::menu::KeySettings {
        controller: s.find(b"Menu_Opt_Keys", 8).ok()?,
        group: object(input(13358, 0)?)?,
        rows: object(table(13810)?)?,
        backups: [object(table(13502)?)?, object(table(13516)?)?],
        key_catalog: table(14400)?,
        options: table(13377)?,
        labels: [
            12916, 12942, 12968, 12993, 13018, 13044, 13069, 13094, 13120, 13146, 13173, 13199,
            13225, 13251, 13277, 13303, 13328,
        ]
        .into_iter()
        .map(|id| label(s, id))
        .collect::<Option<_>>()?,
        key_text: [
            input(13173, 1)?,
            input(13199, 1)?,
            input(13225, 1)?,
            input(13251, 1)?,
            input(13303, 1)?,
            input(13277, 1)?,
        ],
        text_offsets: [
            offset(13442, 13120)?,
            offset(13451, 12942)?,
            offset(13460, 13173)?,
        ],
        invert_buttons: [object(table(14199)?)?, object(table(14228)?)?],
        styles: [
            input(13817, 0)?,
            input(13823, 0)?,
            input(13404, 0)?,
            input(14346, 0)?,
            input(14358, 0)?,
        ],
    })
}

fn font_style(s: &SceneResource, id: u32) -> Option<ballance_runtime::menu::CreditFont> {
    let b = s.graph.behaviors.get(&id)?;
    let q = virtools_runtime::query::Query::new(s);
    let mut properties = BTreeMap::new();
    for (index, name) in [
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
    .enumerate()
    {
        if name != "start_color"
            && let Some(&slot) = b.input_parameters.get(index + 1)
            && let Ok(value) = s.parameters.value(slot)
        {
            properties.insert(name.into(), value.clone());
        }
    }
    properties.insert(
        "text_properties".into(),
        s.parameters
            .value(*b.local_parameters.first()?)
            .ok()?
            .clone(),
    );
    Some(ballance_runtime::menu::CreditFont {
        font: q.source(*b.input_parameters.first()?).ok()?,
        properties,
    })
}

fn settlement(s: &SceneResource) -> Option<ballance_runtime::menu::Settlement> {
    use ballance_runtime::menu::{ScoreFade, Settlement};
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, i: usize| q.source(*node(id)?.input_parameters.get(i)?).ok();
    let value = |id, i| s.parameters.value(input(id, i)?).ok();
    let scalar = |id| Some(f32::from_bits(value(id, 0)?.as_word().ok()?));
    let vector = |id| value(id, 0)?.float_values().ok()?.try_into().ok();
    let target = |id| q.source(node(id)?.target?).ok();
    let sprite = |id| s.parameters.value(target(id)?).ok()?.object_id().ok()?;
    let colors = |id| {
        Some([
            value(id, 0)?.float_values().ok()?.try_into().ok()?,
            value(id, 1)?.float_values().ok()?.try_into().ok()?,
        ])
    };
    let fade = |style, ms, text, shadow, hi, back| {
        Some(ScoreFade {
            font: font_style(s, style)?,
            colors: [colors(text)?, colors(shadow)?, colors(hi)?, colors(back)?],
            duration: scalar(ms)?,
        })
    };
    Some(Settlement {
        controller: s.find(b"Menu_Score", 8).ok()?,
        group: value(7166, 0)?.object_id().ok()??,
        labels: [7596, 7623, 7646, 7670, 7694, 7717, 7744, 7770]
            .into_iter()
            .map(|id| label(s, id))
            .collect::<Option<_>>()?,
        numbers: [
            input(7744, 1)?,
            input(7623, 1)?,
            input(7694, 1)?,
            input(7670, 1)?,
        ],
        cursor: sprite(7192)?,
        positions: [
            vector(7813)?,
            vector(7249)?,
            vector(6903)?,
            vector(7220)?,
            vector(8183)?,
        ],
        materials: [sprite(7064)?, sprite(7073)?, sprite(7136)?],
        fades: [
            fade(7119, 7055, 7102, 7083, 7128, 7092)?,
            fade(8044, 8025, 8067, 8051, 8084, 8076)?,
        ],
        energy: target(6620)?,
        levels: target(6631)?,
        current_level: target(6641)?,
        tiers: sprite(7318)?,
        tones: [target(7365)?, target(7379)?],
        stage_delay: [scalar(7013)?, scalar(6829)?, scalar(7157)?, scalar(7529)?],
        life_delay: scalar(6895)?,
        skip_life_delay: scalar(8137)?,
        dismiss_ms: scalar(7977)?,
        pitch_ms: [scalar(7434)?, scalar(7450)?],
        pitch_range: [
            [scalar(7419)?, value(7419, 1)?.float().ok()?],
            [scalar(7479)?, value(7479, 1)?.float().ok()?],
        ],
    })
}
