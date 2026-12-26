//! Plain-text highscore persistence and structured in-memory table bridge.
//!
//! Native `ballance-player` stores all settings in `settings.json` and level
//! highscores in plain-text `highscores.txt`, bypassing binary `Database.tdb`
//! files completely.
use crate::player_settings::{KeyBindings, Preferences};
use ballance_core::{Error, Result};
use ballance_host::assets::table::{Cell, Column, ColumnType, Table};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::Path,
    sync::Arc,
};

pub(crate) const PRIMARY_SCORE_LEVELS: u8 = 13;
pub(crate) const MAX_SCORE_LEVELS: u8 = 20;
pub(crate) const SCORES_PER_LEVEL: usize = 10;
const UNLOCK_LEVEL_COUNT: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScoreEntry {
    pub name: String,
    pub points: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HighScores {
    levels: BTreeMap<u8, Vec<ScoreEntry>>,
}

impl Default for HighScores {
    fn default() -> Self {
        let mut levels = BTreeMap::new();
        for level in 1..=MAX_SCORE_LEVELS {
            levels.insert(level, default_level_scores(level));
        }
        Self { levels }
    }
}

impl HighScores {
    pub(crate) fn level(&self, level: u8) -> &[ScoreEntry] {
        self.levels.get(&level).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn load(legacy: &Path) -> Self {
        let path = legacy.with_file_name("highscores.txt");
        fs::read_to_string(path)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, legacy: &Path) -> Result<()> {
        let path = legacy.with_file_name("highscores.txt");
        let temporary = legacy.with_file_name(format!("highscores-{}.tmp", std::process::id()));
        let text = self.format_text();
        let write = || -> std::result::Result<(), Box<dyn std::error::Error>> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&temporary, text.as_bytes())?;
            fs::rename(&temporary, &path)?;
            Ok(())
        };
        write().map_err(|error| Error(format!("Could not save {}: {error}", path.display())))
    }

    pub(crate) fn parse(text: &str) -> Self {
        let mut scores = Self::default();
        let mut parsed: BTreeMap<u8, Vec<ScoreEntry>> = BTreeMap::new();
        let mut current_level: Option<u8> = None;

        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                current_level = parse_level_header(section);
                if let Some(level) = current_level {
                    parsed.entry(level).or_default();
                }
                continue;
            }
            if let Some(level) = current_level
                && let Some(entry) = parse_score_line(line)
            {
                parsed.entry(level).or_default().push(entry);
            }
        }

        for (level, mut entries) in parsed {
            entries.truncate(SCORES_PER_LEVEL);
            let defaults = default_level_scores(level);
            while entries.len() < SCORES_PER_LEVEL {
                entries.push(defaults[entries.len()].clone());
            }
            scores.levels.insert(level, entries);
        }
        scores
    }

    pub(crate) fn format_text(&self) -> String {
        let mut out = String::from("# Ballance Highscores (PlayerName<TAB>Points)\n");
        let mut wrote_section = false;
        for level in 1..=MAX_SCORE_LEVELS {
            let entries = self
                .levels
                .get(&level)
                .cloned()
                .unwrap_or_else(|| default_level_scores(level));
            if level > PRIMARY_SCORE_LEVELS && entries == default_level_scores(level) {
                continue;
            }
            if wrote_section {
                out.push('\n');
            }
            wrote_section = true;
            let _ = writeln!(out, "[Level {level:02}]");
            for entry in entries.iter().take(SCORES_PER_LEVEL) {
                let name = sanitize_name(&entry.name);
                let _ = writeln!(out, "{name}\t{}", entry.points);
            }
        }
        out
    }
}

fn default_level_scores(level: u8) -> Vec<ScoreEntry> {
    let (name, top_points) = if level == 12 {
        ("Mrs. Default", 7000)
    } else {
        ("Mr. Default", 4000)
    };
    (0..SCORES_PER_LEVEL as i32)
        .map(|i| ScoreEntry {
            name: name.into(),
            points: top_points - i * 400,
        })
        .collect()
}

fn parse_level_header(section: &str) -> Option<u8> {
    let inner = section.trim();
    let rest = if inner
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("level"))
    {
        inner[5..].trim()
    } else {
        inner
    };
    let level: u8 = rest.parse().ok()?;
    (1..=MAX_SCORE_LEVELS).contains(&level).then_some(level)
}

fn parse_score_line(line: &str) -> Option<ScoreEntry> {
    let (raw_name, raw_points) = line
        .rsplit_once('\t')
        .or_else(|| line.trim().rsplit_once(char::is_whitespace))?;
    let points: i32 = raw_points.trim().parse().ok()?;
    let name = sanitize_name(raw_name.trim());
    Some(ScoreEntry { name, points })
}

fn sanitize_name(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !matches!(c, '\0' | '\r' | '\n' | '\t'))
        .collect()
}

/// Build the full set of guest database tables directly from `settings.json`
/// (`Preferences`) and `highscores.txt` (`HighScores`).
pub(crate) fn build_database_tables(
    preferences: &Preferences,
    scores: &HighScores,
) -> Arc<BTreeMap<Vec<u8>, Table>> {
    let mut tables = BTreeMap::new();
    tables.insert(b"DB_Options".to_vec(), build_options_table(preferences));
    tables.insert(
        b"DB_Levelfreischaltung".to_vec(),
        build_unlocks_table(&preferences.unlocked_levels),
    );
    for level in 1..=MAX_SCORE_LEVELS {
        let name = format!("DB_Highscore_Lv{level:02}").into_bytes();
        let entries = scores.level(level);
        tables.insert(name, build_highscore_table(level, entries));
    }
    Arc::new(tables)
}

/// Read back updated settings and highscores after the runtime saves its tables.
/// Returns `(preferences_changed, scores_changed)`.
pub(crate) fn sync_from_database_tables(
    tables: &BTreeMap<Vec<u8>, Table>,
    preferences: &mut Preferences,
    scores: &mut HighScores,
) -> (bool, bool) {
    let mut prefs_changed = false;
    let mut scores_changed = false;

    if let Some(options) = tables.get(b"DB_Options".as_slice())
        && let Some(row) = options.rows.first()
    {
        if let Some(Cell::Float(volume)) = row.first()
            && volume.is_finite()
        {
            let clamped = volume.clamp(0.0, 1.0);
            if (preferences.volume - clamped).abs() > 1e-6 {
                preferences.volume = clamped;
                prefs_changed = true;
            }
        }
        if let Some(Cell::Integer(sync)) = row.get(1) {
            let sync = *sync != 0;
            if preferences.sync_to_screen != sync {
                preferences.sync_to_screen = sync;
                prefs_changed = true;
            }
        }
        let mut keys = preferences.keys.as_array();
        let mut keys_changed = false;
        for (slot, dst) in keys.iter_mut().enumerate() {
            if let Some(Cell::Integer(value)) = row.get(slot + 2)
                && *dst != *value
            {
                *dst = *value;
                keys_changed = true;
            }
        }
        if keys_changed {
            preferences.keys = KeyBindings::from_array(keys);
            prefs_changed = true;
        }
        if let Some(Cell::Integer(invert)) = row.get(8) {
            let invert = *invert != 0;
            if preferences.invert_camera != invert {
                preferences.invert_camera = invert;
                prefs_changed = true;
            }
        }
        if let Some(Cell::String(name)) = row.get(9) {
            let name = sanitize_name(&String::from_utf8_lossy(name));
            if preferences.last_player != name {
                preferences.last_player = name;
                prefs_changed = true;
            }
        }
        if let Some(Cell::Integer(clouds)) = row.get(10) {
            let clouds = *clouds != 0;
            if preferences.clouds != clouds {
                preferences.clouds = clouds;
                prefs_changed = true;
            }
        }
    }

    if let Some(unlocks) = tables.get(b"DB_Levelfreischaltung".as_slice()) {
        let mut next_unlocks = Vec::new();
        for (index, row) in unlocks.rows.iter().take(UNLOCK_LEVEL_COUNT).enumerate() {
            if matches!(row.first(), Some(Cell::Integer(v)) if *v != 0) {
                next_unlocks.push((index + 1) as u8);
            }
        }
        if next_unlocks.is_empty() {
            next_unlocks.push(1);
        }
        if preferences.unlocked_levels != next_unlocks {
            preferences.unlocked_levels = next_unlocks;
            prefs_changed = true;
        }
    }

    for level in 1..=MAX_SCORE_LEVELS {
        let key = format!("DB_Highscore_Lv{level:02}").into_bytes();
        let Some(table) = tables.get(&key) else {
            continue;
        };
        let defaults = default_level_scores(level);
        let mut entries = Vec::with_capacity(SCORES_PER_LEVEL);
        for (index, row) in table.rows.iter().take(SCORES_PER_LEVEL).enumerate() {
            let name = match row.first() {
                Some(Cell::String(bytes)) => sanitize_name(&String::from_utf8_lossy(bytes)),
                _ => defaults[index].name.clone(),
            };
            let points = match row.get(1) {
                Some(Cell::Integer(points)) => *points,
                _ => defaults[index].points,
            };
            entries.push(ScoreEntry { name, points });
        }
        while entries.len() < SCORES_PER_LEVEL {
            entries.push(defaults[entries.len()].clone());
        }
        if scores.levels.get(&level) != Some(&entries) {
            scores.levels.insert(level, entries);
            scores_changed = true;
        }
    }

    (prefs_changed, scores_changed)
}

fn build_options_table(preferences: &Preferences) -> Table {
    let keys = preferences.keys.as_array();
    let volume = if preferences.volume.is_finite() {
        preferences.volume.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Table {
        columns: vec![
            Column {
                name: b"Volume".to_vec(),
                kind: ColumnType::Float,
            },
            Column {
                name: b"Synch to Screen?".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Key Forward".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Key Backward".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Key Left".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Key Right".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Key Rotate Cam".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Key Lift Cam".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"Invert Cam Rotation?".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"LastPlayer".to_vec(),
                kind: ColumnType::String,
            },
            Column {
                name: b"CloudLayer?".to_vec(),
                kind: ColumnType::Integer,
            },
        ],
        rows: vec![vec![
            Cell::Float(volume),
            Cell::Integer(i32::from(preferences.sync_to_screen)),
            Cell::Integer(keys[0]),
            Cell::Integer(keys[1]),
            Cell::Integer(keys[2]),
            Cell::Integer(keys[3]),
            Cell::Integer(keys[4]),
            Cell::Integer(keys[5]),
            Cell::Integer(i32::from(preferences.invert_camera)),
            Cell::String(sanitize_name(&preferences.last_player).into_bytes()),
            Cell::Integer(i32::from(preferences.clouds)),
        ]],
        order: 0,
        column_index: 0,
        key_column: -1,
    }
}

fn build_unlocks_table(unlocked_levels: &[u8]) -> Table {
    let rows = (1..=UNLOCK_LEVEL_COUNT as u8)
        .map(|level| vec![Cell::Integer(i32::from(unlocked_levels.contains(&level)))])
        .collect();
    Table {
        columns: vec![Column {
            name: b"Freigeschaltet?".to_vec(),
            kind: ColumnType::Integer,
        }],
        rows,
        order: 0,
        column_index: 0,
        key_column: -1,
    }
}

fn build_highscore_table(level: u8, entries: &[ScoreEntry]) -> Table {
    let defaults = default_level_scores(level);
    let rows = (0..SCORES_PER_LEVEL)
        .map(|i| {
            let entry = entries.get(i).unwrap_or(&defaults[i]);
            vec![
                Cell::String(sanitize_name(&entry.name).into_bytes()),
                Cell::Integer(entry.points),
            ]
        })
        .collect();
    Table {
        columns: vec![
            Column {
                name: b"Playername".to_vec(),
                kind: ColumnType::String,
            },
            Column {
                name: b"Points".to_vec(),
                kind: ColumnType::Integer,
            },
        ],
        rows,
        order: 0,
        column_index: 0,
        key_column: -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highscores_plain_text_roundtrip_and_manual_edits() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("language");

        let mut scores = HighScores::default();
        assert_eq!(scores.level(1)[0].name, "Mr. Default");
        assert_eq!(scores.level(1)[0].points, 4000);
        assert_eq!(scores.level(12)[0].name, "Mrs. Default");
        assert_eq!(scores.level(12)[0].points, 7000);

        scores.levels.get_mut(&1).unwrap()[0] = ScoreEntry {
            name: "Alice".into(),
            points: 9876,
        };
        scores.save(&legacy).unwrap();

        let text = fs::read_to_string(dir.path().join("highscores.txt")).unwrap();
        assert!(text.contains("[Level 01]"));
        assert!(text.contains("Alice\t9876"));
        assert!(text.contains("[Level 13]"));
        assert!(!text.contains("[Level 14]"));

        let reloaded = HighScores::load(&legacy);
        assert_eq!(reloaded, scores);

        // Hand-edited partial file with spaces still parses cleanly and pads to 10 rows.
        // Non-ASCII headers whose byte offset 5 falls inside a UTF-8 codepoint must not panic.
        let edited = HighScores::parse(
            "# custom\n[关卡 01]\nIgnored\t1111\n[Level 03]\nSpeed Runner 5555\nBob\t4321\n",
        );
        assert_eq!(edited.level(1)[0].name, "Mr. Default");
        assert_eq!(edited.level(3).len(), SCORES_PER_LEVEL);
        assert_eq!(edited.level(3)[0].name, "Speed Runner");
        assert_eq!(edited.level(3)[0].points, 5555);
        assert_eq!(edited.level(3)[1].name, "Bob");
        assert_eq!(edited.level(3)[1].points, 4321);
        assert_eq!(edited.level(3)[2].points, 3200);
    }

    #[test]
    fn database_tables_bridge_roundtrips_preferences_and_scores() {
        let mut prefs = Preferences {
            sync_to_screen: true,
            clouds: false,
            volume: 0.6,
            invert_camera: true,
            keys: KeyBindings::from_array([17, 31, 30, 32, 42, 57]),
            last_player: "PlayerOne".into(),
            unlocked_levels: vec![1, 2, 3],
            ..Preferences::default()
        };
        let mut scores = HighScores::default();
        scores.levels.get_mut(&2).unwrap()[0] = ScoreEntry {
            name: "PlayerOne".into(),
            points: 8888,
        };

        let tables = build_database_tables(&prefs, &scores);
        let mut restored_prefs = Preferences::default();
        let mut restored_scores = HighScores::default();
        let (prefs_changed, scores_changed) =
            sync_from_database_tables(&tables, &mut restored_prefs, &mut restored_scores);
        assert!(prefs_changed);
        assert!(scores_changed);
        assert_eq!(restored_prefs.sync_to_screen, prefs.sync_to_screen);
        assert_eq!(restored_prefs.clouds, prefs.clouds);
        assert!((restored_prefs.volume - prefs.volume).abs() < 1e-6);
        assert_eq!(restored_prefs.invert_camera, prefs.invert_camera);
        assert_eq!(restored_prefs.keys, prefs.keys);
        assert_eq!(restored_prefs.last_player, prefs.last_player);
        assert_eq!(restored_prefs.unlocked_levels, prefs.unlocked_levels);
        assert_eq!(restored_scores, scores);

        // Second sync with identical state reports no changes.
        let (prefs_changed, scores_changed) =
            sync_from_database_tables(&tables, &mut prefs, &mut scores);
        assert!(!prefs_changed);
        assert!(!scores_changed);
    }
}
