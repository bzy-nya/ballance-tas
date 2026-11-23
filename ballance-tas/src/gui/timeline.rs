use super::egui;
use crate::tas::TasFrame;
use ballance_core::observation::GameEvent;
use std::collections::BTreeMap;

const CHECKPOINT: egui::Color32 = egui::Color32::from_rgb(255, 200, 92);
const PAUSED: egui::Color32 = egui::Color32::from_rgb(184, 151, 249);

#[derive(Default)]
pub(super) struct Timeline {
    markers: BTreeMap<usize, Marker>,
    scanned_to: usize,
    scrub: Option<usize>,
    frame_text: String,
}

#[derive(Default)]
struct Marker {
    checkpoint: bool,
    paused: Option<bool>,
}

impl Timeline {
    pub(super) fn observe(&mut self, cursor: usize, events: &[GameEvent]) {
        self.scanned_to = self.scanned_to.max(cursor);
        let mut marker = Marker::default();
        for event in events {
            match event.name.as_str() {
                "OnPostCheckpointReached" => marker.checkpoint = true,
                "OnPauseLevel" => marker.paused = Some(true),
                "OnUnpauseLevel" => marker.paused = Some(false),
                _ => {}
            }
        }
        if marker.checkpoint || marker.paused.is_some() {
            self.markers.insert(cursor, marker);
        }
    }

    pub(super) fn invalidate_after(&mut self, cursor: usize) {
        self.markers.split_off(&(cursor + 1));
        self.scanned_to = self.scanned_to.min(cursor);
    }

    fn displayed_frame(&self, cursor: usize) -> usize {
        self.scrub.unwrap_or(cursor)
    }

    pub(super) fn frame_field(
        &mut self,
        ui: &mut egui::Ui,
        cursor: usize,
        count: usize,
    ) -> Option<usize> {
        let id = ui.make_persistent_id("input-frame");
        if !ui.memory(|memory| memory.has_focus(id)) {
            self.frame_text = self.displayed_frame(cursor).to_string();
        }
        ui.label("Input");
        let response = ui.add_enabled(
            count != 0,
            egui::TextEdit::singleline(&mut self.frame_text)
                .id(id)
                .desired_width(62.)
                .char_limit(12),
        );
        let commit = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        response.on_hover_text("Enter an input number to seek. 0 is before the first input.");
        if commit {
            return self
                .frame_text
                .trim()
                .parse::<usize>()
                .ok()
                .map(|frame| frame.min(count));
        }
        None
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        frames: &[TasFrame],
        cursor: usize,
    ) -> Option<usize> {
        let count = frames.len();
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 38.),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        let rect = rect.shrink2(egui::vec2(6.0_f32.min(rect.width() * 0.25), 0.));
        let x = |frame: usize| egui::lerp(rect.x_range(), frame as f32 / count as f32);
        let frame_at = |point: egui::Pos2| {
            egui::remap_clamp(point.x, rect.x_range(), 0.0..=count as f32).round() as usize
        };
        let pointer_frame = response.interact_pointer_pos().map(frame_at);
        if response.dragged() {
            self.scrub = pointer_frame;
        }
        let seek = if response.clicked() || response.drag_stopped() {
            pointer_frame.or(self.scrub.take())
        } else {
            None
        };
        let frame = seek.unwrap_or_else(|| self.displayed_frame(cursor));
        if !response.dragged() {
            self.scrub = None;
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand);

        let plot = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 14.),
            rect.right_bottom(),
        );
        let painter = ui.painter().with_clip_rect(plot);
        painter.rect_filled(plot, 2., egui::Color32::from_rgb(25, 33, 45));

        let mut paused_at = None;
        for (&frame, marker) in &self.markers {
            match marker.paused {
                Some(true) => {
                    paused_at.get_or_insert(frame);
                }
                Some(false) => {
                    if let Some(start) = paused_at.take() {
                        paint_pause(&painter, plot, x(start), x(frame));
                    }
                }
                None => {}
            }
        }
        if let Some(start) = paused_at {
            paint_pause(&painter, plot, x(start), x(self.scanned_to));
        }

        let bins = (plot.width().max(1.) as usize).min(count);
        for i in 0..bins {
            let index = i * count / bins;
            let bits = frames[index].keys.0;
            if bits != 0 {
                let left = egui::lerp(plot.x_range(), i as f32 / bins as f32);
                let height = (5. + bits.count_ones() as f32 * 3.).min(plot.height());
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(left, plot.bottom() - height),
                        egui::vec2(2., height),
                    ),
                    0.,
                    egui::Color32::from_rgb(63, 156, 141),
                );
            }
        }
        for (&frame, marker) in &self.markers {
            let marker_x = x(frame);
            if marker.checkpoint {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., CHECKPOINT));
            }
            if marker.paused == Some(true) {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., PAUSED));
            }
        }

        let y = rect.top() + 6.;
        ui.painter().hline(
            rect.x_range(),
            y,
            egui::Stroke::new(3., egui::Color32::from_rgb(57, 72, 88)),
        );
        ui.painter()
            .circle_filled(egui::pos2(x(frame), y), 5., egui::Color32::WHITE);
        painter.vline(
            x(frame),
            plot.y_range(),
            egui::Stroke::new(1., egui::Color32::WHITE),
        );
        seek
    }
}

fn paint_pause(painter: &egui::Painter, plot: egui::Rect, start: f32, end: f32) {
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(start, plot.top()),
            egui::pos2(end, plot.bottom()),
        ),
        0.,
        PAUSED.gamma_multiply(0.35),
    );
}

pub(super) fn legend(ui: &mut egui::Ui) {
    ui.colored_label(CHECKPOINT, "Checkpoint");
    ui.colored_label(PAUSED, "Game paused");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewinding_keeps_markers_and_editing_keeps_only_the_unchanged_prefix() {
        let mut timeline = Timeline::default();
        for (cursor, name) in [
            (2, "OnPostCheckpointReached"),
            (4, "OnPauseLevel"),
            (7, "OnUnpauseLevel"),
        ] {
            timeline.observe(
                cursor,
                &[GameEvent {
                    name: name.into(),
                    data: String::new(),
                }],
            );
        }
        timeline.observe(9, &[]);
        timeline.observe(1, &[]);
        assert_eq!(timeline.scanned_to, 9);
        assert!(timeline.markers[&2].checkpoint);
        assert_eq!(timeline.markers[&4].paused, Some(true));
        assert_eq!(timeline.markers[&7].paused, Some(false));

        timeline.invalidate_after(4);
        assert_eq!(timeline.scanned_to, 4);
        assert_eq!(timeline.markers.keys().copied().collect::<Vec<_>>(), [2, 4]);
    }
}
