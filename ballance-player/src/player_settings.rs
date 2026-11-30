use crate::{desktop::Action, player_language::Language};
use ballance_client::{
    gui::{
        bevy::prelude::{Assets, Image},
        egui,
    },
    render::{
        overlay::{Overlay, atlas_text, sprite},
        scene::SceneView,
    },
};
use ballance_core::{Error, Result, resources::ResourcePack};
use ballance_host::{
    assets::parameter::{VECTOR2, Value},
    scene::{SceneContext, parameters::ParameterGraph},
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub(super) const FRAME_LIMITS: [u32; 8] = [0, 30, 60, 90, 120, 144, 165, 240];
const GRAPHICS_BACK: &[u8] = b"M_Opt_Gra_Back";
const OPTIONS_TITLE: &[u8] = b"M_Options_Title";
const OPTIONS_BACK: &[u8] = b"M_Options_But_Back";
const OPTIONS_BUTTONS: [&[u8]; 3] = [b"M_Options_But_1", b"M_Options_But_2", b"M_Options_But_3"];
const RESOLUTION_FIELD: &[u8] = b"M_Opt_Gra_ResField";
const SYNC: [&[u8]; 3] = [
    b"M_Opt_Graph_SynchField",
    b"M_Opt_Gra_SynchYes",
    b"M_Opt_Gra_SynchNo",
];
const CLOUDS: [&[u8]; 3] = [
    b"M_Opt_Gra_CloudsField",
    b"M_Opt_Gra_CloudsYes",
    b"M_Opt_Gra_CloudsNo",
];
const GRAPHICS_ROWS: [&[&[u8]]; 3] = [&[RESOLUTION_FIELD], &SYNC, &CLOUDS];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Preferences {
    pub language: Language,
    pub show_fps: bool,
    pub show_timer: bool,
    pub frame_limit: u32,
}

impl Preferences {
    pub(super) fn load(legacy: &Path) -> Self {
        let mut preferences = fs::read(legacy.with_file_name("settings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_else(|| Self {
                language: Language::load(legacy),
                ..Self::default()
            });
        if !FRAME_LIMITS.contains(&preferences.frame_limit) {
            preferences.frame_limit = 0;
        }
        preferences
    }

    pub(super) fn save(self, legacy: &Path) -> Result<()> {
        let path = legacy.with_file_name("settings.json");
        let temporary = legacy.with_file_name(format!("settings-{}.tmp", std::process::id()));
        let write = || -> std::result::Result<(), Box<dyn std::error::Error>> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&temporary, serde_json::to_vec_pretty(&self)?)?;
            fs::rename(&temporary, &path)?;
            Ok(())
        };
        write().map_err(|error| Error(format!("Could not save {}: {error}", path.display())))
    }

    pub(super) fn unavailable_level_label(self, level: u8) -> String {
        let name = if level == 13 {
            "Twilight Zone".into()
        } else {
            format!("Level {level}")
        };
        let message = [
            "In dieser Laufzeit nicht verfügbar.",
            "Unavailable with this runtime.",
            "No disponible con este motor.",
            "Non disponibile con questo motore.",
            "Indisponible avec ce moteur.",
            "当前运行时没有此关卡资源。",
        ][self.language as usize];
        format!("{name}  ·  {message}")
    }

    pub(super) fn next_frame_limit(self) -> u32 {
        FRAME_LIMITS
            .iter()
            .copied()
            .find(|&limit| limit > self.frame_limit)
            .unwrap_or_default()
    }

    fn terms(self) -> &'static Terms {
        &TERMS[self.language as usize]
    }
}

struct Terms {
    general: &'static str,
    fps: &'static str,
    timer: &'static str,
    frame_limit: &'static str,
    back: &'static str,
    yes: &'static str,
    no: &'static str,
    off: &'static str,
}

const TERMS: [Terms; 6] = [
    Terms {
        general: "Allgemein",
        fps: "FPS anzeigen",
        timer: "Stoppuhr anzeigen",
        frame_limit: "FPS-Limit",
        back: "Zurück",
        yes: "Ja",
        no: "Nein",
        off: "Aus",
    },
    Terms {
        general: "General",
        fps: "Show FPS",
        timer: "Show timer",
        frame_limit: "Frame rate limit",
        back: "Back",
        yes: "Yes",
        no: "No",
        off: "Off",
    },
    Terms {
        general: "General",
        fps: "Mostrar FPS",
        timer: "Mostrar cronómetro",
        frame_limit: "Límite de FPS",
        back: "Atrás",
        yes: "Sí",
        no: "No",
        off: "No",
    },
    Terms {
        general: "Generale",
        fps: "Mostra FPS",
        timer: "Mostra cronometro",
        frame_limit: "Limite FPS",
        back: "Indietro",
        yes: "Sì",
        no: "No",
        off: "No",
    },
    Terms {
        general: "Général",
        fps: "Afficher les FPS",
        timer: "Afficher le chrono",
        frame_limit: "Limite d'images/s",
        back: "Retour",
        yes: "Oui",
        no: "Non",
        off: "Non",
    },
    Terms {
        general: "常规",
        fps: "显示帧率",
        timer: "显示计时器",
        frame_limit: "帧率上限",
        back: "返回",
        yes: "是",
        no: "否",
        off: "关闭",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Control {
    General,
    Language,
    Fps(bool),
    Timer(bool),
    Back,
    FrameLimit,
}

impl Control {
    pub(super) fn action(self, preferences: Preferences) -> Action {
        match self {
            Self::General => Action::General(true),
            Self::Language => Action::Language(preferences.language.adjacent(1)),
            Self::Fps(show) => Action::ShowFps(show),
            Self::Timer(show) => Action::ShowTimer(show),
            Self::Back => Action::General(false),
            Self::FrameLimit => Action::NextFrameLimit,
        }
    }
}

enum Appearance {
    Button,
    Value(String),
    ChoiceField,
    Choice { selected: bool },
}

struct Entry {
    control: Option<Control>,
    entity: u32,
    bounds: egui::Rect,
    label: &'static str,
    appearance: Appearance,
}

impl Entry {
    fn label_bounds(&self) -> egui::Rect {
        let mut bounds = self.bounds;
        if matches!(
            self.appearance,
            Appearance::Value(_) | Appearance::ChoiceField
        ) {
            // Center field captions in the same band above their values or choices.
            bounds.max.y = bounds.top() + bounds.height() * 0.60;
        }
        bounds
    }

    fn value_bounds(&self, scene: &SceneContext) -> egui::Rect {
        let template = |name| scene.find_global(name, 27).and_then(|id| rect(scene, id));
        let (Some(field), Some(choice)) = (template(SYNC[0]), template(SYNC[1])) else {
            let mut bounds = self.bounds;
            bounds.min.y += bounds.height() * 0.54;
            return bounds;
        };
        // Transfer the authored Yes button's vertical text area to the value field.
        let y = |position| {
            self.bounds.top() + (position - field.top()) * (self.bounds.height() / field.height())
        };
        egui::Rect::from_min_max(
            egui::pos2(self.bounds.left(), y(choice.top())),
            egui::pos2(self.bounds.right(), y(choice.bottom())),
        )
    }
}

#[derive(Default)]
pub(super) struct Menu {
    entries: Vec<Entry>,
    title: Option<(egui::Rect, &'static str)>,
    hidden: Vec<u32>,
}

fn rect(scene: &SceneContext, id: u32) -> Option<egui::Rect> {
    let [l, t, r, b] = scene.rect_2d(id).ok()?;
    let bounds = egui::Rect::from_min_max(egui::pos2(l, t), egui::pos2(r, b));
    (bounds.is_finite() && bounds.is_positive()).then_some(bounds)
}

fn row_spacing(first: egui::Rect, back: egui::Rect, authored_rows: usize) -> f32 {
    (back.center().y - first.center().y) / (authored_rows + 1) as f32
}

fn added_row(first: egui::Rect, back: egui::Rect, authored_rows: usize) -> egui::Rect {
    first.translate(egui::vec2(
        0.,
        row_spacing(first, back, authored_rows) * authored_rows as f32,
    ))
}

fn option_row_centers(scene: &SceneContext) -> Option<[f32; 4]> {
    let title = rect(scene, scene.find_global(OPTIONS_TITLE, 27)?)?;
    let back = rect(scene, scene.find_global(OPTIONS_BACK, 27)?)?;
    let start = title.center().y;
    let spacing = (back.center().y - start) / 5.;
    (spacing > 0.).then(|| std::array::from_fn(|index| start + spacing * (index + 1) as f32))
}

pub(super) fn graphics_choice_hover_material(scene: &SceneContext, id: u32) -> Option<u32> {
    let button = scene.object(id).ok()?;
    if button.resource != "Menu"
        || ![SYNC[1], SYNC[2], CLOUDS[1], CLOUDS[2]].contains(&button.name.as_slice())
    {
        return None;
    }
    let material = button.properties.get("material")?.object_id().ok()??;
    if scene.object(material).ok()?.name != b"M_Button_Inactive" {
        return None;
    }
    // Use the authored deselected fill as the base of the hover preview.
    scene.find("Menu", b"M_Button_Up", 30).ok()
}

pub(super) fn arrange_menu_options(scene: &mut SceneContext) {
    let visible = |name| {
        scene
            .find_global(name, 27)
            .is_some_and(|id| scene.visible_2d(id).unwrap_or(false))
    };
    let options_open = visible(OPTIONS_BACK);
    let graphics_open = visible(GRAPHICS_BACK);
    if options_open && let Some([_, graphics, controls, sound]) = option_row_centers(scene) {
        for (name, center) in OPTIONS_BUTTONS.into_iter().zip([graphics, controls, sound]) {
            if let Some(id) = scene.find_global(name, 27) {
                move_to_y(scene, id, center);
            }
        }
    }
    if options_open || graphics_open {
        // General borrows Graphics' row and button geometry even while Graphics is hidden.
        arrange_rows(scene, &GRAPHICS_ROWS, GRAPHICS_BACK);
    }
}

fn arrange_rows(scene: &mut SceneContext, rows: &[&[&[u8]]], back: &[u8]) {
    let named_rect = |name| scene.find_global(name, 27).and_then(|id| rect(scene, id));
    let Some(first) = rows
        .first()
        .and_then(|row| row.first())
        .and_then(|&name| named_rect(name))
    else {
        return;
    };
    let Some(back) = named_rect(back) else { return };
    let spacing = row_spacing(first, back, rows.len());
    if spacing <= first.height() {
        return;
    }
    for (index, row) in rows.iter().enumerate().skip(1) {
        let Some(current) = scene.find_global(row[0], 27).and_then(|id| rect(scene, id)) else {
            continue;
        };
        let offset = first.center().y + spacing * index as f32 - current.center().y;
        if offset.abs() < 0.01 {
            continue;
        }
        let positions: Vec<_> = row
            .iter()
            .filter_map(|&name| {
                let id = scene.find_global(name, 27)?;
                Some((id, rect(scene, id)?.center().y + offset))
            })
            .collect();
        for (id, y) in positions {
            move_to_y(scene, id, y);
        }
    }
}

fn move_to_y(scene: &mut SceneContext, id: u32, target: f32) {
    let Some(bounds) = rect(scene, id) else {
        return;
    };
    let Some(entity) = scene.entities_2d.get(&id) else {
        return;
    };
    let Ok(object) = scene.object(id) else { return };
    let dy = target - bounds.center().y;
    if dy.abs() < 0.01 {
        return;
    }
    let homogeneous = object
        .properties
        .get("homogeneous_coordinates")
        .and_then(|v| v.boolean().ok())
        .unwrap_or(entity.flags & 0x200 != 0);
    let scale = if homogeneous {
        let height = if let Some(parent) = entity.parent {
            rect(scene, parent).map(|parent| parent.height())
        } else {
            scene.display_size().map(|[_, height]| height)
        };
        let Some(height) = height.filter(|&height| height > 0.) else {
            return;
        };
        height
    } else {
        1.
    };
    let [x, y] = object
        .properties
        .get("position_2d")
        .and_then(|v| v.float_values().ok())
        .and_then(|v| <[f32; 2]>::try_from(v).ok())
        .unwrap_or([entity.rect[0], entity.rect[1]]);
    // Rendering and the guest's native hit tests share this position.
    if let Ok(object) = scene.object_mut(id) {
        object.properties.insert(
            "position_2d".into(),
            Value::floats(VECTOR2, [x, y + dy / scale]),
        );
    }
}

impl Menu {
    pub(super) fn layout(scene: &SceneContext, preferences: Preferences, general: bool) -> Self {
        let mut menu = Self::default();
        let entity = |name| scene.find_global(name, 27);
        let bounds = |id| rect(scene, id);
        let visible = |id| scene.visible_2d(id).unwrap_or(false);
        let terms = preferences.terms();
        if let Some(back) = entity(OPTIONS_BACK).filter(|&id| visible(id))
            && let Some(back_bounds) = bounds(back)
            && let Some(first) = entity(OPTIONS_BUTTONS[0]).filter(|&id| visible(id))
            && let Some(first_bounds) = bounds(first)
        {
            if general {
                if let Some(title) = entity(OPTIONS_TITLE) {
                    menu.title = bounds(title).map(|r| (r, terms.general));
                    menu.hidden.push(title);
                }
                menu.hidden
                    .extend(OPTIONS_BUTTONS.into_iter().filter_map(entity));
                if let Some(field) = entity(RESOLUTION_FIELD)
                    && let Some(bounds) = bounds(field)
                {
                    menu.entries.push(Entry {
                        control: Some(Control::Language),
                        entity: field,
                        bounds,
                        label: preferences.language.label(),
                        appearance: Appearance::Value(preferences.language.name().into()),
                    });
                }
                for (template, label, selected, control) in [
                    (
                        SYNC,
                        terms.fps,
                        preferences.show_fps,
                        Control::Fps as fn(bool) -> Control,
                    ),
                    (CLOUDS, terms.timer, preferences.show_timer, Control::Timer),
                ] {
                    menu.add_toggle(
                        scene,
                        template,
                        label,
                        [terms.yes, terms.no],
                        selected,
                        control,
                    );
                }
                menu.hidden.push(back);
                menu.entries.push(Entry {
                    control: Some(Control::Back),
                    entity: back,
                    bounds: back_bounds,
                    label: terms.back,
                    appearance: Appearance::Button,
                });
            } else if let Some([center, ..]) = option_row_centers(scene) {
                menu.entries.push(Entry {
                    control: Some(Control::General),
                    entity: first,
                    bounds: first_bounds
                        .translate(egui::vec2(0., center - first_bounds.center().y)),
                    label: terms.general,
                    appearance: Appearance::Button,
                });
            }
        } else if let Some(back) = entity(GRAPHICS_BACK)
            .filter(|&id| visible(id))
            .and_then(bounds)
            && let Some(field) = entity(RESOLUTION_FIELD).filter(|&id| visible(id))
            && let Some(first) = bounds(field)
        {
            let value = if preferences.frame_limit == 0 {
                terms.off.into()
            } else {
                format!("{} FPS", preferences.frame_limit)
            };
            menu.entries.push(Entry {
                control: Some(Control::FrameLimit),
                entity: field,
                bounds: added_row(first, back, GRAPHICS_ROWS.len()),
                label: terms.frame_limit,
                appearance: Appearance::Value(value),
            });
        }
        menu
    }

    fn add_toggle(
        &mut self,
        scene: &SceneContext,
        [field, yes, no]: [&[u8]; 3],
        label: &'static str,
        labels: [&'static str; 2],
        selected: bool,
        control: fn(bool) -> Control,
    ) {
        let Some(field) = scene.find_global(field, 27) else {
            return;
        };
        let Some(bounds) = rect(scene, field) else {
            return;
        };
        self.entries.push(Entry {
            control: None,
            entity: field,
            bounds,
            label,
            appearance: Appearance::ChoiceField,
        });
        for ((name, label), yes) in [yes, no].into_iter().zip(labels).zip([true, false]) {
            if let Some(entity) = scene.find_global(name, 27)
                && let Some(bounds) = rect(scene, entity)
            {
                self.entries.push(Entry {
                    control: Some(control(yes)),
                    entity,
                    bounds,
                    label,
                    appearance: Appearance::Choice {
                        selected: yes == selected,
                    },
                });
            }
        }
    }

    pub(super) fn show_entity(&self, id: u32) -> bool {
        !self.hidden.contains(&id)
    }

    pub(super) fn controls(&self) -> impl Iterator<Item = (Control, egui::Rect)> + '_ {
        self.entries
            .iter()
            .filter_map(|entry| Some((entry.control?, entry.bounds)))
    }

    pub(super) fn hit(&self, point: egui::Pos2) -> Option<Control> {
        self.controls()
            .find_map(|(control, bounds)| bounds.contains(point).then_some(control))
    }

    pub(super) fn overlays(
        &self,
        scene: &SceneContext,
        parameters: &ParameterGraph,
        view: &mut SceneView,
        images: &mut Assets<Image>,
        hovered: Option<Control>,
    ) -> Vec<Overlay> {
        let mut overlays = Vec::new();
        let up = scene.find_global(b"M_Button_Up", 30);
        let over = scene.find_global(b"M_Button_Over", 30);
        let outline = scene.find_global(b"M_Button_Inactive", 30);
        for entry in &self.entries {
            let highlight = entry.control.is_some() && entry.control == hovered;
            let material = match entry.appearance {
                Appearance::Choice { selected: true } => up,
                _ if highlight => over,
                Appearance::Choice { selected: false } => outline,
                _ => up,
            };
            overlays.extend(sprite(
                scene,
                view,
                images,
                entry.entity,
                coords(entry.bounds),
                material,
            ));

            let font = if matches!(entry.appearance, Appearance::Button) {
                b"GameFont_01"
            } else {
                b"GameFont_03"
            };
            if let Appearance::Value(value) = &entry.appearance {
                overlays.extend(atlas_text(
                    scene,
                    parameters,
                    view,
                    images,
                    font,
                    value,
                    coords(entry.value_bounds(scene)),
                ));
            }
            overlays.extend(atlas_text(
                scene,
                parameters,
                view,
                images,
                font,
                entry.label,
                coords(entry.label_bounds()),
            ));
        }
        if let Some((bounds, title)) = self.title {
            overlays.extend(atlas_text(
                scene,
                parameters,
                view,
                images,
                b"GameFont_02",
                title,
                coords(bounds),
            ));
        }
        overlays
    }
}

fn coords(rect: egui::Rect) -> [f32; 4] {
    [rect.left(), rect.top(), rect.right(), rect.bottom()]
}

pub(super) fn unavailable_level(
    scene: &SceneContext,
    pack: &ResourcePack,
    point: [f32; 2],
) -> Option<u8> {
    let hit = scene.pick_2d(point).ok()??;
    let object = scene.object(hit).ok()?;
    let suffix = object.name.strip_prefix(b"M_Start_But_")?;
    let level = std::str::from_utf8(suffix).ok()?.parse().ok()?;
    pack.resource(&format!("Level_{level:02}"))
        .is_err()
        .then_some(level)
}

pub(super) fn timer_label(millis: f64) -> String {
    let millis = millis as u64;
    format!(
        "  {:02}:{:02}:{:02}.{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1000 % 60,
        millis % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::tas_support::{BmlCompatibility, sr_timer::SrTimerVersion};
    use ballance_core::{Simulation, input::InputFrame, physics::DeltaTime};

    fn click(simulation: &mut Simulation<BmlCompatibility>, input: &mut InputFrame, name: &[u8]) {
        let point = {
            let shared = simulation.runtime_state().scene();
            let scene = shared.borrow();
            let button = scene.find_global(name, 27).unwrap();
            assert!(scene.visible_2d(button).unwrap());
            let [l, t, r, b] = scene.rect_2d(button).unwrap();
            [(l + r) * 0.5, (t + b) * 0.5]
        };
        input.state.mouse.absolute_position = Some(point);
        simulation.step(input).unwrap();
        input.state.mouse.buttons = 1;
        simulation.step(input).unwrap();
        input.state.mouse.buttons = 0;
        for _ in 0..30 {
            simulation.step(input).unwrap();
        }
    }

    #[test]
    fn controls_fit_the_authored_options_and_graphics_pages() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        #[cfg(feature = "virtools")]
        let runtime = ballance_core::runtime::GameplayRuntime::Virtools;
        #[cfg(all(not(feature = "virtools"), feature = "ballance-runtime"))]
        let runtime = ballance_core::runtime::GameplayRuntime::Rules;
        let (pack, config) =
            ballance_core::resources::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        let mut simulation = Simulation::with_hooks(
            pack,
            config,
            BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 1)
                .unwrap()
                .with_gameplay_runtime(runtime)
                .unwrap()
                .with_manual_menu(),
        )
        .unwrap();
        let mut input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        for _ in 0..1450 {
            simulation.step(&input).unwrap();
        }

        click(&mut simulation, &mut input, b"M_Main_But_3");
        let shared = simulation.runtime_state().scene();
        let choice_offsets = |scene: &SceneContext| {
            [SYNC, CLOUDS].map(|[field, yes, no]| {
                let center = |name| {
                    rect(scene, scene.find_global(name, 27).unwrap())
                        .unwrap()
                        .center()
                };
                [center(yes) - center(field), center(no) - center(field)]
            })
        };
        let original_choice_offsets = choice_offsets(&shared.borrow());
        arrange_menu_options(&mut shared.borrow_mut());
        let assert_field_label_position = |entry: &Entry| {
            let position =
                (entry.label_bounds().center().y - entry.bounds.top()) / entry.bounds.height();
            assert!((position - 0.30).abs() < 0.0001, "{}", entry.label);
        };
        let assert_value_position = |scene: &SceneContext, entry: &Entry| {
            let template = |name| rect(scene, scene.find_global(name, 27).unwrap()).unwrap();
            let relative_center = |text: egui::Rect, field: egui::Rect| {
                (text.center().y - field.top()) / field.height()
            };
            let value = relative_center(entry.value_bounds(scene), entry.bounds);
            for name in [SYNC[1], SYNC[2]] {
                let choice = relative_center(template(name), template(SYNC[0]));
                assert!((value - choice).abs() < 0.0001, "{}", entry.label);
            }
        };
        {
            let scene = shared.borrow();
            let options = Menu::layout(&scene, Preferences::default(), false);
            assert_eq!(
                options
                    .controls()
                    .map(|(control, _)| control)
                    .collect::<Vec<_>>(),
                [Control::General]
            );
            let general_center = options.controls().next().unwrap().1.center().y;
            let mut centers = vec![general_center];
            centers.extend(OPTIONS_BUTTONS.into_iter().map(|name| {
                let id = scene.find_global(name, 27).unwrap();
                let center = rect(&scene, id).unwrap().center();
                assert_eq!(scene.pick_2d([center.x, center.y]).unwrap(), Some(id));
                center.y
            }));
            centers.push(
                rect(&scene, scene.find_global(OPTIONS_BACK, 27).unwrap())
                    .unwrap()
                    .center()
                    .y,
            );
            let spacing = centers[1] - centers[0];
            assert!(
                centers
                    .windows(2)
                    .all(|pair| (pair[1] - pair[0] - spacing).abs() < 0.01)
            );

            let preferences = Preferences {
                show_fps: true,
                ..Default::default()
            };
            let general = Menu::layout(&scene, preferences, true);
            assert_value_position(&scene, &general.entries[0]);
            for entry in &general.entries {
                match entry.appearance {
                    Appearance::Value(_) | Appearance::ChoiceField => {
                        assert_field_label_position(entry)
                    }
                    _ => assert_eq!(entry.label_bounds(), entry.bounds),
                }
            }
            let controls: Vec<_> = general.controls().collect();
            assert_eq!(
                controls
                    .iter()
                    .map(|&(control, _)| control)
                    .collect::<Vec<_>>(),
                [
                    Control::Language,
                    Control::Fps(true),
                    Control::Fps(false),
                    Control::Timer(true),
                    Control::Timer(false),
                    Control::Back
                ],
            );
            for name in OPTIONS_BUTTONS {
                assert!(!general.show_entity(scene.find_global(name, 27).unwrap()));
            }
            for &(control, bounds) in &controls {
                assert_eq!(general.hit(bounds.center()), Some(control));
            }
            for (entry, name) in general.entries.iter().zip(
                [RESOLUTION_FIELD]
                    .into_iter()
                    .chain(SYNC)
                    .chain(CLOUDS)
                    .chain([OPTIONS_BACK]),
            ) {
                let template = scene.find_global(name, 27).unwrap();
                assert_eq!(entry.bounds, rect(&scene, template).unwrap());
            }
            assert!(controls[1].1.right() < controls[2].1.left());
            assert!(controls[3].1.right() < controls[4].1.left());
            assert!(controls[2].1.bottom() < controls[3].1.top());
            assert!(matches!(
                Control::Fps(true).action(preferences),
                Action::ShowFps(true)
            ));
            assert!(matches!(
                Control::Timer(false).action(preferences),
                Action::ShowTimer(false)
            ));
            let selected: Vec<_> = general
                .entries
                .iter()
                .filter_map(|entry| {
                    if matches!(entry.appearance, Appearance::Choice { selected: true }) {
                        entry.control
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(selected, [Control::Fps(true), Control::Timer(false)]);

            let mut view = SceneView::new(&assets).unwrap();
            let mut images = Assets::default();
            let overlays = general.overlays(
                &scene,
                simulation.runtime_state().parameters(),
                &mut view,
                &mut images,
                None,
            );
            for &(control, bounds) in &controls[1..5] {
                let expected_name = if selected.contains(&control) {
                    b"M_Button_Up".as_slice()
                } else {
                    b"M_Button_Inactive".as_slice()
                };
                let entry = general
                    .entries
                    .iter()
                    .find(|e| e.control == Some(control))
                    .unwrap();
                let expected = sprite(
                    &scene,
                    &mut view,
                    &mut images,
                    entry.entity,
                    coords(bounds),
                    scene.find_global(expected_name, 30),
                )
                .unwrap()
                .image;
                assert!(expected.is_some());
                assert_eq!(
                    overlays
                        .iter()
                        .find(|o| o.bounds == coords(bounds))
                        .unwrap()
                        .image,
                    expected,
                );
            }
        }
        click(&mut simulation, &mut input, OPTIONS_BUTTONS[0]);
        let shared = simulation.runtime_state().scene();
        arrange_menu_options(&mut shared.borrow_mut());
        let scene = shared.borrow();
        let graphics = Menu::layout(&scene, Preferences::default(), false);
        let controls: Vec<_> = graphics.controls().collect();
        assert_eq!(controls.len(), 1);
        let (control, limit) = controls[0];
        assert_eq!(control, Control::FrameLimit);
        assert_field_label_position(&graphics.entries[0]);
        assert_value_position(&scene, &graphics.entries[0]);

        let [resolution, synch, clouds, back] =
            [RESOLUTION_FIELD, SYNC[0], CLOUDS[0], GRAPHICS_BACK]
                .map(|name| rect(&scene, scene.find_global(name, 27).unwrap()).unwrap());
        let rows = [resolution, synch, clouds, limit, back];
        let spacing = synch.center().y - resolution.center().y;
        assert!((limit.size() - resolution.size()).length() < 0.01);
        assert!(rows.windows(2).all(|pair| {
            (pair[1].center().y - pair[0].center().y - spacing).abs() < 0.01
                && pair[0].bottom() < pair[1].top()
        }));
        for (actual, original) in choice_offsets(&scene)
            .into_iter()
            .flatten()
            .zip(original_choice_offsets.into_iter().flatten())
        {
            assert!((actual - original).length() < 0.01);
        }
        for [_, yes, no] in [SYNC, CLOUDS] {
            for name in [yes, no] {
                let id = scene.find_global(name, 27).unwrap();
                let center = rect(&scene, id).unwrap().center();
                assert_eq!(scene.pick_2d([center.x, center.y]).unwrap(), Some(id));
            }
        }
    }

    #[test]
    fn timer_uses_the_bml_hours_minutes_seconds_and_truncates_milliseconds() {
        assert_eq!(timer_label(0.), "  00:00:00.000");
        assert_eq!(timer_label(3_661_009.999), "  01:01:01.009");
    }

    #[cfg(feature = "ballance-runtime")]
    #[test]
    fn rule_player_rejects_only_levels_missing_from_its_pack() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ResourcePack::load_native_level(&assets, 1).unwrap();
        let mut scene = SceneContext::default();
        for (name, x) in [(b"M_Start_But_01", 0.), (b"M_Start_But_13", 32.)] {
            let id = scene.create(27, name.to_vec(), "test", true).unwrap();
            let entity = scene.entities_2d.get_mut(&id).unwrap();
            entity.rect = [x, 0., x + 24., 24.];
            entity.flags = 0;
        }
        assert_eq!(unavailable_level(&scene, &pack, [10., 10.]), None);
        assert_eq!(unavailable_level(&scene, &pack, [42., 10.]), Some(13));
    }
}
