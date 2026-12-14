use super::{egui, widgets};
use ballance_tas::{
    player::{Player, Step},
    replay::startup_inputs,
    tas::{Buttons, Recording, TasFrame},
};
use ballance_core::{
    SimulationConfig, observation::GameEvent, resources::ResourcePack, runtime::GameplayRuntime,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const INPUT_BAR: egui::Color32 = egui::Color32::from_rgb(63, 156, 141);
const CHECKPOINT: egui::Color32 = egui::Color32::from_rgb(255, 200, 92);
const PAUSED: egui::Color32 = egui::Color32::from_rgb(184, 151, 249);

fn pause_change(events: &[GameEvent]) -> Option<bool> {
    events
        .iter()
        .rev()
        .find_map(|event| match event.name.as_str() {
            "OnPauseLevel" => Some(true),
            "OnUnpauseLevel" => Some(false),
            _ => None,
        })
}

/// Each recording has its own comparison clock. Pause events take effect
/// before the current input's duration, including on the resume frame.
#[derive(Default)]
pub(super) struct ActiveClock {
    elapsed_ms: f64,
    paused: bool,
}

impl ActiveClock {
    /// Return a timestamp only when this input contributes a new reference sample.
    pub(super) fn advance(&mut self, delta_ms: f32, events: &[GameEvent]) -> Option<f64> {
        if let Some(paused) = pause_change(events) {
            self.paused = paused;
        }
        if self.paused {
            return None;
        }
        self.elapsed_ms += f64::from(delta_ms);
        Some(self.elapsed_ms)
    }
}

struct SpeedSample {
    active_ms: f64,
    speed: f32,
}

pub(super) struct MarkerScanner {
    epoch: u64,
    cancel: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<ScanMessage>>,
    active: bool,
}

impl Default for MarkerScanner {
    fn default() -> Self {
        Self {
            epoch: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            active: false,
        }
    }
}

enum ScanMessage {
    Events {
        epoch: u64,
        cursor: usize,
        events: Vec<GameEvent>,
    },
    Progress {
        epoch: u64,
        scanned_to: usize,
        speed_start: usize,
        speeds: Vec<SpeedSample>,
    },
    Done {
        epoch: u64,
        scanned_to: usize,
        speed_start: usize,
        speeds: Vec<SpeedSample>,
    },
}

impl MarkerScanner {
    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    pub(super) fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch = self.epoch.wrapping_add(1);
        self.rx = None;
        self.active = false;
    }

    pub(super) fn start(
        &mut self,
        pack: ResourcePack,
        config: SimulationConfig,
        runtime: GameplayRuntime,
        level: u8,
        movie: Recording,
    ) {
        self.cancel();
        let epoch = self.epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.active = true;

        std::thread::Builder::new()
            .name("tas-timeline-scan".into())
            .spawn(move || {
                let config = if runtime == GameplayRuntime::Rules {
                    config.with_headless_search()
                } else {
                    config
                };
                let count = movie.frames().len();
                let mut player = Player::new(pack, config).with_gameplay_runtime(runtime);
                player.level = level;
                player.movie = Some(movie);
                if player.seek(count).is_err() {
                    let _ = tx.send(ScanMessage::Done {
                        epoch,
                        scanned_to: 0,
                        speed_start: 0,
                        speeds: Vec::new(),
                    });
                    return;
                }
                let mut startup = startup_inputs();
                let mut clock = ActiveClock::default();
                let mut last_reported = 0usize;
                let mut batch_start = 1usize;
                let mut batch_speeds = Vec::with_capacity(512);
                while player.needs_update() && !cancel.load(Ordering::Relaxed) {
                    player.advance(
                        0.,
                        Duration::from_millis(8),
                        || startup.next().map(|input| input.delta),
                        Some(|step: Step<'_>| {
                            if let Some(cursor) = step.completed_input
                                && let Some(o) = step.simulation.observation()
                            {
                                clock.advance(step.delta_ms, &o.events);
                                let speed = o.ball.as_ref().map_or(0.0, |b| {
                                    let [x, y, z] = b.velocity;
                                    (x * x + y * y + z * z).sqrt()
                                });
                                if batch_speeds.is_empty() {
                                    batch_start = cursor;
                                }
                                let expected = batch_start + batch_speeds.len();
                                if cursor == expected {
                                    batch_speeds.push(SpeedSample {
                                        active_ms: clock.elapsed_ms,
                                        speed,
                                    });
                                }
                                if !o.events.is_empty() {
                                    let relevant: Vec<GameEvent> = o
                                        .events
                                        .iter()
                                        .filter(|e| {
                                            matches!(
                                                e.name.as_str(),
                                                "OnPostCheckpointReached"
                                                    | "OnPauseLevel"
                                                    | "OnUnpauseLevel"
                                            )
                                        })
                                        .cloned()
                                        .collect();
                                    if !relevant.is_empty() {
                                        let _ = tx.send(ScanMessage::Events {
                                            epoch,
                                            cursor,
                                            events: relevant,
                                        });
                                    }
                                }
                            }
                        }),
                    );
                    if player.cursor > last_reported {
                        last_reported = player.cursor;
                        let speeds = std::mem::take(&mut batch_speeds);
                        if tx
                            .send(ScanMessage::Progress {
                                epoch,
                                scanned_to: last_reported,
                                speed_start: batch_start,
                                speeds,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(ScanMessage::Done {
                        epoch,
                        scanned_to: player.cursor,
                        speed_start: batch_start,
                        speeds: batch_speeds,
                    });
                }
            })
            .ok();
    }

    pub(super) fn poll(&mut self, timeline: &mut Timeline) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };
        let mut updated = false;
        loop {
            match rx.try_recv() {
                Ok(ScanMessage::Events {
                    epoch,
                    cursor,
                    events,
                }) if epoch == self.epoch => {
                    timeline.observe(cursor, &events);
                    updated = true;
                }
                Ok(ScanMessage::Progress {
                    epoch,
                    scanned_to,
                    speed_start,
                    speeds,
                }) if epoch == self.epoch => {
                    timeline.observe(scanned_to, &[]);
                    timeline.record_speeds(speed_start, &speeds);
                    updated = true;
                }
                Ok(ScanMessage::Done {
                    epoch,
                    scanned_to,
                    speed_start,
                    speeds,
                }) if epoch == self.epoch => {
                    timeline.observe(scanned_to, &[]);
                    timeline.record_speeds(speed_start, &speeds);
                    self.active = false;
                    self.rx = None;
                    return true;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.active = false;
                    self.rx = None;
                    break;
                }
            }
        }
        updated
    }
}

impl Drop for MarkerScanner {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    markers: BTreeMap<usize, Marker>,
    scanned_to: usize,
    scrub: Option<usize>,
    frame_text: String,
    cumulative_ms: Vec<f64>,
    /// Like `cumulative_ms`, but frozen during in-game pauses. Only scanned inputs are known.
    active_ms: Vec<f64>,
    /// Ball speed `|v|` indexed by 1-based completed input cursor (`speeds[cursor]`).
    speeds: Vec<f32>,
}

struct Marker {
    checkpoint: bool,
    paused: Option<bool>,
}

impl Timeline {
    pub(super) fn sync_frames(&mut self, frames: &[TasFrame]) {
        self.cumulative_ms.clear();
        self.cumulative_ms.reserve(frames.len() + 1);
        let mut total = 0.0_f64;
        self.cumulative_ms.push(0.0);
        for frame in frames {
            total += f64::from(frame.delta.millis());
            self.cumulative_ms.push(total);
        }
    }

    pub(super) fn reset_markers(&mut self) {
        self.markers.clear();
        self.scanned_to = 0;
        self.scrub = None;
        self.active_ms.clear();
        self.speeds.clear();
    }

    fn record_speeds(&mut self, start_cursor: usize, chunk: &[SpeedSample]) {
        if chunk.is_empty() {
            return;
        }
        let end = start_cursor + chunk.len();
        if self.speeds.len() < end {
            self.active_ms.resize(end, f64::NAN);
            self.speeds.resize(end, f32::NAN);
        }
        for (cursor, sample) in (start_cursor..end).zip(chunk) {
            self.active_ms[cursor] = sample.active_ms;
            self.speeds[cursor] = sample.speed;
        }
    }

    pub(super) fn active_ms_at(&self, cursor: usize) -> Option<f64> {
        if cursor == 0 {
            return Some(0.0);
        }
        self.active_ms
            .get(cursor)
            .copied()
            .filter(|v| v.is_finite())
    }

    pub(super) fn speed_at(&self, cursor: usize) -> Option<f32> {
        self.speeds.get(cursor).copied().filter(|v| v.is_finite())
    }

    pub(super) fn speed_window(
        &self,
        cursor: usize,
        half_window: usize,
    ) -> Option<(&[f32], &[f64], usize)> {
        if self.speeds.len() <= 2 {
            return None;
        }
        let len = self.speeds.len().min(self.cumulative_ms.len());
        if len <= 2 {
            return None;
        }
        let center = cursor.min(len - 1);
        let start = center.saturating_sub(half_window).max(1);
        let end = (center + half_window + 1).min(len);
        if end <= start + 1 {
            return None;
        }
        let slice = &self.speeds[start..end];
        if !slice.iter().any(|v| v.is_finite()) {
            return None;
        }
        Some((
            slice,
            &self.active_ms[start..end],
            center.saturating_sub(start),
        ))
    }

    pub(super) fn time_ms_at(&self, cursor: usize) -> f64 {
        self.cumulative_ms
            .get(cursor)
            .copied()
            .or_else(|| self.cumulative_ms.last().copied())
            .unwrap_or(0.0)
    }

    pub(super) fn total_ms(&self) -> f64 {
        self.cumulative_ms.last().copied().unwrap_or(0.0)
    }

    pub(super) fn observe(&mut self, cursor: usize, events: &[GameEvent]) {
        self.scanned_to = self.scanned_to.max(cursor);
        let marker = Marker {
            checkpoint: events.iter().any(|e| e.name == "OnPostCheckpointReached"),
            paused: pause_change(events),
        };
        if marker.checkpoint || marker.paused.is_some() {
            self.markers.insert(cursor, marker);
        }
    }

    pub(super) fn invalidate_after(&mut self, cursor: usize) {
        self.markers.split_off(&(cursor + 1));
        self.scanned_to = self.scanned_to.min(cursor);
        self.active_ms.truncate(cursor + 1);
        self.speeds.truncate(cursor + 1);
    }

    pub(super) fn prev_checkpoint(&self, cursor: usize) -> Option<usize> {
        self.markers
            .range(..cursor)
            .rev()
            .find_map(|(&frame, marker)| marker.checkpoint.then_some(frame))
    }

    pub(super) fn next_checkpoint(&self, cursor: usize) -> Option<usize> {
        self.markers
            .range(cursor.saturating_add(1)..)
            .find_map(|(&frame, marker)| marker.checkpoint.then_some(frame))
    }

    fn is_paused_at(&self, cursor: usize) -> bool {
        if cursor > self.scanned_to {
            return false;
        }
        let mut paused = false;
        for (&frame, marker) in self.markers.range(..=cursor) {
            if frame > cursor {
                break;
            }
            if let Some(state) = marker.paused {
                paused = state;
            }
        }
        paused
    }

    pub(super) fn displayed_frame(&self, cursor: usize) -> usize {
        self.scrub.unwrap_or(cursor)
    }

    pub(super) fn frame_field(
        &mut self,
        ui: &mut egui::Ui,
        cursor: usize,
        count: usize,
    ) -> Option<usize> {
        let id = ui.make_persistent_id("input-frame");
        let has_focus = ui.memory(|memory| memory.has_focus(id));
        if !has_focus {
            self.frame_text = self.displayed_frame(cursor).to_string();
        }
        ui.label(egui::RichText::new("Frame").color(widgets::MUTED));
        let response = ui.add_enabled(
            count != 0,
            egui::TextEdit::singleline(&mut self.frame_text)
                .id(id)
                .font(egui::TextStyle::Monospace)
                .desired_width(64.)
                .char_limit(10),
        );
        if count != 0 {
            ui.label(
                egui::RichText::new(format!("/ {count}"))
                    .monospace()
                    .color(widgets::MUTED),
            );
        }
        if response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.frame_text = self.displayed_frame(cursor).to_string();
            response.surrender_focus();
            return None;
        }
        let commit = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        response.on_hover_text(
            "Type a frame number and press Enter to seek (Esc to cancel). 0 is before the first input.",
        );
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
        if self.cumulative_ms.len() != count + 1 {
            self.sync_frames(frames);
        }
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 42.),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        let rect = rect.shrink2(egui::vec2(6.0_f32.min(rect.width() * 0.25), 0.));
        let x = |frame: usize| egui::lerp(rect.x_range(), frame as f32 / count as f32);
        let frame_at = |point: egui::Pos2| {
            egui::remap_clamp(point.x, rect.x_range(), 0.0..=count as f32).round() as usize
        };
        let pointer_frame = response.interact_pointer_pos().map(frame_at);
        let hover_frame = response.hover_pos().map(frame_at);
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
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

        let plot = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 16.),
            rect.right_bottom(),
        );
        let painter = ui.painter().with_clip_rect(plot);
        // Unscanned background vs scanned region so users know where markers have been discovered.
        painter.rect_filled(plot, 3., egui::Color32::from_rgb(19, 25, 35));
        let scanned_x = x(self.scanned_to.min(count));
        if scanned_x > plot.left() {
            let scanned_rect = egui::Rect::from_min_max(
                plot.min,
                egui::pos2(scanned_x.min(plot.right()), plot.bottom()),
            );
            painter.rect_filled(scanned_rect, 2., egui::Color32::from_rgb(27, 36, 49));
        }

        let mut paused_at = None;
        for (&marker_frame, marker) in &self.markers {
            match marker.paused {
                Some(true) => {
                    paused_at.get_or_insert(marker_frame);
                }
                Some(false) => {
                    if let Some(start) = paused_at.take() {
                        paint_pause(&painter, plot, x(start), x(marker_frame));
                    }
                }
                None => {}
            }
        }
        if let Some(start) = paused_at {
            paint_pause(&painter, plot, x(start), x(self.scanned_to.min(count)));
        }

        // Aggregate all frames within each horizontal bin so short taps remain visible.
        let bins = (plot.width().max(1.) as usize).min(count);
        let bin_width = (plot.width() / bins as f32).max(1.5);
        for i in 0..bins {
            let start = i * count / bins;
            let end = ((i + 1) * count / bins).max(start + 1).min(count);
            let max_keys = frames[start..end]
                .iter()
                .map(|f| f.keys.0.count_ones())
                .max()
                .unwrap_or(0);
            if max_keys != 0 {
                let left = egui::lerp(plot.x_range(), i as f32 / bins as f32);
                let height = (4. + max_keys as f32 * 3.5).min(plot.height() - 1.);
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(left, plot.bottom() - height),
                        egui::vec2(bin_width.min(2.5), height),
                    ),
                    0.,
                    INPUT_BAR,
                );
            }
        }

        let y = rect.top() + 7.;
        for (&marker_frame, marker) in &self.markers {
            let marker_x = x(marker_frame.min(count));
            if marker.checkpoint {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., CHECKPOINT));
                ui.painter()
                    .circle_filled(egui::pos2(marker_x, y), 2.5, CHECKPOINT);
            }
            if marker.paused == Some(true) {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., PAUSED));
            }
        }

        if let Some(hover) = hover_frame {
            let hover_x = x(hover);
            painter.vline(
                hover_x,
                plot.y_range(),
                egui::Stroke::new(1., egui::Color32::from_rgba_unmultiplied(255, 255, 255, 90)),
            );
        }

        ui.painter().hline(
            rect.x_range(),
            y,
            egui::Stroke::new(3., egui::Color32::from_rgb(52, 66, 82)),
        );
        let playhead_x = x(frame);
        if playhead_x > rect.left() {
            ui.painter().hline(
                rect.left()..=playhead_x,
                y,
                egui::Stroke::new(2., widgets::ACCENT.gamma_multiply(0.75)),
            );
        }
        ui.painter()
            .circle_filled(egui::pos2(playhead_x, y), 5., egui::Color32::WHITE);
        painter.vline(
            playhead_x,
            plot.y_range(),
            egui::Stroke::new(1.2, egui::Color32::WHITE),
        );

        if let Some(inspect_frame) = self.scrub.or(hover_frame) {
            let time_label = format_time_ms(self.time_ms_at(inspect_frame));
            let frame_sample = inspect_frame
                .checked_sub(1)
                .and_then(|idx| frames.get(idx))
                .or_else(|| frames.first());
            let (keys_label, dt_label) = match frame_sample {
                Some(sample) => {
                    let ms = sample.delta.millis();
                    let hz = if ms > 0. { 1000.0 / ms } else { 0.0 };
                    (
                        widgets::format_buttons(sample.keys),
                        format!("{ms:.2} ms ({hz:.0} Hz)"),
                    )
                }
                None => (widgets::format_buttons(Buttons::default()), "—".into()),
            };
            let has_checkpoint = self
                .markers
                .get(&inspect_frame)
                .is_some_and(|m| m.checkpoint);
            let is_paused = self.is_paused_at(inspect_frame);
            let scrubbing = self.scrub.is_some();
            response.on_hover_ui_at_pointer(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Frame {inspect_frame} / {count}"))
                            .monospace()
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new(time_label)
                            .monospace()
                            .color(widgets::ACCENT),
                    );
                });
                ui.label(
                    egui::RichText::new(format!("Keys: {keys_label}   ·   {dt_label}"))
                        .small()
                        .color(widgets::MUTED),
                );
                if has_checkpoint {
                    ui.colored_label(CHECKPOINT, "★ Checkpoint reached");
                }
                if is_paused {
                    ui.colored_label(PAUSED, "⏸ Game paused");
                }
                if scrubbing {
                    ui.label(
                        egui::RichText::new("Release to seek")
                            .small()
                            .color(widgets::AMBER),
                    );
                } else if inspect_frame > self.scanned_to {
                    ui.label(
                        egui::RichText::new("Scanning timeline markers…")
                            .small()
                            .weak(),
                    );
                }
            });
        }
        seek
    }
}

pub(super) fn format_time_ms(ms: f64) -> String {
    let total_ms = ms.max(0.).round() as u64;
    let millis = total_ms % 1000;
    let total_secs = total_ms / 1000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}.{millis:03}")
    } else {
        format!("{mins:02}:{secs:02}.{millis:03}")
    }
}

fn paint_pause(painter: &egui::Painter, plot: egui::Rect, start: f32, end: f32) {
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(start, plot.top()),
            egui::pos2(end, plot.bottom()),
        ),
        0.,
        PAUSED.gamma_multiply(0.32),
    );
}

fn legend_item_rtl(ui: &mut egui::Ui, color: egui::Color32, label: &str) {
    ui.label(egui::RichText::new(label).small().color(widgets::MUTED));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8., 8.), egui::Sense::hover());
    ui.painter().rect_filled(rect, 2., color);
}

pub(super) fn legend(ui: &mut egui::Ui) {
    // Emitted into a right-to-left row: label first, swatch second, so visual order is
    // `[swatch] Input   [swatch] Checkpoint   [swatch] Game paused`.
    ui.spacing_mut().item_spacing.x = 5.;
    legend_item_rtl(ui, PAUSED, "Game paused");
    ui.add_space(6.);
    legend_item_rtl(ui, CHECKPOINT, "Checkpoint");
    ui.add_space(6.);
    legend_item_rtl(ui, INPUT_BAR, "Input");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::physics::DeltaTime;

    #[test]
    fn comparison_and_speed_trace_ignore_paused_inputs_but_keep_movie_time() {
        let inputs = [
            (4., None),
            (25., Some("OnPauseLevel")),
            (7.5, None),
            (6., Some("OnUnpauseLevel")),
            (2., None),
        ];
        let frames = inputs.map(|(ms, _)| TasFrame {
            delta: DeltaTime::from_millis(ms).unwrap(),
            keys: Buttons::default(),
        });
        let mut timeline = Timeline::default();
        timeline.sync_frames(&frames);
        let mut clock = ActiveClock::default();
        let samples = inputs.map(|(ms, event)| {
            let event = event.map(|name| GameEvent {
                name: name.into(),
                data: String::new(),
            });
            clock.advance(ms, event.as_slice());
            SpeedSample {
                active_ms: clock.elapsed_ms,
                speed: 1.,
            }
        });
        timeline.record_speeds(1, &samples);
        assert_eq!(timeline.active_ms_at(0), Some(0.));
        assert_eq!(timeline.time_ms_at(4), 42.5);
        assert_eq!(timeline.active_ms_at(4), Some(10.));
        assert_eq!(timeline.active_ms_at(2), Some(4.));
        let (_, times, _) = timeline.speed_window(3, 120).unwrap();
        assert_eq!(times, [4., 4., 4., 10., 12.]);

        timeline.invalidate_after(2);
        assert_eq!(timeline.active_ms_at(2), Some(4.));
        assert_eq!(timeline.active_ms_at(3), None);
        timeline.record_speeds(
            3,
            &[SpeedSample {
                active_ms: 11.5,
                speed: 1.,
            }],
        );
        assert_eq!(timeline.active_ms_at(3), Some(11.5));
        timeline.reset_markers();
        assert_eq!(timeline.active_ms_at(2), None);
    }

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

    #[test]
    fn checkpoint_navigation_and_cumulative_timestamps_track_recording() {
        let mut timeline = Timeline::default();
        let frames = vec![
            TasFrame {
                delta: DeltaTime::from_millis(10.).unwrap(),
                keys: Buttons::default(),
            },
            TasFrame {
                delta: DeltaTime::from_millis(25.).unwrap(),
                keys: Buttons::default(),
            },
            TasFrame {
                delta: DeltaTime::from_millis(15.).unwrap(),
                keys: Buttons::default(),
            },
        ];
        timeline.sync_frames(&frames);
        assert_eq!(timeline.time_ms_at(0), 0.0);
        assert_eq!(timeline.time_ms_at(1), 10.0);
        assert_eq!(timeline.time_ms_at(2), 35.0);
        assert_eq!(timeline.total_ms(), 50.0);
        assert_eq!(format_time_ms(79_167.0), "01:19.167");

        for cursor in [2, 8] {
            timeline.observe(
                cursor,
                &[GameEvent {
                    name: "OnPostCheckpointReached".into(),
                    data: String::new(),
                }],
            );
        }
        assert_eq!(timeline.next_checkpoint(0), Some(2));
        assert_eq!(timeline.next_checkpoint(2), Some(8));
        assert_eq!(timeline.next_checkpoint(8), None);
        assert_eq!(timeline.prev_checkpoint(8), Some(2));
        assert_eq!(timeline.prev_checkpoint(2), None);
    }
}
