use crate::{desktop::Action, player_language::Language};
use ballance_client::{
    gui::{
        AspectRatio, DeviceInput,
        bevy::prelude::{Assets, Image, KeyCode},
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
const MENU_BACKDROP: &[u8] = b"M_BlackScreen";
const OPTIONS_TITLE: &[u8] = b"M_Options_Title";
const OPTIONS_BACK: &[u8] = b"M_Options_But_Back";
const OPTIONS_BUTTONS: [&[u8]; 3] = [b"M_Options_But_1", b"M_Options_But_2", b"M_Options_But_3"];
const RESOLUTION_FIELD: &[u8] = b"M_Opt_Gra_ResField";
const RESOLUTION_ENTITIES: [&[u8]; 4] = [
    RESOLUTION_FIELD,
    b"M_Opt_Gra_ResText",
    b"M_Opt_Gra_ResButLeft",
    b"M_Opt_Gra_ResButRight",
];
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
const GRAPHICS_TOTAL_ROWS: usize = 5;
const COLUMN_GAP_RATIO: f32 = 0.14;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum MsaaSamples {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "2x")]
    Sample2,
    #[default]
    #[serde(rename = "4x")]
    Sample4,
}

impl MsaaSamples {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Off => Self::Sample2,
            Self::Sample2 => Self::Sample4,
            Self::Sample4 => Self::Off,
        }
    }

    pub(crate) fn to_bevy(self) -> ballance_client::gui::bevy::prelude::Msaa {
        use ballance_client::gui::bevy::prelude::Msaa;
        match self {
            Self::Off => Msaa::Off,
            Self::Sample2 => Msaa::Sample2,
            Self::Sample4 => Msaa::Sample4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct KeyBindings {
    pub forward: i32,
    pub backward: i32,
    pub left: i32,
    pub right: i32,
    pub rotate_camera: i32,
    pub lift_camera: i32,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            forward: 68,
            backward: 69,
            left: 70,
            right: 71,
            rotate_camera: 39,
            lift_camera: 53,
        }
    }
}

impl KeyBindings {
    pub(crate) fn as_array(self) -> [i32; 6] {
        [
            self.forward,
            self.backward,
            self.left,
            self.right,
            self.rotate_camera,
            self.lift_camera,
        ]
    }

    pub(crate) fn from_array(keys: [i32; 6]) -> Self {
        Self {
            forward: keys[0],
            backward: keys[1],
            left: keys[2],
            right: keys[3],
            rotate_camera: keys[4],
            lift_camera: keys[5],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    pub language: Language,
    pub show_fps: bool,
    pub show_timer: bool,
    pub frame_limit: u32,
    pub aspect_ratio: AspectRatio,
    pub fullscreen: bool,
    pub anisotropic_filtering: bool,
    pub per_pixel_raytrace: bool,
    pub material_detail: bool,
    pub msaa: MsaaSamples,
    pub sync_to_screen: bool,
    pub clouds: bool,
    pub volume: f32,
    pub invert_camera: bool,
    pub keys: KeyBindings,
    pub last_player: String,
    pub unlocked_levels: Vec<u8>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: Language::default(),
            show_fps: false,
            show_timer: false,
            frame_limit: 0,
            aspect_ratio: AspectRatio::default(),
            fullscreen: false,
            anisotropic_filtering: false,
            per_pixel_raytrace: false,
            material_detail: false,
            msaa: MsaaSamples::Sample4,
            sync_to_screen: false,
            clouds: true,
            volume: 1.0,
            invert_camera: false,
            keys: KeyBindings::default(),
            last_player: "name".into(),
            unlocked_levels: vec![1],
        }
    }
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
        if !preferences.volume.is_finite() {
            preferences.volume = 1.0;
        } else {
            preferences.volume = preferences.volume.clamp(0.0, 1.0);
        }
        preferences
            .unlocked_levels
            .retain(|&level| (1..=12).contains(&level));
        preferences.unlocked_levels.sort_unstable();
        preferences.unlocked_levels.dedup();
        if preferences.unlocked_levels.is_empty() {
            preferences.unlocked_levels.push(1);
        }
        preferences
            .last_player
            .retain(|c| !matches!(c, '\0' | '\r' | '\n'));
        preferences
    }

    pub(super) fn save(&self, legacy: &Path) -> Result<()> {
        let path = legacy.with_file_name("settings.json");
        let temporary = legacy.with_file_name(format!("settings-{}.tmp", std::process::id()));
        let write = || -> std::result::Result<(), Box<dyn std::error::Error>> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
            fs::rename(&temporary, &path)?;
            Ok(())
        };
        write().map_err(|error| Error(format!("Could not save {}: {error}", path.display())))
    }

    pub(super) fn unavailable_level_label(&self, level: u8) -> String {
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

    pub(super) fn next_frame_limit(&self) -> u32 {
        FRAME_LIMITS
            .iter()
            .copied()
            .find(|&limit| limit > self.frame_limit)
            .unwrap_or_default()
    }

    fn terms(&self) -> &'static Terms {
        &TERMS[self.language as usize]
    }
}

struct Terms {
    general: &'static str,
    fps: &'static str,
    timer: &'static str,
    aspect_ratio: &'static str,
    fill: &'static str,
    fullscreen: &'static str,
    windowed: &'static str,
    fullscreen_on: &'static str,
    frame_limit: &'static str,
    anisotropic: &'static str,
    per_pixel_rt: &'static str,
    material_detail: &'static str,
    msaa: &'static str,
    back: &'static str,
    yes: &'static str,
    no: &'static str,
    on: &'static str,
    off: &'static str,
}

const TERMS: [Terms; 6] = [
    Terms {
        general: "Allgemein",
        fps: "FPS anzeigen",
        timer: "Stoppuhr anzeigen",
        aspect_ratio: "Bildformat",
        fill: "Voll",
        fullscreen: "Vollbild",
        windowed: "Fenster",
        fullscreen_on: "Vollbild",
        frame_limit: "FPS-Limit",
        anisotropic: "Anisotrop",
        per_pixel_rt: "Pixel-RT",
        material_detail: "Materialdetails",
        msaa: "MSAA",
        back: "Zurück",
        yes: "Ja",
        no: "Nein",
        on: "Ein",
        off: "Aus",
    },
    Terms {
        general: "General",
        fps: "Show FPS",
        timer: "Show timer",
        aspect_ratio: "Aspect Ratio",
        fill: "Fill",
        fullscreen: "Fullscreen",
        windowed: "Windowed",
        fullscreen_on: "Fullscreen",
        frame_limit: "Frame rate limit",
        anisotropic: "Anisotropic",
        per_pixel_rt: "Per-Pixel RT",
        material_detail: "Material detail",
        msaa: "MSAA",
        back: "Back",
        yes: "Yes",
        no: "No",
        on: "On",
        off: "Off",
    },
    Terms {
        general: "General",
        fps: "Mostrar FPS",
        timer: "Mostrar cronómetro",
        aspect_ratio: "Proporción",
        fill: "Relleno",
        fullscreen: "Pantalla",
        windowed: "Ventana",
        fullscreen_on: "Completa",
        frame_limit: "Límite de FPS",
        anisotropic: "Anisotrópico",
        per_pixel_rt: "Luz + RT",
        material_detail: "Detalle de material",
        msaa: "MSAA",
        back: "Atrás",
        yes: "Sí",
        no: "No",
        on: "Sí",
        off: "No",
    },
    Terms {
        general: "Generale",
        fps: "Mostra FPS",
        timer: "Mostra cronometro",
        aspect_ratio: "Proporzioni",
        fill: "Riempi",
        fullscreen: "Schermo",
        windowed: "Finestra",
        fullscreen_on: "Intero",
        frame_limit: "Limite FPS",
        anisotropic: "Anisotropico",
        per_pixel_rt: "Luce + RT",
        material_detail: "Dettagli materiali",
        msaa: "MSAA",
        back: "Indietro",
        yes: "Sì",
        no: "No",
        on: "Sì",
        off: "No",
    },
    Terms {
        general: "Général",
        fps: "Afficher les FPS",
        timer: "Afficher le chrono",
        aspect_ratio: "Format",
        fill: "Plein",
        fullscreen: "Affichage",
        windowed: "Fenêtré",
        fullscreen_on: "Plein écran",
        frame_limit: "Limite d'images/s",
        anisotropic: "Anisotrope",
        per_pixel_rt: "Éclairage RT",
        material_detail: "Détail des matières",
        msaa: "MSAA",
        back: "Retour",
        yes: "Oui",
        no: "Non",
        on: "Oui",
        off: "Non",
    },
    Terms {
        general: "常规",
        fps: "显示帧率",
        timer: "显示计时器",
        aspect_ratio: "显示比例",
        fill: "填充",
        fullscreen: "全屏模式",
        windowed: "窗口",
        fullscreen_on: "全屏",
        frame_limit: "帧率上限",
        anisotropic: "各向异性过滤",
        per_pixel_rt: "逐像素光照光追",
        material_detail: "材质细节",
        msaa: "MSAA",
        back: "返回",
        yes: "是",
        no: "否",
        on: "开启",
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
    AspectRatio,
    Fullscreen,
    FrameLimit,
    Anisotropic,
    PerPixelRaytrace,
    MaterialDetail,
    Msaa,
}

impl Control {
    pub(super) fn action(self, preferences: &Preferences) -> Action {
        match self {
            Self::General => Action::General(true),
            Self::Language => Action::Language(preferences.language.adjacent(1)),
            Self::Fps(show) => Action::ShowFps(show),
            Self::Timer(show) => Action::ShowTimer(show),
            Self::Back => Action::General(false),
            Self::AspectRatio => Action::NextAspectRatio,
            Self::Fullscreen => Action::ToggleFullscreen,
            Self::FrameLimit => Action::NextFrameLimit,
            Self::Anisotropic => Action::ToggleAnisotropic,
            Self::PerPixelRaytrace => Action::TogglePerPixelRaytrace,
            Self::MaterialDetail => Action::ToggleMaterialDetail,
            Self::Msaa => Action::NextMsaa,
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
    blocked: Vec<egui::Rect>,
}

fn rect(scene: &SceneContext, id: u32) -> Option<egui::Rect> {
    let [l, t, r, b] = scene.rect_2d(id).ok()?;
    let bounds = egui::Rect::from_min_max(egui::pos2(l, t), egui::pos2(r, b));
    (bounds.is_finite() && bounds.is_positive()).then_some(bounds)
}

fn row_spacing(first: egui::Rect, back: egui::Rect, total_rows: usize) -> f32 {
    (back.center().y - first.center().y) / total_rows as f32
}

fn column_offset(first: egui::Rect) -> f32 {
    first.width() * (0.5 + COLUMN_GAP_RATIO * 0.5)
}

fn graphics_slot(first: egui::Rect, back: egui::Rect, row: usize, column: i8) -> egui::Rect {
    let dx = column as f32 * column_offset(first);
    let dy = row_spacing(first, back, GRAPHICS_TOTAL_ROWS) * row as f32;
    first.translate(egui::vec2(dx, dy))
}

fn option_row_centers(scene: &SceneContext) -> Option<[f32; 4]> {
    let title = rect(scene, scene.find_global(OPTIONS_TITLE, 27)?)?;
    let back = rect(scene, scene.find_global(OPTIONS_BACK, 27)?)?;
    let start = title.center().y;
    let spacing = (back.center().y - start) / 5.;
    (spacing > 0.).then(|| std::array::from_fn(|index| start + spacing * (index + 1) as f32))
}

// General is drawn by the Player, outside the four-button guest menu.
// Keep keyboard focus until the real pointer moves, even when it is parked
// over a different button. The guest still handles its own Enter and Escape.
#[derive(Default)]
pub(super) struct OptionsNavigation {
    pointer: Option<[f32; 2]>,
    keyboard_row: Option<usize>,
}

const OPTION_ROWS: [&[u8]; 4] = [
    OPTIONS_BUTTONS[0],
    OPTIONS_BUTTONS[1],
    OPTIONS_BUTTONS[2],
    OPTIONS_BACK,
];

fn focused_option(scene: &SceneContext) -> Option<(usize, u32)> {
    let over = scene.find_global(b"M_Button_Over", 30)?;
    OPTION_ROWS.iter().enumerate().find_map(|(i, name)| {
        let id = scene.find_global(name, 27)?;
        let material = scene
            .object(id)
            .ok()?
            .properties
            .get("material")?
            .object_id()
            .ok()??;
        (material == over).then_some((i + 1, id))
    })
}

pub(super) fn unhighlight_option(scene: &SceneContext) -> Option<(u32, u32)> {
    Some((
        focused_option(scene)?.1,
        scene.find_global(b"M_Button_Up", 30)?,
    ))
}

impl OptionsNavigation {
    pub(super) fn navigate(
        &mut self,
        scene: &SceneContext,
        input: &mut DeviceInput<'_>,
        hover: &mut Option<Control>,
    ) -> bool {
        let pointer = input.state.mouse.absolute_position;
        if self.pointer != pointer || input.left_pressed {
            self.keyboard_row = None;
        }
        self.pointer = pointer;
        let up = input.keys.just_pressed(KeyCode::ArrowUp);
        let down = input.keys.just_pressed(KeyCode::ArrowDown);
        if up != down && !input.left_held {
            // Row zero is General. On switching from the mouse, start at
            // the actual highlight, which the menu remembers across visits.
            let current = self.keyboard_row.unwrap_or_else(|| {
                if *hover == Some(Control::General) {
                    0
                } else {
                    focused_option(scene).map_or(1, |(row, _)| row)
                }
            });
            let count = OPTION_ROWS.len() + 1;
            self.keyboard_row = Some((current + if up { count - 1 } else { 1 }) % count);
        }
        // Consume held keys too, even if the pointer moves before release.
        input.state.keyboard.set(0xc8, false, false);
        input.state.keyboard.set(0xd0, false, false);
        if let Some(row) = self.keyboard_row {
            // Drive the existing guest hover path, without moving the system
            // cursor or generating a click. Never also advance its four-row loop.
            *hover = (row == 0).then_some(Control::General);
            input.state.mouse.absolute_position = row
                .checked_sub(1)
                .and_then(|i| scene.find_global(OPTION_ROWS[i], 27))
                .and_then(|id| rect(scene, id))
                .map(|r| [r.center().x, r.center().y]);
        }
        *hover == Some(Control::General)
            && (input.keys.just_pressed(KeyCode::Enter)
                || input.keys.just_pressed(KeyCode::NumpadEnter))
    }
}

fn activate_pressed(keys: &ballance_client::gui::ButtonInput<KeyCode>) -> bool {
    keys.just_pressed(KeyCode::Enter)
        || keys.just_pressed(KeyCode::NumpadEnter)
        || keys.just_pressed(KeyCode::Space)
}

#[derive(Default)]
pub(super) struct GeneralNavigation {
    pointer: Option<[f32; 2]>,
    focus: Option<(usize, usize)>,
}

fn general_control(row: usize, col: usize) -> Control {
    match row {
        0 => Control::Language,
        1 => Control::Fps(col == 0),
        2 => Control::Timer(col == 0),
        _ => Control::Back,
    }
}

fn general_position(control: Control) -> Option<(usize, usize)> {
    Some(match control {
        Control::Language => (0, 0),
        Control::Fps(true) => (1, 0),
        Control::Fps(false) => (1, 1),
        Control::Timer(true) => (2, 0),
        Control::Timer(false) => (2, 1),
        Control::Back => (3, 0),
        _ => return None,
    })
}

impl GeneralNavigation {
    pub(super) fn navigate(
        &mut self,
        preferences: &Preferences,
        input: &DeviceInput<'_>,
        hover: &mut Option<Control>,
    ) -> Option<Action> {
        const ROWS: usize = 4;
        let pointer = input.state.mouse.absolute_position;
        if self.pointer != pointer || input.left_pressed {
            self.focus = None;
        }
        self.pointer = pointer;

        let up = input.keys.just_pressed(KeyCode::ArrowUp);
        let down = input.keys.just_pressed(KeyCode::ArrowDown);
        let left = input.keys.just_pressed(KeyCode::ArrowLeft);
        let right = input.keys.just_pressed(KeyCode::ArrowRight);
        if !input.left_held {
            if up != down {
                let next = match self.focus.or_else(|| (*hover).and_then(general_position)) {
                    Some((row, col)) => ((row + if up { ROWS - 1 } else { 1 }) % ROWS, col),
                    None => (if up { ROWS - 1 } else { 0 }, 0),
                };
                self.focus = Some(next);
            }
            if left != right {
                let (row, col) = self
                    .focus
                    .or_else(|| (*hover).and_then(general_position))
                    .unwrap_or((0, 0));
                if row == 0 {
                    self.focus = Some((0, 0));
                    *hover = Some(Control::Language);
                    return Some(Action::Language(
                        preferences.language.adjacent(if right { 1 } else { -1 }),
                    ));
                }
                if matches!(row, 1 | 2) {
                    self.focus = Some((row, 1 - col));
                } else {
                    self.focus = Some((row, col));
                }
            }
        }
        if let Some((row, col)) = self.focus {
            *hover = Some(general_control(row, col));
        }
        if activate_pressed(input.keys) {
            return hover.map(|control| control.action(preferences));
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphicsSlotTarget {
    Player(Control),
    NativeChoice([&'static [u8]; 3]),
    NativeBack,
}

fn graphics_target(row: usize, col: usize) -> GraphicsSlotTarget {
    match (row, col) {
        (0, 0) => GraphicsSlotTarget::Player(Control::AspectRatio),
        (0, _) => GraphicsSlotTarget::Player(Control::Fullscreen),
        (1, 0) => GraphicsSlotTarget::NativeChoice(SYNC),
        (1, _) => GraphicsSlotTarget::NativeChoice(CLOUDS),
        (2, 0) => GraphicsSlotTarget::Player(Control::Anisotropic),
        (2, _) => GraphicsSlotTarget::Player(Control::PerPixelRaytrace),
        (3, 0) => GraphicsSlotTarget::Player(Control::FrameLimit),
        (3, _) => GraphicsSlotTarget::Player(Control::MaterialDetail),
        (4, _) => GraphicsSlotTarget::Player(Control::Msaa),
        _ => GraphicsSlotTarget::NativeBack,
    }
}

fn graphics_position(control: Control) -> Option<(usize, usize)> {
    Some(match control {
        Control::AspectRatio => (0, 0),
        Control::Fullscreen => (0, 1),
        Control::Anisotropic => (2, 0),
        Control::PerPixelRaytrace => (2, 1),
        Control::FrameLimit => (3, 0),
        Control::MaterialDetail => (3, 1),
        Control::Msaa => (4, 0),
        _ => return None,
    })
}

fn choice_yes_selected(scene: &SceneContext, yes_name: &[u8]) -> bool {
    let Some(id) = scene.find_global(yes_name, 27) else {
        return false;
    };
    let Some(material) = scene
        .object(id)
        .ok()
        .and_then(|o| o.properties.get("material"))
        .and_then(|v| v.object_id().ok().flatten())
    else {
        return false;
    };
    scene
        .object(material)
        .ok()
        .is_some_and(|m| m.name != b"M_Button_Inactive")
}

#[derive(Default)]
pub(super) struct GraphicsNavigation {
    pointer: Option<[f32; 2]>,
    focus: Option<(usize, usize)>,
}

impl GraphicsNavigation {
    pub(super) fn navigate(
        &mut self,
        scene: &SceneContext,
        preferences: &Preferences,
        input: &mut DeviceInput<'_>,
        hover: &mut Option<Control>,
    ) -> Option<Action> {
        const ROWS: usize = 6;
        let pointer = input.state.mouse.absolute_position;
        if self.pointer != pointer || input.left_pressed {
            self.focus = None;
        }
        self.pointer = pointer;

        let up = input.keys.just_pressed(KeyCode::ArrowUp);
        let down = input.keys.just_pressed(KeyCode::ArrowDown);
        let left = input.keys.just_pressed(KeyCode::ArrowLeft);
        let right = input.keys.just_pressed(KeyCode::ArrowRight);
        if !input.left_held {
            if up != down {
                let next = match self.focus.or_else(|| (*hover).and_then(graphics_position)) {
                    Some((row, col)) => ((row + if up { ROWS - 1 } else { 1 }) % ROWS, col),
                    None => (if up { ROWS - 1 } else { 0 }, 0),
                };
                self.focus = Some(next);
            }
            if left != right {
                let next = match self.focus.or_else(|| (*hover).and_then(graphics_position)) {
                    Some((row, col)) if row < 4 => (row, 1 - col),
                    Some(pos) => pos,
                    None => (0, usize::from(right)),
                };
                self.focus = Some(next);
            }
        }

        // Prevent the guest's legacy 1-column handler from advancing or mutating
        // hidden Resolution while navigating the 2-column Graphics grid.
        // Leave Escape (0x01) intact so Escape natively returns to Options.
        for scan in [0xc8, 0xd0, 0xcb, 0xcd, 0x1c, 0x9c, 0x39] {
            input.state.keyboard.set(scan, false, false);
        }

        let Some((row, col)) = self.focus else {
            return None;
        };
        let activate = activate_pressed(input.keys);
        match graphics_target(row, col) {
            GraphicsSlotTarget::Player(control) => {
                *hover = Some(control);
                // Point the guest hover at the hidden Resolution field (focus 0)
                // so Synch, Clouds, and Back clear their native focus highlight.
                input.state.mouse.absolute_position = scene
                    .find_global(RESOLUTION_FIELD, 27)
                    .and_then(|id| rect(scene, id))
                    .map(|r| [r.center().x, r.center().y]);
                activate.then(|| control.action(preferences))
            }
            GraphicsSlotTarget::NativeChoice(group) => {
                *hover = None;
                input.state.mouse.absolute_position = scene
                    .find_global(group[0], 27)
                    .and_then(|id| rect(scene, id))
                    .map(|r| [r.center().x, r.center().y]);
                if activate {
                    let yes = choice_yes_selected(scene, group[1]);
                    input
                        .state
                        .keyboard
                        .set(if yes { 0xcd } else { 0xcb }, true, false);
                }
                None
            }
            GraphicsSlotTarget::NativeBack => {
                *hover = None;
                input.state.mouse.absolute_position = scene
                    .find_global(GRAPHICS_BACK, 27)
                    .and_then(|id| rect(scene, id))
                    .map(|r| [r.center().x, r.center().y]);
                if activate {
                    input.state.keyboard.set(0x1c, true, false);
                }
                None
            }
        }
    }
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

pub(super) fn needs_menu_layout(scene: &SceneContext) -> bool {
    [OPTIONS_BACK, GRAPHICS_BACK].iter().any(|name| {
        scene
            .find_global(name, 27)
            .is_some_and(|id| scene.visible_2d(id).unwrap_or(false))
    }) || scene
        .find_global(MENU_BACKDROP, 27)
        .and_then(|id| scene.object(id).ok())
        .is_some_and(|o| {
            o.properties.contains_key("position_2d") || o.properties.contains_key("size_2d")
        })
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
    if graphics_open {
        arrange_graphics_grid(scene);
        set_graphics_backdrop(scene, true);
    } else {
        set_graphics_backdrop(scene, false);
        if options_open {
            // General borrows Graphics' centered row and button geometry even while Graphics is hidden.
            arrange_rows(
                scene,
                &GRAPHICS_ROWS,
                GRAPHICS_BACK,
                GRAPHICS_ROWS.len() + 1,
            );
        }
    }
}

fn set_graphics_backdrop(scene: &mut SceneContext, wide: bool) {
    let Some(id) = scene.find_global(MENU_BACKDROP, 27) else {
        return;
    };
    let Some((entity_rect, entity_flags)) = scene.entities_2d.get(&id).map(|e| (e.rect, e.flags))
    else {
        return;
    };
    if !wide {
        if let Ok(object) = scene.object_mut(id)
            && (object.properties.contains_key("position_2d")
                || object.properties.contains_key("size_2d"))
        {
            object.properties.remove("position_2d");
            object.properties.remove("size_2d");
        }
        return;
    }
    let Some(first) = scene
        .find_global(RESOLUTION_FIELD, 27)
        .and_then(|id| rect(scene, id))
    else {
        return;
    };
    let Some(back) = scene
        .find_global(GRAPHICS_BACK, 27)
        .and_then(|id| rect(scene, id))
    else {
        return;
    };
    let left_col = graphics_slot(first, back, 0, -1);
    let right_col = graphics_slot(first, back, 0, 1);
    // Preserve the authored side margin (~0.05 of screen width, 1/6 of a button width).
    let pad = first.width() / 6.0;
    let target_left = (left_col.left() - pad).max(0.);
    let target_right = right_col.right() + pad;
    let Ok(object) = scene.object(id) else {
        return;
    };
    let homogeneous = object
        .properties
        .get("homogeneous_coordinates")
        .and_then(|v| v.boolean().ok())
        .unwrap_or(entity_flags & 0x200 != 0);
    let (target_x, target_w) = if homogeneous {
        let Some([w, _]) = scene.display_size().filter(|&[w, h]| w > 0. && h > 0.) else {
            return;
        };
        let x = (target_left / w).clamp(0., 0.5);
        let width = ((target_right - target_left) / w).min(1.0 - x);
        (x, width)
    } else {
        (target_left, target_right - target_left)
    };
    let y = entity_rect[1];
    let h = entity_rect[3] - entity_rect[1];
    let eps = if homogeneous { 1e-5 } else { 0.01 };
    let matches = |key: &str, expected: [f32; 2]| {
        object
            .properties
            .get(key)
            .and_then(|v| v.float_values().ok())
            .and_then(|v| <[f32; 2]>::try_from(v).ok())
            .is_some_and(|[a, b]| (a - expected[0]).abs() < eps && (b - expected[1]).abs() < eps)
    };
    if matches("position_2d", [target_x, y]) && matches("size_2d", [target_w, h]) {
        return;
    }
    if let Ok(object) = scene.object_mut(id) {
        object
            .properties
            .insert("position_2d".into(), Value::floats(VECTOR2, [target_x, y]));
        object
            .properties
            .insert("size_2d".into(), Value::floats(VECTOR2, [target_w, h]));
    }
}

fn arrange_graphics_grid(scene: &mut SceneContext) {
    let named_rect =
        |scene: &SceneContext, name| scene.find_global(name, 27).and_then(|id| rect(scene, id));
    let Some(first) = named_rect(scene, RESOLUTION_FIELD) else {
        return;
    };
    let Some(back) = named_rect(scene, GRAPHICS_BACK) else {
        return;
    };
    let spacing = row_spacing(first, back, GRAPHICS_TOTAL_ROWS);
    if spacing <= first.height() {
        return;
    }
    let sync_target = graphics_slot(first, back, 1, -1).center();
    let clouds_target = graphics_slot(first, back, 1, 1).center();
    move_group_to(scene, &SYNC, sync_target);
    move_group_to(scene, &CLOUDS, clouds_target);
}

fn arrange_rows(scene: &mut SceneContext, rows: &[&[&[u8]]], back: &[u8], total_rows: usize) {
    let named_rect =
        |scene: &SceneContext, name| scene.find_global(name, 27).and_then(|id| rect(scene, id));
    let Some(first) = rows
        .first()
        .and_then(|row| row.first())
        .and_then(|&name| named_rect(scene, name))
    else {
        return;
    };
    let Some(back) = named_rect(scene, back) else {
        return;
    };
    let spacing = row_spacing(first, back, total_rows);
    if spacing <= first.height() {
        return;
    }
    for (index, row) in rows.iter().enumerate().skip(1) {
        let target = egui::pos2(first.center().x, first.center().y + spacing * index as f32);
        move_group_to(scene, row, target);
    }
}

fn move_group_to(scene: &mut SceneContext, row: &[&[u8]], target: egui::Pos2) {
    let Some(current) = scene.find_global(row[0], 27).and_then(|id| rect(scene, id)) else {
        return;
    };
    let offset = target - current.center();
    if offset.x.abs() < 0.01 && offset.y.abs() < 0.01 {
        return;
    }
    let positions: Vec<_> = row
        .iter()
        .filter_map(|&name| {
            let id = scene.find_global(name, 27)?;
            Some((id, rect(scene, id)?.center() + offset))
        })
        .collect();
    for (id, center) in positions {
        move_to(scene, id, center);
    }
}

fn move_to_y(scene: &mut SceneContext, id: u32, target: f32) {
    if let Some(bounds) = rect(scene, id) {
        move_to(scene, id, egui::pos2(bounds.center().x, target));
    }
}

fn move_to(scene: &mut SceneContext, id: u32, target: egui::Pos2) {
    let Some(bounds) = rect(scene, id) else {
        return;
    };
    let Some(entity) = scene.entities_2d.get(&id) else {
        return;
    };
    let Ok(object) = scene.object(id) else { return };
    let dx = target.x - bounds.center().x;
    let dy = target.y - bounds.center().y;
    if dx.abs() < 0.01 && dy.abs() < 0.01 {
        return;
    }
    let homogeneous = object
        .properties
        .get("homogeneous_coordinates")
        .and_then(|v| v.boolean().ok())
        .unwrap_or(entity.flags & 0x200 != 0);
    let [scale_x, scale_y] = if homogeneous {
        let size = if let Some(parent) = entity.parent {
            rect(scene, parent).map(|parent| [parent.width(), parent.height()])
        } else {
            scene.display_size()
        };
        let Some([w, h]) = size.filter(|&[w, h]| w > 0. && h > 0.) else {
            return;
        };
        [w, h]
    } else {
        [1., 1.]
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
            Value::floats(VECTOR2, [x + dx / scale_x, y + dy / scale_y]),
        );
    }
}

impl Menu {
    pub(super) fn layout(scene: &SceneContext, preferences: &Preferences, general: bool) -> Self {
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
            // Hide the legacy resolution field, label, and arrow buttons.
            for name in RESOLUTION_ENTITIES {
                if let Some(id) = entity(name) {
                    menu.hidden.push(id);
                    if let Some(b) = bounds(id) {
                        menu.blocked.push(b);
                    }
                }
            }
            // Two columns of full-width native buttons + centered MSAA row.
            //   Row 0: Aspect Ratio       | Fullscreen
            //   Row 1: Synch (native)     | Clouds (native)
            //   Row 2: Anisotropic        | Per-Pixel RT
            //   Row 3: Frame rate limit   | Material detail
            //   Row 4:               MSAA
            let aspect_rect = graphics_slot(first, back, 0, -1);
            let fullscreen_rect = graphics_slot(first, back, 0, 1);
            let aspect_value = match preferences.aspect_ratio {
                AspectRatio::Classic4x3 => "4:3",
                AspectRatio::Wide16x9 => "16:9",
                AspectRatio::Fill => terms.fill,
            };
            menu.entries.push(Entry {
                control: Some(Control::AspectRatio),
                entity: field,
                bounds: aspect_rect,
                label: terms.aspect_ratio,
                appearance: Appearance::Value(aspect_value.into()),
            });
            let fullscreen_value = if preferences.fullscreen {
                terms.fullscreen_on
            } else {
                terms.windowed
            };
            menu.entries.push(Entry {
                control: Some(Control::Fullscreen),
                entity: field,
                bounds: fullscreen_rect,
                label: terms.fullscreen,
                appearance: Appearance::Value(fullscreen_value.into()),
            });

            let aniso_rect = graphics_slot(first, back, 2, -1);
            let rt_rect = graphics_slot(first, back, 2, 1);
            menu.entries.push(Entry {
                control: Some(Control::Anisotropic),
                entity: field,
                bounds: aniso_rect,
                label: terms.anisotropic,
                appearance: Appearance::Value(
                    if preferences.anisotropic_filtering {
                        "16x"
                    } else {
                        terms.off
                    }
                    .into(),
                ),
            });
            menu.entries.push(Entry {
                control: Some(Control::PerPixelRaytrace),
                entity: field,
                bounds: rt_rect,
                label: terms.per_pixel_rt,
                appearance: Appearance::Value(
                    if preferences.per_pixel_raytrace {
                        terms.on
                    } else {
                        terms.off
                    }
                    .into(),
                ),
            });

            let limit_value = if preferences.frame_limit == 0 {
                terms.off.into()
            } else {
                format!("{} FPS", preferences.frame_limit)
            };
            menu.entries.push(Entry {
                control: Some(Control::FrameLimit),
                entity: field,
                bounds: graphics_slot(first, back, 3, -1),
                label: terms.frame_limit,
                appearance: Appearance::Value(limit_value),
            });
            menu.entries.push(Entry {
                control: Some(Control::MaterialDetail),
                entity: field,
                bounds: graphics_slot(first, back, 3, 1),
                label: terms.material_detail,
                appearance: Appearance::Value(
                    if preferences.material_detail {
                        terms.on
                    } else {
                        terms.off
                    }
                    .into(),
                ),
            });
            let msaa_value = match preferences.msaa {
                MsaaSamples::Off => terms.off,
                MsaaSamples::Sample2 => "2x",
                MsaaSamples::Sample4 => "4x",
            };
            menu.entries.push(Entry {
                control: Some(Control::Msaa),
                entity: field,
                bounds: graphics_slot(first, back, 4, 0),
                label: terms.msaa,
                appearance: Appearance::Value(msaa_value.into()),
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

    pub(super) fn is_options(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.control == Some(Control::General))
    }

    pub(super) fn is_graphics(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.control == Some(Control::AspectRatio))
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

    pub(super) fn blocks_pointer(&self, point: egui::Pos2) -> bool {
        self.hit(point).is_some() || self.blocked.iter().any(|bounds| bounds.contains(point))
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
                _ if highlight => over,
                Appearance::Choice { selected: true } => up,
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
        #[cfg(not(feature = "virtools"))]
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
        arrange_menu_options(&mut simulation.runtime_state_mut().edit_world().scene);
        let shared = simulation.runtime_state().scene();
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
            let options = Menu::layout(&scene, &Preferences::default(), false);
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
            let general = Menu::layout(&scene, &preferences, true);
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
                Control::Fps(true).action(&preferences),
                Action::ShowFps(true)
            ));
            assert!(matches!(
                Control::Timer(false).action(&preferences),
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
                &ballance_client::player::capture_presentation_parameters(
                    &scene,
                    simulation.runtime_state().parameters(),
                ),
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
        arrange_menu_options(&mut simulation.runtime_state_mut().edit_world().scene);
        let shared = simulation.runtime_state().scene();
        let scene = shared.borrow();
        let graphics = Menu::layout(&scene, &Preferences::default(), false);
        let controls: Vec<_> = graphics.controls().collect();
        assert_eq!(
            controls.iter().map(|&(c, _)| c).collect::<Vec<_>>(),
            [
                Control::AspectRatio,
                Control::Fullscreen,
                Control::Anisotropic,
                Control::PerPixelRaytrace,
                Control::FrameLimit,
                Control::MaterialDetail,
                Control::Msaa,
            ],
        );
        for entry in &graphics.entries {
            assert_field_label_position(entry);
            assert_value_position(&scene, entry);
        }
        let (_, aspect_rect) = controls[0];
        let (_, fullscreen_rect) = controls[1];
        let (_, aniso_rect) = controls[2];
        let (_, rt_rect) = controls[3];
        let (_, limit) = controls[4];
        let (_, detail) = controls[5];
        let (_, msaa) = controls[6];
        for name in RESOLUTION_ENTITIES {
            assert!(!graphics.show_entity(scene.find_global(name, 27).unwrap()));
        }

        let [resolution, synch, clouds, back] =
            [RESOLUTION_FIELD, SYNC[0], CLOUDS[0], GRAPHICS_BACK]
                .map(|name| rect(&scene, scene.find_global(name, 27).unwrap()).unwrap());
        assert!(graphics.blocks_pointer(resolution.center()));
        // Every Graphics button retains full authored width with clear horizontal separation.
        for bounds in [
            aspect_rect,
            fullscreen_rect,
            synch,
            clouds,
            aniso_rect,
            rt_rect,
            limit,
            detail,
            msaa,
        ] {
            assert!((bounds.size() - resolution.size()).length() < 0.01);
        }
        assert!(aspect_rect.right() + 10. < fullscreen_rect.left());
        assert!(synch.right() + 10. < clouds.left());
        assert!(aniso_rect.right() + 10. < rt_rect.left());
        assert!(limit.right() + 10. < detail.left());
        assert_eq!(detail.center().y, limit.center().y);
        assert_eq!(detail.center().x, rt_rect.center().x);
        assert_eq!(graphics.hit(detail.center()), Some(Control::MaterialDetail));
        assert!((msaa.center().x - resolution.center().x).abs() < 0.01);
        assert_eq!(graphics.hit(msaa.center()), Some(Control::Msaa));
        // The translucent backdrop widens to enclose both Graphics columns with margin.
        let backdrop = rect(&scene, scene.find_global(MENU_BACKDROP, 27).unwrap()).unwrap();
        assert!(backdrop.left() + 10. < aspect_rect.left());
        assert!(backdrop.right() > fullscreen_rect.right() + 10.);
        // Vertical rows are evenly spaced without overlap (5 rows between Row 0 and Back).
        let spacing = synch.center().y - aspect_rect.center().y;
        assert!((clouds.center().y - synch.center().y).abs() < 0.01);
        let left_col = [aspect_rect, synch, aniso_rect, limit, msaa, back];
        assert!(left_col.windows(2).all(|pair| {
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

    #[test]
    fn preferences_roundtrip_and_legacy_json_defaults() {
        let legacy: Preferences =
            serde_json::from_str(r#"{"show_fps":true,"frame_limit":120}"#).unwrap();
        assert!(legacy.show_fps);
        assert_eq!(legacy.frame_limit, 120);
        assert_eq!(legacy.aspect_ratio, AspectRatio::Classic4x3);
        assert!(!legacy.fullscreen);
        assert!(!legacy.anisotropic_filtering);
        assert!(!legacy.per_pixel_raytrace);
        assert!(!legacy.material_detail);
        assert_eq!(legacy.msaa, MsaaSamples::Sample4);
        assert!(!legacy.sync_to_screen);
        assert!(legacy.clouds);
        assert_eq!(legacy.volume, 1.0);
        assert!(!legacy.invert_camera);
        assert_eq!(legacy.keys, KeyBindings::default());
        assert_eq!(legacy.last_player, "name");
        assert_eq!(legacy.unlocked_levels, vec![1]);

        let custom = Preferences {
            aspect_ratio: AspectRatio::Wide16x9,
            fullscreen: true,
            anisotropic_filtering: true,
            per_pixel_raytrace: true,
            material_detail: true,
            msaa: MsaaSamples::Sample2,
            sync_to_screen: true,
            clouds: false,
            volume: 0.7,
            invert_camera: true,
            keys: KeyBindings::from_array([17, 31, 30, 32, 42, 57]),
            last_player: "Tester".into(),
            unlocked_levels: vec![1, 2, 3],
            ..legacy
        };
        let encoded = serde_json::to_string(&custom).unwrap();
        let decoded: Preferences = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, custom);
    }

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

    #[test]
    fn general_navigation_cycles_rows_toggles_and_language() {
        use ballance_client::gui::ButtonInput;
        let prefs = Preferences::default();
        let mut nav = GeneralNavigation::default();
        let run = |nav: &mut GeneralNavigation,
                   key: Option<KeyCode>,
                   pointer: Option<[f32; 2]>,
                   hover: &mut Option<Control>| {
            let mut keys = ButtonInput::<KeyCode>::default();
            if let Some(k) = key {
                keys.press(k);
            }
            let mut state = ballance_core::input::InputState::default();
            state.mouse.absolute_position = pointer;
            let input = DeviceInput {
                delta: std::time::Duration::ZERO,
                keys: &keys,
                state,
                focused: true,
                window_focused: true,
                over_viewport: true,
                left_pressed: false,
                left_held: false,
            };
            nav.navigate(&prefs, &input, hover)
        };

        let mut hover = None;
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Language));
        assert!(matches!(
            run(&mut nav, Some(KeyCode::ArrowRight), None, &mut hover),
            Some(Action::Language(Language::Spanish))
        ));
        assert!(matches!(
            run(&mut nav, Some(KeyCode::ArrowLeft), None, &mut hover),
            Some(Action::Language(Language::German))
        ));
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Fps(true)));
        assert!(run(&mut nav, Some(KeyCode::ArrowRight), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Fps(false)));
        assert!(matches!(
            run(&mut nav, Some(KeyCode::Space), None, &mut hover),
            Some(Action::ShowFps(false))
        ));
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Timer(false)));
        assert!(run(&mut nav, Some(KeyCode::ArrowLeft), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Timer(true)));
        assert!(matches!(
            run(&mut nav, Some(KeyCode::Enter), None, &mut hover),
            Some(Action::ShowTimer(true))
        ));
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Back));
        assert!(matches!(
            run(&mut nav, Some(KeyCode::Enter), None, &mut hover),
            Some(Action::General(false))
        ));
        // Wrapping back to top.
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), None, &mut hover).is_none());
        assert_eq!(hover, Some(Control::Language));
        // Pointer movement clears keyboard focus.
        hover = None;
        assert!(run(&mut nav, None, Some([10., 20.]), &mut hover).is_none());
        assert_eq!(hover, None);
    }

    #[test]
    fn graphics_navigation_traverses_two_columns_centered_msaa_and_back() {
        use ballance_client::gui::ButtonInput;
        let scene = SceneContext::default();
        let prefs = Preferences::default();
        let mut nav = GraphicsNavigation::default();
        let run = |nav: &mut GraphicsNavigation,
                   key: Option<KeyCode>,
                   hover: &mut Option<Control>| {
            let mut keys = ButtonInput::<KeyCode>::default();
            if let Some(k) = key {
                keys.press(k);
            }
            let mut input = DeviceInput {
                delta: std::time::Duration::ZERO,
                keys: &keys,
                state: ballance_core::input::InputState::default(),
                focused: true,
                window_focused: true,
                over_viewport: true,
                left_pressed: false,
                left_held: false,
            };
            let action = nav.navigate(&scene, &prefs, &mut input, hover);
            (action, input.state.keyboard)
        };

        let mut hover = None;
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, Some(Control::AspectRatio));
        assert!(run(&mut nav, Some(KeyCode::ArrowRight), &mut hover).0.is_none());
        assert_eq!(hover, Some(Control::Fullscreen));
        // Down through right column: Clouds (native) -> PerPixelRaytrace -> MaterialDetail -> Msaa -> Back -> Fullscreen
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, None); // Clouds (native)
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, Some(Control::PerPixelRaytrace));
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, Some(Control::MaterialDetail));
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, Some(Control::Msaa));
        assert!(matches!(
            run(&mut nav, Some(KeyCode::Enter), &mut hover).0,
            Some(Action::NextMsaa)
        ));
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, None); // Back (native)
        let (action, kb) = run(&mut nav, Some(KeyCode::Space), &mut hover);
        assert!(action.is_none());
        assert!(kb.is_held(0x1c), "Space on Back should submit Enter to guest");
        // Wrap back to row 0 preserving column 1 (Fullscreen).
        assert!(run(&mut nav, Some(KeyCode::ArrowDown), &mut hover).0.is_none());
        assert_eq!(hover, Some(Control::Fullscreen));
    }
}
