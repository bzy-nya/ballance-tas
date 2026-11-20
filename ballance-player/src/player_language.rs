//! The desktop player's language preference and the original menu string bindings.
use ballance_core::{Error, Result, SimulationConfig, resources::ResourcePack};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use virtools_runtime::{
    assets::{
        parameter::Value,
        table::{Cell, Column, ColumnType, Table},
    },
    query::Query,
    session::Session,
    system::{RegistryValue, VirtualSystem},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Language {
    #[serde(rename = "de")]
    German,
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "es")]
    Spanish,
    #[serde(rename = "it")]
    Italian,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "zh")]
    Chinese,
}

impl Language {
    const ALL: [Self; 6] = [
        Self::German,
        Self::English,
        Self::Spanish,
        Self::Italian,
        Self::French,
        Self::Chinese,
    ];
    const COLUMNS: [&'static [u8]; 6] = [
        b"german", b"english", b"spanish", b"italian", b"french", b"chinese",
    ];
    const CODES: [&'static str; 6] = ["de", "en", "es", "it", "fr", "zh"];

    pub(crate) fn name(self) -> &'static str {
        [
            "Deutsch",
            "English",
            "Español",
            "Italiano",
            "Français",
            "简体中文",
        ][self as usize]
    }
    pub(crate) fn label(self) -> &'static str {
        ["Sprache", "Language", "Idioma", "Lingua", "Langue", "语言"][self as usize]
    }
    pub(crate) fn adjacent(self, step: i32) -> Self {
        Self::ALL[(self as i32 + step).rem_euclid(Self::ALL.len() as i32) as usize]
    }
    pub(crate) fn apply_at_startup(self, config: &mut SimulationConfig) {
        self.set_registry(&mut config.system);
        config.system.files.insert(
            b"../Text/Tutorial6.txt",
            &include_bytes!("player_locales/zh-tutorial.txt")[..],
        );
    }
    fn set_registry(self, system: &mut VirtualSystem) {
        system.set_registry(
            br"Software\Ballance\Settings\",
            b"Language",
            RegistryValue::Dword(self as u32),
        );
    }
    fn column(self, table: &Table) -> Result<i32> {
        table
            .columns
            .iter()
            .position(|column| {
                column
                    .name
                    .eq_ignore_ascii_case(Self::COLUMNS[self as usize])
            })
            .map(|index| index as i32)
            .ok_or_else(|| Error(format!("The game resources do not include {}", self.name())))
    }
    pub(crate) fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|code| Self::CODES.iter().position(|saved| *saved == code.trim()))
            .map(|index| Self::ALL[index])
            .unwrap_or_default()
    }

    pub(crate) fn apply_in_menu(self, session: &Session) -> Result<()> {
        const GET_CELL: [u32; 2] = [0x33b99f51, 0x07d95c45];
        let scene = session.scene();
        let parameters = session.parameters();
        let (language_id, settings_id, settings_column, column, strings, key_names) = {
            let scene = scene.borrow();
            let menu = scene
                .resources
                .get("Menu")
                .ok_or_else(|| Error("Options menu is not loaded".into()))?;
            let query = Query::new(&menu.source);
            let init = query.script(b"Menu_Init")?;
            let local = query.unique(
                query
                    .behavior(init)?
                    .local_parameters
                    .iter()
                    .copied()
                    .filter(|&id| query.name(id).is_ok_and(|name| name == b"Language ID")),
                "Menu_Init language",
            )?;
            let language_id = scene.resolve("Menu", local)?;
            let table_id = |name: &[u8]| {
                scene.find_global(name, 52).ok_or_else(|| {
                    Error(format!(
                        "Missing menu table {}",
                        String::from_utf8_lossy(name)
                    ))
                })
            };
            let translations_id = table_id(b"language")?;
            let translations = &scene.tables[&translations_id];
            let column = self.column(translations)?;
            let settings_id = table_id(b"GameSettings")?;
            let settings_column = scene.tables[&settings_id]
                .columns
                .iter()
                .position(|col| col.name == b"Language")
                .ok_or_else(|| Error("Missing GameSettings language column".into()))?
                as i32;

            // Refresh only the strings produced by the original Menu_Init lookups.
            // Running the entire script again would also reload options and score tables.
            let mut strings = Vec::new();
            for node in query.nodes(init, GET_CELL)? {
                if query.input_source(node, 1).ok() != Some(local) {
                    continue;
                }
                let behavior = query.behavior(node)?;
                let Some(target) = behavior.target else {
                    continue;
                };
                if parameters
                    .read(scene.resolve("Menu", target)?)?
                    .object_id()?
                    != Some(translations_id)
                {
                    continue;
                }
                let row = parameters
                    .read(scene.resolve("Menu", behavior.input_parameters[0])?)?
                    .as_int()?;
                let output = scene.resolve("Menu", behavior.output_parameters[0])?;
                let text = translations
                    .cell_value(row, column, &parameters)?
                    .ok_or_else(|| Error(format!("Missing translation row {row}")))?;
                strings.push((output, text));
            }
            if strings.is_empty() {
                return Err(Error("Menu has no localized string bindings".into()));
            }
            let keys = &scene.tables[&table_id(b"all_keys")?];
            let key_column = self.column(keys)?;
            let mut key_names = Vec::new();
            for (codes, names) in [
                (b"Keyboard".as_slice(), b"Keyboard_Strings".as_slice()),
                (b"Keyboard_Backup", b"Keyboard_Strings_Backup"),
            ] {
                let codes = &scene.tables[&scene.find("Menu", codes, 52)?];
                let names = scene.find("Menu", names, 52)?;
                for slot in 0..codes.columns.len() as i32 {
                    let Some(code) = codes.cell_value(0, slot, &parameters)? else {
                        continue;
                    };
                    if let Some(row) = keys.find_row(0, 1, &code, 0, &parameters)?
                        && let Some(text) = keys.cell_value(row as i32, key_column, &parameters)?
                    {
                        key_names.push((names, slot, text));
                    }
                }
            }
            (
                language_id,
                settings_id,
                settings_column,
                column,
                strings,
                key_names,
            )
        };
        parameters.write(language_id, Value::integer(column))?;
        for (id, text) in strings {
            parameters.write(id, text)?;
        }
        let mut scene = scene.borrow_mut();
        scene.tables.get_mut(&settings_id).unwrap().set_cell(
            0,
            settings_column,
            &Value::integer(column),
            &parameters,
        )?;
        for (id, slot, text) in key_names {
            scene
                .tables
                .get_mut(&id)
                .unwrap()
                .set_cell(0, slot, &text, &parameters)?;
        }
        self.set_registry(&mut scene.system);
        Ok(())
    }
}

pub(crate) fn prepare_locales(pack: &mut ResourcePack) -> Result<()> {
    let labels: std::collections::BTreeMap<_, _> = include_str!("player_locales/zh-menu.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(name, text)| (name.as_bytes(), text.as_bytes()))
        .collect();
    pack.prepare("Language", "Simplified Chinese menu strings", |scene| {
        for table in scene.tables.values_mut() {
            if Language::Chinese.column(table).is_ok() {
                continue;
            }
            let Some(english) = table.columns.iter().position(|col| col.name == b"english") else {
                continue;
            };
            let descriptions = table
                .columns
                .first()
                .is_some_and(|col| col.name == b"description");
            table.columns.push(Column {
                name: b"chinese".to_vec(),
                kind: ColumnType::String,
            });
            for row in &mut table.rows {
                let Cell::String(original) = &row[english] else {
                    return Err(Error("Language table has a non-string English cell".into()));
                };
                let text = if descriptions {
                    let Cell::String(description) = &row[0] else {
                        return Err(Error("Language table has an invalid description".into()));
                    };
                    if let Some(level) = description.strip_prefix(b"Menu_Start Button Level") {
                        format!("第 {} 关", String::from_utf8_lossy(level)).into_bytes()
                    } else {
                        labels
                            .get(description.as_slice())
                            .copied()
                            .unwrap_or(original)
                            .to_vec()
                    }
                } else {
                    chinese_key_name(original).to_vec()
                };
                row.push(Cell::String(text));
            }
        }
        Ok(())
    })
}

fn chinese_key_name(english: &[u8]) -> &[u8] {
    match english {
        b"Up Arrow" | b"Up" | b"Arrow up" => "方向键上".as_bytes(),
        b"Down Arrow" | b"Down" | b"Arrow down" => "方向键下".as_bytes(),
        b"Left Arrow" | b"Left" | b"Arrow left" => "方向键左".as_bytes(),
        b"Right Arrow" | b"Right" | b"Arrow right" => "方向键右".as_bytes(),
        b"Space" | b"Spacebar" | b"space" => "空格".as_bytes(),
        b"back" => "退格".as_bytes(),
        b"tab" => "制表键".as_bytes(),
        b"ctrl" => "左 Ctrl".as_bytes(),
        b"right shift" => "右 Shift".as_bytes(),
        b"alternate" => "左 Alt".as_bytes(),
        other => other,
    }
}

pub(crate) fn preference_path() -> Option<PathBuf> {
    let directory = if cfg!(target_os = "windows") {
        env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        env::home_dir().map(|home| home.join("Library/Application Support"))
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::home_dir().map(|home| home.join(".config")))
    };
    directory.map(|dir| dir.join("ballance-player").join("language"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::environment;
    use ballance_core::tas_support::{BmlCompatibility, sr_timer::SrTimerVersion};
    use ballance_core::{
        Simulation, input::InputFrame, runtime::GameplayRuntime, utility::DeltaTime,
    };

    fn menu_label(session: &Session, name: &[u8]) -> String {
        let scene = session.scene();
        let scene = scene.borrow();
        let target = scene.find_global(name, 27).unwrap();
        let binding = scene
            .render_bindings
            .values()
            .find(|b| b.target == target)
            .unwrap();
        let value = session.parameters().read(binding.inputs[1]).unwrap();
        String::from_utf8_lossy(value.string().unwrap()).into_owned()
    }

    #[test]
    fn authored_tutorial_loads_all_six_languages() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
            let (mut pack, config) =
                environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
            prepare_locales(&mut pack).unwrap();
            for language in Language::ALL {
                let mut config = config.clone();
                language.apply_at_startup(&mut config);
                let mut simulation = Simulation::with_hooks(
                    pack.clone(),
                    config,
                    BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 1)
                        .unwrap()
                        .with_gameplay_runtime(runtime)
                        .unwrap(),
                )
                .unwrap();
                let input = InputFrame {
                    delta: DeltaTime::from_hz(120.).unwrap(),
                    state: Default::default(),
                };
                let filename = format!("../Text/Tutorial{}.txt", language as usize + 1);
                let source = simulation
                    .session()
                    .scene()
                    .borrow()
                    .system
                    .files
                    .get(filename.as_bytes())
                    .unwrap();
                let source: Vec<_> = source
                    .iter()
                    .copied()
                    .filter(|&byte| byte != b'\r')
                    .collect();
                let expected: Vec<_> = source.split(|&byte| byte == b'*').collect();
                assert_eq!(expected.len(), 10);
                let mut chapters = Vec::new();
                for _ in 0..4500 {
                    simulation.step(&input).unwrap();
                    let shared = simulation.session().scene();
                    let scene = shared.borrow();
                    let Some(id) = scene.find_global(b"Tutorialtext", 52) else {
                        continue;
                    };
                    let parameters = simulation.session().parameters();
                    chapters = (0..10)
                        .filter_map(|column| {
                            let value = scene.tables[&id]
                                .cell_value(0, column, &parameters)
                                .unwrap()?;
                            Some(value.string().unwrap().to_vec())
                        })
                        .collect();
                    if chapters.len() == 10 && !chapters[0].is_empty() {
                        break;
                    }
                }
                assert_eq!(chapters.len(), expected.len(), "{runtime:?} {language:?}");
                for (index, (chapter, expected)) in chapters.iter().zip(expected).enumerate() {
                    assert!(
                        chapter == expected,
                        "{runtime:?} {language:?} chapter {} differs from its tutorial file",
                        index + 1
                    );
                }
            }
        }
    }

    #[test]
    fn english_default_and_live_options_language_in_both_runtimes() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
            let (mut pack, mut config) =
                environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
            prepare_locales(&mut pack).unwrap();
            Language::default().apply_at_startup(&mut config);
            let mut simulation = Simulation::with_hooks(
                pack,
                config,
                BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 1)
                    .unwrap()
                    .with_manual_menu()
                    .with_gameplay_runtime(runtime)
                    .unwrap(),
            )
            .unwrap();
            let mut input = InputFrame {
                delta: DeltaTime::from_hz(120.).unwrap(),
                state: Default::default(),
            };
            for _ in 0..1450 {
                simulation.step(&input).unwrap();
            }
            assert_eq!(menu_label(simulation.session(), b"M_Main_But_3"), "Options");
            let shared = simulation.session().scene();
            let point = {
                let scene = shared.borrow();
                let button = scene.find_global(b"M_Main_But_3", 27).unwrap();
                let [l, t, r, b] = scene.rect_2d(button).unwrap();
                [(l + r) * 0.5, (t + b) * 0.5]
            };
            input.state.mouse.absolute_position = Some(point);
            simulation.step(&input).unwrap();
            input.state.mouse.buttons = 1;
            simulation.step(&input).unwrap();
            input.state.mouse.buttons = 0;
            for _ in 0..25 {
                simulation.step(&input).unwrap();
            }
            assert_eq!(
                menu_label(simulation.session(), b"M_Options_Title"),
                "Options"
            );
            let key_name = || {
                let scene = shared.borrow();
                let id = scene.find("Menu", b"Keyboard_Strings", 52).unwrap();
                let name = scene.tables[&id]
                    .cell_value(0, 0, &simulation.session().parameters())
                    .unwrap()
                    .unwrap();
                name.string().unwrap().to_vec()
            };
            let english_key = key_name();
            assert!(!english_key.is_empty());
            for (language, expected) in [
                (Language::German, "Optionen"),
                (Language::Spanish, "Opciones"),
                (Language::Italian, "Opzioni"),
                (Language::French, "Options"),
                (Language::Chinese, "设置"),
                (Language::English, "Options"),
            ] {
                let frame = simulation.next_frame();
                language.apply_in_menu(simulation.session()).unwrap();
                assert_eq!(simulation.next_frame(), frame);
                assert_eq!(
                    menu_label(simulation.session(), b"M_Options_Title"),
                    expected
                );
                if language == Language::German {
                    assert_ne!(key_name(), english_key);
                }
                let scene = shared.borrow();
                let settings = scene.find_global(b"GameSettings", 52).unwrap();
                let table = &scene.tables[&settings];
                let col = table
                    .columns
                    .iter()
                    .position(|c| c.name == b"Language")
                    .unwrap();
                assert_eq!(
                    table
                        .cell_value(0, col as i32, &simulation.session().parameters())
                        .unwrap()
                        .unwrap()
                        .as_int()
                        .unwrap(),
                    language as i32 + 1
                );
            }
        }
    }
}
