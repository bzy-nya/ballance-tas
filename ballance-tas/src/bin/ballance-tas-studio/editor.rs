//! Editing the recorded inputs, with replay rebuilt if an executed frame changes.
use super::*;
use ballance_tas::tas::{Button, Buttons, MAX_RECORD_BYTES, TasFrame};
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
    /// When enabled, physical keys toggle buttons on the selected frame while paused.
    pub(super) key_capture: bool,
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
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    pub(super) fn has_changes(&self) -> bool {
        self.dirty || self.draft.is_some()
    }

    pub(super) fn has_draft(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn discard_draft(&mut self) {
        self.draft = None;
    }

    pub(super) fn frame_index(cursor: usize, count: usize) -> usize {
        cursor.saturating_sub(1).min(count - 1)
    }

    pub(super) fn can_edit(&self, player: &DesktopPlayer) -> bool {
        player.movie.is_some()
            && !player.playing
            && !player.starting
            && !player.transport_pending
            && player.seek_target.is_none()
    }

    pub(super) fn can_capture_keys(&self, player: &DesktopPlayer) -> bool {
        self.key_capture && self.can_edit(player)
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
        if !self.can_capture_keys(player) {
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
        can_edit: bool,
        actions: &mut Vec<Action>,
    ) {
        let frames = recording.frames();
        let count = frames.len();
        let mut frame = self.selected_frame(recording, cursor);
        let edited_index = self.index;
        let original = frames[edited_index];

        // Compact 3-frame tape showing immediate context around the active frame.
        draw_frame_tape(ui, frames, edited_index, self.draft, actions);
        ui.add_space(4.);

        ui.add_enabled_ui(can_edit, |ui| {
            if let Some(keys) = widgets::keyboard(ui, None, Some(frame.keys), Some(original.keys)) {
                frame.keys = keys;
            }
            ui.add_space(4.);

            let mut millis = frame.delta.millis();
            let hz = if millis > 0. { 1000.0 / millis } else { 0.0 };
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("dt").color(widgets::MUTED))
                    .on_hover_text("Frame duration in milliseconds");
                let changed = ui
                    .add(
                        egui::DragValue::new(&mut millis)
                            .range(0.0..=f32::MAX)
                            .speed(0.05)
                            .min_decimals(2)
                            .max_decimals(6)
                            .suffix(" ms"),
                    )
                    .changed();
                if changed && let Ok(delta) = DeltaTime::from_millis(millis) {
                    frame.delta = delta;
                }
                ui.label(
                    egui::RichText::new(format!("{hz:.0} Hz"))
                        .small()
                        .monospace()
                        .color(widgets::MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for preset in [120.0_f32, 60.0_f32] {
                        let is_preset = (hz - preset).abs() < 0.25;
                        let button =
                            egui::Button::new(egui::RichText::new(format!("{preset:.0}")).small())
                                .selected(is_preset)
                                .min_size(egui::vec2(28., 20.));
                        if ui
                            .add(button)
                            .on_hover_text(format!("Set frame duration to {preset:.0} Hz"))
                            .clicked()
                            && let Ok(delta) = DeltaTime::from_hz(preset)
                        {
                            frame.delta = delta;
                        }
                    }
                });
            });

            self.set_draft(recording, frame);

            ui.separator();
            ui.horizontal(|ui| {
                let can_insert = count < MAX_RECORD_BYTES / 8;
                if ui
                    .add_enabled(can_insert, egui::Button::new("+ Blank"))
                    .on_hover_text("Insert a blank 60 Hz frame after this frame")
                    .clicked()
                {
                    actions.push(Action::Edit(Edit::Insert));
                }
                if ui
                    .add_enabled(can_insert, egui::Button::new("Duplicate"))
                    .on_hover_text("Duplicate this frame immediately after it")
                    .clicked()
                {
                    actions.push(Action::Edit(Edit::Duplicate));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let del_text = if count > 1 {
                        egui::RichText::new("Delete").color(widgets::DANGER)
                    } else {
                        egui::RichText::new("Delete")
                    };
                    if ui
                        .add_enabled(count > 1, egui::Button::new(del_text))
                        .on_hover_text("Delete this frame from the recording")
                        .clicked()
                    {
                        actions.push(Action::Edit(Edit::Delete));
                    }
                });
            });
        });
    }
}

fn draw_frame_tape(
    ui: &mut egui::Ui,
    frames: &[TasFrame],
    active_index: usize,
    draft: Option<TasFrame>,
    actions: &mut Vec<Action>,
) {
    let count = frames.len();
    let window = 3usize.min(count);
    let max_start = count.saturating_sub(window);
    let start = active_index.saturating_sub(window / 2).min(max_start);
    let end = (start + window).min(count);

    egui::Frame::new()
        .fill(egui::Color32::from_rgb(14, 19, 27))
        .stroke(egui::Stroke::new(1., widgets::CARD_BORDER))
        .corner_radius(5.)
        .inner_margin(egui::Margin::symmetric(5, 3))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 1.;
            for idx in start..end {
                let is_active = idx == active_index;
                let frame = if is_active {
                    draft.unwrap_or(frames[idx])
                } else {
                    frames[idx]
                };
                let row_bg = if is_active {
                    if draft.is_some() {
                        egui::Color32::from_rgb(56, 46, 30)
                    } else {
                        egui::Color32::from_rgb(24, 58, 60)
                    }
                } else {
                    egui::Color32::TRANSPARENT
                };
                let (rect, response) = ui
                    .allocate_exact_size(egui::vec2(ui.available_width(), 17.), egui::Sense::CLICK);
                let fill = if response.hovered() && !is_active {
                    egui::Color32::from_rgb(28, 38, 52)
                } else {
                    row_bg
                };
                ui.painter().rect_filled(rect, 3., fill);
                let num_color = if is_active {
                    if draft.is_some() {
                        widgets::AMBER
                    } else {
                        widgets::ACCENT
                    }
                } else {
                    widgets::MUTED
                };
                let prefix = if is_active { "▶" } else { " " };
                ui.painter().text(
                    egui::pos2(rect.left() + 4., rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!("{prefix}#{:<6}", idx + 1),
                    egui::FontId::monospace(10.5),
                    num_color,
                );
                let keys_str = widgets::format_buttons(frame.keys);
                let keys_color = if frame.keys.0 == 0 {
                    widgets::MUTED.gamma_multiply(0.6)
                } else if is_active && draft.is_some() {
                    widgets::AMBER
                } else {
                    egui::Color32::from_rgb(212, 224, 236)
                };
                ui.painter().text(
                    egui::pos2(rect.left() + 68., rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    keys_str,
                    egui::FontId::proportional(10.5),
                    keys_color,
                );
                ui.painter().text(
                    egui::pos2(rect.right() - 4., rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{:.1}ms", frame.delta.millis()),
                    egui::FontId::monospace(10.),
                    widgets::MUTED,
                );
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("Jump to Frame #{}", idx + 1))
                    .clicked()
                    && !is_active
                {
                    actions.push(Action::Playback(PlaybackAction::Seek(idx + 1)));
                }
            }
        });
}

impl Workspace {
    pub(super) fn new_movie(&mut self, g: &mut Gui) -> Result<()> {
        if !self.confirm_movie_change(g)? {
            return Ok(());
        }
        let movie = Recording::new(vec![blank_frame()])?;
        let frames = movie.frames().to_vec();
        g.open_recording(movie, None)?;
        g.movie_path = None;
        self.current_movie_canonical = None;
        let key_capture = self.editor.key_capture;
        self.editor = Editor {
            key_capture,
            dirty: true,
            ..Default::default()
        };
        self.timeline = Default::default();
        self.timeline.sync_frames(&frames);
        self.start_marker_scan(g);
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
                self.replace_movie_frames(g, next..next, Some(frame), next, Some(next + 1))?;
            }
            Edit::Delete => {
                let index = self.editor.index;
                self.replace_movie_frames(g, index..index + 1, None, index, None)?;
                self.editor.draft = None;
            }
        }
        Ok(())
    }

    pub(super) fn apply_frame_draft(&mut self, g: &mut Gui) -> Result<()> {
        if let Some(frame) = self.editor.draft {
            let index = self.editor.index;
            self.replace_movie_frames(g, index..index + 1, Some(frame), index, None)?;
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
        target_override: Option<usize>,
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
        self.timeline.sync_frames(movie.frames());
        self.editor.index = selected.min(count - 1);
        self.editor.dirty = true;
        let target = target_override
            .unwrap_or_else(|| p.seek_target.unwrap_or(p.cursor))
            .min(count);
        let result = g.change_recording(first_change, target);
        if result.is_ok() {
            self.start_marker_scan(g);
        }
        result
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
        self.current_movie_canonical = std::fs::canonicalize(&path).ok();
        self.library.preload_directory_of(&path);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_keys_only_edit_when_key_capture_is_enabled() {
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

        // With key capture disabled by default, physical arrow keys must not mutate the frame.
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::ArrowUp);
        workspace.shortcut(&mut g, &keys).unwrap();
        assert!(!workspace.editor.has_draft());

        // Enabling key capture routes physical keys to the input that produced the observation.
        workspace
            .apply(&mut g, Action::SetKeyCapture(true))
            .unwrap();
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
    fn space_toggles_playback_when_key_capture_is_off() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        workspace.apply(&mut g, Action::NewMovie).unwrap();
        wait_for_replay(&mut g);
        assert!(!g.player.as_ref().unwrap().playing);

        let mut keys = ButtonInput::default();
        keys.press(KeyCode::Space);
        workspace.shortcut(&mut g, &keys).unwrap();
        assert!(g.player.as_ref().unwrap().playing);

        let mut keys = ButtonInput::default();
        keys.press(KeyCode::Space);
        workspace.shortcut(&mut g, &keys).unwrap();
        assert!(!g.player.as_ref().unwrap().playing);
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
