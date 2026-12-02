//! Editing the recorded inputs, with replay rebuilt if an executed frame changes.
use super::*;
use crate::tas::{Button, Buttons, MAX_RECORD_BYTES, TasFrame};
use ballance_core::physics::DeltaTime;
use std::io::Write;

const KEY_BINDINGS: [(Button, &[KeyCode]); 9] = [
    (Button::Up, &[KeyCode::ArrowUp]),
    (Button::Down, &[KeyCode::ArrowDown]),
    (Button::Left, &[KeyCode::ArrowLeft]),
    (Button::Right, &[KeyCode::ArrowRight]),
    (Button::Shift, &[KeyCode::ShiftLeft, KeyCode::ShiftRight]),
    (Button::Space, &[KeyCode::Space]),
    (Button::Q, &[KeyCode::KeyQ]),
    (Button::Escape, &[KeyCode::Escape]),
    (Button::Enter, &[KeyCode::Enter, KeyCode::NumpadEnter]),
];

#[derive(Default)]
pub(super) struct Editor {
    pub(super) open: bool,
    dirty: bool,
    index: usize,
    draft: Option<TasFrame>,
}

pub(super) enum Edit {
    Apply,
    Insert,
    Duplicate,
    Delete,
}

impl Editor {
    pub(super) fn has_changes(&self) -> bool {
        self.dirty || self.draft.is_some()
    }

    fn frame_index(cursor: usize, count: usize) -> usize {
        cursor.saturating_sub(1).min(count - 1)
    }

    pub(super) fn can_edit(&self, player: &DesktopPlayer) -> bool {
        self.open
            && player.movie.is_some()
            && !player.playing
            && !player.starting
            && !player.transport_pending
            && player.seek_target.is_none()
    }

    fn selected_frame(&mut self, recording: &Recording, cursor: usize) -> TasFrame {
        if let Some(draft) = self.draft {
            return draft;
        }
        self.index = Self::frame_index(cursor, recording.frames().len());
        recording.frames()[self.index]
    }

    fn set_draft(&mut self, recording: &Recording, frame: TasFrame) {
        let original = recording.frames()[self.index];
        self.draft = (frame.keys != original.keys
            || frame.delta.millis().to_bits() != original.delta.millis().to_bits())
        .then_some(frame);
    }

    pub(super) fn capture_keys(&mut self, player: &DesktopPlayer, keys: &ButtonInput<KeyCode>) {
        if !self.can_edit(player) {
            return;
        }
        let toggled = KEY_BINDINGS.iter().fold(0, |bits, (button, bindings)| {
            if bindings.iter().any(|key| keys.just_pressed(*key)) {
                bits | *button as u32
            } else {
                bits
            }
        });
        if toggled != 0 {
            let recording = player.movie.as_ref().unwrap();
            let mut frame = self.selected_frame(recording, player.cursor);
            frame.keys.0 ^= toggled;
            self.set_draft(recording, frame);
        }
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        recording: &Recording,
        cursor: usize,
        actions: &mut Vec<Action>,
    ) {
        let count = recording.frames().len();
        let mut frame = self.selected_frame(recording, cursor);
        if let Some(keys) = widgets::keyboard(ui, None, Some(frame.keys)) {
            frame.keys = keys;
        }
        let mut millis = frame.delta.millis();
        ui.horizontal(|ui| {
            ui.label("Frame duration");
            if ui
                .add(
                    egui::DragValue::new(&mut millis)
                        .range(0.0..=f32::MAX)
                        .speed(0.05)
                        .max_decimals(9)
                        .suffix(" ms"),
                )
                .changed()
                && let Ok(delta) = DeltaTime::from_millis(millis)
            {
                frame.delta = delta;
            }
        });

        self.set_draft(recording, frame);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.draft.is_some(), egui::Button::new("Apply"))
                .clicked()
            {
                actions.push(Action::Edit(Edit::Apply));
            }
            if ui
                .add_enabled(self.draft.is_some(), egui::Button::new("Reset"))
                .clicked()
            {
                self.draft = None;
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let can_insert = count < MAX_RECORD_BYTES / 8;
            for (enabled, label, edit) in [
                (can_insert, "Insert blank after", Edit::Insert),
                (can_insert, "Duplicate", Edit::Duplicate),
                (count > 1, "Delete", Edit::Delete),
            ] {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    actions.push(Action::Edit(edit));
                }
            }
        });
    }
}

impl Workspace {
    pub(super) fn new_movie(&mut self, g: &mut Gui) -> Result<()> {
        if !self.confirm_movie_change(g)? {
            return Ok(());
        }
        g.open_recording(Recording::new(vec![blank_frame()])?, None)?;
        g.movie_path = None;
        self.editor = Editor {
            open: true,
            dirty: true,
            ..Default::default()
        };
        self.timeline = Default::default();
        Ok(())
    }

    pub(super) fn edit_movie(&mut self, g: &mut Gui, edit: Edit) -> Result<()> {
        let player = g
            .player
            .as_ref()
            .ok_or_else(|| Error("Assets are still loading".into()))?;
        let cursor = player.seek_target.unwrap_or(player.cursor);
        self.editor.selected_frame(self.recording(g)?, cursor);
        if !matches!(edit, Edit::Delete) {
            self.apply_frame_draft(g)?;
        }
        match edit {
            Edit::Apply => {}
            Edit::Insert | Edit::Duplicate => {
                let index = self.editor.index;
                let frame = if matches!(edit, Edit::Insert) {
                    blank_frame()
                } else {
                    self.recording(g)?.frames()[index]
                };
                let next = index + 1;
                self.replace_movie_frames(g, next..next, Some(frame), next)?;
                g.playback(PlaybackAction::Seek(next + 1))?;
            }
            Edit::Delete => {
                let index = self.editor.index;
                self.replace_movie_frames(g, index..index + 1, None, index)?;
                self.editor.draft = None;
            }
        }
        Ok(())
    }

    pub(super) fn apply_frame_draft(&mut self, g: &mut Gui) -> Result<()> {
        if let Some(frame) = self.editor.draft {
            let index = self.editor.index;
            self.replace_movie_frames(g, index..index + 1, Some(frame), index)?;
            self.editor.draft = None;
        }
        Ok(())
    }

    fn recording<'a>(&self, g: &'a Gui) -> Result<&'a Recording> {
        g.player
            .as_ref()
            .and_then(|p| p.movie.as_ref())
            .ok_or_else(|| Error("Open a TAS recording first".into()))
    }

    fn replace_movie_frames(
        &mut self,
        g: &mut Gui,
        range: std::ops::Range<usize>,
        frame: Option<TasFrame>,
        selected: usize,
    ) -> Result<()> {
        let p = g
            .player
            .as_mut()
            .ok_or_else(|| Error("Assets are still loading".into()))?;
        let movie = p
            .movie
            .as_mut()
            .ok_or_else(|| Error("Open a TAS recording first".into()))?;
        let first_change = range.start;
        movie.replace_frames(range, frame)?;
        let count = movie.frames().len();
        self.timeline.invalidate_after(first_change);
        self.editor.index = selected.min(count - 1);
        self.editor.dirty = true;
        let target = p.seek_target.unwrap_or(p.cursor).min(count);
        g.change_recording(first_change, target)
    }

    /// Returns false when the chooser was cancelled.
    pub(super) fn save_movie(&mut self, g: &mut Gui, save_as: bool) -> Result<bool> {
        self.recording(g)?;
        let path = if let Some(path) = g.movie_path.clone().filter(|_| !save_as) {
            path
        } else {
            let name = g
                .movie_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map_or_else(
                    || "recording.tas".into(),
                    |name| name.to_string_lossy().into_owned(),
                );
            let mut dialog = rfd::FileDialog::new()
                .add_filter("Ballance TAS", &["tas"])
                .set_file_name(name);
            if let Some(parent) = g.movie_path.as_deref().and_then(Path::parent) {
                dialog = dialog.set_directory(parent);
            }
            let Some(mut path) = dialog.save_file() else {
                return Ok(false);
            };
            if path.extension().is_none() {
                path.set_extension("tas");
            }
            path
        };
        self.write_movie(g, path)?;
        Ok(true)
    }

    fn write_movie(&mut self, g: &mut Gui, path: PathBuf) -> Result<()> {
        self.apply_frame_draft(g)?;
        let bytes = self.recording(g)?.encode()?;
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let save = || -> std::io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(&bytes)?;
            file.as_file().sync_all()?;
            file.persist(&path).map_err(|error| error.error)?;
            Ok(())
        };
        save().map_err(|error| Error(format!("Could not save {}: {error}", path.display())))?;
        g.movie_path = Some(path);
        self.editor.dirty = false;
        Ok(())
    }

    pub(super) fn confirm_movie_change(&mut self, g: &mut Gui) -> Result<bool> {
        if !self.editor.has_changes() {
            return Ok(true);
        }
        use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
        match MessageDialog::new()
            .set_title("Unsaved TAS edits")
            .set_description("Save changes to this recording before continuing?")
            .set_buttons(MessageButtons::YesNoCancel)
            .show()
        {
            MessageDialogResult::Yes => self.save_movie(g, false),
            MessageDialogResult::No => Ok(true),
            _ => Ok(false),
        }
    }
}

fn blank_frame() -> TasFrame {
    TasFrame {
        delta: DeltaTime::from_hz(60.).unwrap(),
        keys: Buttons::default(),
    }
}

#[cfg(all(test, feature = "virtools"))]
mod tests {
    use super::*;

    #[test]
    fn physical_keys_edit_the_input_that_produced_the_current_observation() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        g.open_recording(
            Recording::new(vec![
                blank_frame(),
                TasFrame {
                    keys: Buttons(0x8000_0000),
                    ..blank_frame()
                },
            ])
            .unwrap(),
            None,
        )
        .unwrap();
        g.playback(PlaybackAction::Seek(2)).unwrap();
        wait_for_replay(&mut g);
        let observed = g.player.as_ref().unwrap().observation().unwrap().clone();

        workspace.apply(&mut g, Action::SetEditing(true)).unwrap();
        assert_eq!(g.player.as_ref().unwrap().observation(), Some(&observed));
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::ArrowUp);
        keys.press(KeyCode::ShiftLeft);
        keys.press(KeyCode::ShiftRight);
        workspace.shortcut(&mut g, &keys).unwrap();
        workspace.apply(&mut g, Action::Edit(Edit::Apply)).unwrap();

        let player = g.player.as_mut().unwrap();
        let frames = player.movie.as_ref().unwrap().frames();
        assert_eq!(frames[0].keys, Buttons(0));
        assert_eq!(
            frames[1].keys,
            Buttons(0x8000_0000 | Button::Up as u32 | Button::Shift as u32)
        );
        assert_eq!(player.seek_target, Some(2));
    }

    #[test]
    fn edits_and_saves_the_legacy_format_without_dropping_other_key_bits() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("edit.tas");
        std::fs::write(&destination, b"old recording").unwrap();
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        workspace.apply(&mut g, Action::NewMovie).unwrap();
        let keys = Buttons(0x8000_0000 | Button::Enter as u32 | Button::Left as u32);
        workspace.editor.draft = Some(TasFrame {
            delta: DeltaTime::from_millis(4.5).unwrap(),
            keys,
        });
        workspace
            .apply(&mut g, Action::Edit(Edit::Duplicate))
            .unwrap();
        workspace.apply(&mut g, Action::Edit(Edit::Insert)).unwrap();
        workspace.apply(&mut g, Action::Edit(Edit::Delete)).unwrap();
        assert!(workspace.editor.has_changes());
        workspace.write_movie(&mut g, destination.clone()).unwrap();
        assert!(!workspace.editor.has_changes());
        let movie = Recording::decode(&std::fs::read(destination).unwrap()).unwrap();
        assert_eq!(movie.frames().len(), 2);
        assert_eq!(movie.duration_millis(), 9.);
        assert!(movie.frames().iter().all(|frame| frame.keys == keys));
    }

    #[test]
    fn editing_an_executed_input_rebuilds_the_replay_at_the_playhead() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        workspace.apply(&mut g, Action::NewMovie).unwrap();
        g.playback(PlaybackAction::Seek(1)).unwrap();
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 1);
        workspace.editor.draft = Some(TasFrame {
            keys: Buttons(Button::Up as u32),
            ..blank_frame()
        });
        workspace.apply(&mut g, Action::Edit(Edit::Apply)).unwrap();
        let player = g.player.as_ref().unwrap();
        assert!(player.transport_pending);
        assert_eq!(player.seek_target, Some(1));
        assert!(!player.playing);
        wait_for_replay(&mut g);
        let player = g.player.as_ref().unwrap();
        assert_eq!(player.cursor, 1);
        assert!(
            player
                .observation()
                .unwrap()
                .input
                .as_ref()
                .unwrap()
                .keyboard
                .is_held(0xc8)
        );
    }
}
