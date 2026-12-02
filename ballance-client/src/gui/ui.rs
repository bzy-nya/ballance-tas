use super::*;
use egui::emath::GuiRounding;

pub(super) fn install<R: ReplaySource>(app: &mut App) {
    app.add_systems(
        PreUpdate,
        suppress_unchanged_modifiers
            .after(bevy_egui::EguiInputSet::WriteEguiEvents)
            .before(bevy_egui::EguiPreUpdateSet::BeginPass),
    )
    .add_systems(EguiPrimaryContextPass, draw::<R>);
}

fn suppress_unchanged_modifiers(
    mut contexts: Query<(&mut bevy_egui::EguiInput, &mut bevy_egui::EguiContext)>,
) {
    for (mut input, mut context) in &mut contexts {
        let mut current = context.get_mut().input(|i| i.modifiers);
        // bevy_egui 0.42 appends ModifiersChanged every frame. egui 0.36
        // requests another frame for any input event, even an unchanged one.
        // Keep real transitions (including multiple transitions in one frame).
        input.events.retain(|event| {
            if let egui::Event::ModifiersChanged(next) = event {
                let changed = *next != current;
                current = *next;
                changed
            } else {
                true
            }
        });
    }
}

#[derive(Default)]
pub(super) struct UiDrawCache {
    style_initialized: bool,
    overlay_textures: std::collections::HashMap<AssetId<Image>, egui::TextureId>,
    overlay_labels: std::collections::HashMap<
        OverlayLabelKey,
        Option<(std::sync::Arc<egui::Galley>, egui::Pos2)>,
    >,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct OverlayLabelKey {
    text: String,
    size_bits: u32,
    bounds_bits: [u32; 4],
    color: [u8; 4],
    alignment: u32,
    wrap: bool,
    ppp_bits: u32,
}

pub(super) fn draw<R: ReplaySource>(
    trace: Option<Res<super::trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut contexts: EguiContexts,
    adapter: Option<Res<RenderAdapterInfo>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut frontend: Option<NonSendMut<AppFrontend<R>>>,
    mut cache: Local<UiDrawCache>,
) -> bevy::prelude::Result {
    let _span = trace.as_deref().and_then(|t| t.span("ui"));
    if g.target_id.is_none()
        && let Some(target) = &g.target
    {
        g.target_id =
            Some(contexts.add_image(bevy_egui::EguiTextureHandle::Strong(target.clone())));
    }
    let ctx = contexts.ctx_mut()?.clone();
    if !cache.style_initialized {
        ctx.set_visuals(egui::Visuals::dark());
        let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
        style.visuals.panel_fill = egui::Color32::from_rgb(17, 23, 32);
        style.visuals.window_fill = egui::Color32::from_rgb(20, 27, 38);
        style.visuals.extreme_bg_color = egui::Color32::from_rgb(12, 17, 24);
        style.visuals.faint_bg_color = egui::Color32::from_rgb(24, 32, 44);
        style.visuals.selection.bg_fill = egui::Color32::from_rgb(24, 96, 96);
        style.visuals.selection.stroke =
            egui::Stroke::new(1., egui::Color32::from_rgb(129, 229, 205));
        style.visuals.widgets.noninteractive.bg_stroke =
            egui::Stroke::new(1., egui::Color32::from_rgb(36, 47, 61));
        style.visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(29, 39, 52);
        style.visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(29, 39, 52);
        style.visuals.widgets.inactive.bg_stroke =
            egui::Stroke::new(1., egui::Color32::from_rgb(48, 62, 79));
        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(40, 54, 72);
        style.visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(40, 54, 72);
        style.visuals.widgets.hovered.bg_stroke =
            egui::Stroke::new(1., egui::Color32::from_rgb(90, 126, 146));
        style.visuals.widgets.active.bg_fill = egui::Color32::from_rgb(30, 82, 86);
        style.visuals.widgets.active.bg_stroke =
            egui::Stroke::new(1., egui::Color32::from_rgb(129, 229, 205));
        style.spacing.item_spacing = egui::vec2(8., 7.);
        style.spacing.button_padding = egui::vec2(8., 4.);
        ctx.set_style_of(egui::Theme::Dark, style);
        cache.style_initialized = true;
    }
    let mut root = egui::Ui::new(
        ctx.clone(),
        "workspace".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(ctx.viewport_rect()),
    );
    if let Some(frontend) = frontend.as_deref_mut() {
        frontend.0.draw(&mut root, &mut g, adapter.as_deref());
    }
    let available = root.available_rect_before_wrap();
    let ui_scale = ctx.pixels_per_point();
    let viewport = if g.fit_guest_viewport {
        let [width, height] = g.guest_size;
        let scale = (available.width() / width).min(available.height() / height);
        egui::Rect::from_center_size(
            available.center(),
            egui::vec2(width * scale, height * scale),
        )
        .round_to_pixels(ui_scale)
    } else {
        available
    };
    if g.viewport != viewport || g.ui_scale != ui_scale {
        // The render target and camera consume this layout on the next Update.
        ctx.request_repaint();
    }
    g.set_viewport(viewport, ui_scale);
    if g.fit_guest_viewport && g.target.is_some() {
        root.painter()
            .rect_filled(available, 0., egui::Color32::BLACK);
    }
    if let Some(id) = g.target_id {
        root.painter().image(
            id,
            g.viewport,
            egui::Rect::from_min_max(egui::pos2(0., 0.), egui::pos2(1., 1.)),
            egui::Color32::WHITE,
        );
        if !g.fit_guest_viewport {
            let painter = root.painter().with_clip_rect(g.viewport);
            let label = g.frame_rates.label();
            let galley = painter.layout_no_wrap(
                label,
                egui::FontId::monospace(13.),
                egui::Color32::from_rgb(225, 234, 242),
            );
            let origin = g.viewport.min + egui::vec2(10., 10.);
            let pill = egui::Rect::from_min_size(origin, galley.size() + egui::vec2(14., 8.));
            painter.rect(
                pill,
                5.,
                egui::Color32::from_rgba_unmultiplied(13, 18, 26, 185),
                egui::Stroke::new(1., egui::Color32::from_rgba_unmultiplied(70, 90, 112, 130)),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                origin + egui::vec2(7., 4.),
                galley,
                egui::Color32::from_rgb(225, 234, 242),
            );
        }
    }
    if viewport.is_positive()
        && let Some(frontend) = frontend.as_deref_mut()
    {
        if let Some(images) = images.as_deref_mut() {
            let overlays = frontend.0.overlays(&mut g, images);
            paint_overlays(
                &root,
                viewport,
                g.guest_size,
                overlays,
                &mut contexts,
                &mut cache,
            );
        }
        frontend.0.draw_viewport(&mut root, &mut g);
    }
    g.keyboard_captured = ctx.egui_wants_keyboard_input();
    g.pointer_captured = ctx.egui_wants_pointer_input();
    g.pointer_dragging_ui = ctx.egui_is_using_pointer();
    Ok(())
}

fn paint_overlays(
    root: &egui::Ui,
    viewport: egui::Rect,
    [width, height]: [f32; 2],
    overlays: Vec<crate::render::overlay::Overlay>,
    contexts: &mut EguiContexts,
    cache: &mut UiDrawCache,
) {
    let painter = root.painter().with_clip_rect(viewport);
    let scale = egui::vec2(viewport.width() / width, viewport.height() / height);
    let color = |[r, g, b, a]: [f32; 4]| egui::Rgba::from_rgba_unmultiplied(r, g, b, a).into();
    let screen_point = |x, y| viewport.min + egui::vec2(x * scale.x, y * scale.y);
    for overlay in overlays {
        let texture = overlay.image.as_ref().map(|h| {
            let asset_id = h.id();
            *cache
                .overlay_textures
                .entry(asset_id)
                .or_insert_with(|| contexts.add_image(bevy_egui::EguiTextureHandle::Weak(asset_id)))
        });
        let [x0, y0, x1, y1] = overlay.bounds;
        let rect = egui::Rect::from_min_max(screen_point(x0, y0), screen_point(x1, y1));
        if let Some(texture) = texture {
            let [u0, v0, u1, v1] = overlay.uv;
            let uv = egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1));
            painter.image(texture, rect, uv, color(overlay.color));
        } else if overlay.color[3] > 0. {
            painter.rect_filled(rect, 0., color(overlay.color));
        }
        if let Some(label) = overlay.text {
            draw_overlay_label(&painter, rect.intersect(viewport), label, scale.y, cache);
        }
    }
}

fn draw_overlay_label(
    painter: &egui::Painter,
    rect: egui::Rect,
    label: crate::render::overlay::Label,
    scale: f32,
    cache: &mut UiDrawCache,
) {
    if !rect.is_positive() {
        return;
    }
    let [r, g, b, a] = label.color;
    let color: egui::Color32 = egui::Rgba::from_rgba_unmultiplied(r, g, b, a).into();
    let key = OverlayLabelKey {
        text: label.text.clone(),
        size_bits: (label.size * scale).to_bits(),
        bounds_bits: [
            rect.min.x.to_bits(),
            rect.min.y.to_bits(),
            rect.max.x.to_bits(),
            rect.max.y.to_bits(),
        ],
        color: color.to_array(),
        alignment: label.alignment,
        wrap: label.wrap,
        ppp_bits: painter.ctx().pixels_per_point().to_bits(),
    };
    if cache.overlay_labels.len() > 128 {
        cache.overlay_labels.clear();
    }
    let fitted = cache
        .overlay_labels
        .entry(key)
        .or_insert_with(|| fit_overlay_label(painter, rect, &label, scale, color));
    if let Some((text, position)) = fitted {
        painter
            .with_clip_rect(rect)
            .galley(*position, text.clone(), color);
    }
}

pub fn fit_overlay_label(
    painter: &egui::Painter,
    bounds: egui::Rect,
    label: &crate::render::overlay::Label,
    scale: f32,
    color: egui::Color32,
) -> Option<(std::sync::Arc<egui::Galley>, egui::Pos2)> {
    let alignment = |flags: u32| match flags & 3 {
        1 => egui::Align::Min,
        2 => egui::Align::Max,
        _ => egui::Align::Center,
    };
    let horizontal = alignment(label.alignment);
    let vertical = alignment(label.alignment >> 2);
    let mut size = label.size * scale;
    let pixels_per_point = painter.ctx().pixels_per_point();
    // Leave room for egui's pixel snapping at the edges of the authored rect.
    let bounds = bounds.shrink(0.5 / pixels_per_point);
    if !bounds.is_positive() {
        return None;
    }
    let wrap_width = if label.wrap {
        bounds.width()
    } else {
        f32::INFINITY
    };
    for _ in 0..6 {
        let mut job = egui::text::LayoutJob::simple(
            label.text.clone(),
            egui::FontId::proportional(size),
            color,
            wrap_width,
        );
        job.halign = horizontal;
        let text = painter.layout_job(job);
        let ink = text.mesh_bounds;
        if !ink.is_finite() || !ink.is_positive() {
            return None;
        }
        // Use actual glyph extents to center short CJK labels. Multiline
        // boxes also need the logical extent to retain authored blank lines.
        let used = if text.rows.len() == 1 {
            ink
        } else {
            text.rect.union(ink)
        };
        if used.width() <= bounds.width() && used.height() <= bounds.height() {
            let alignment = egui::vec2(horizontal.to_factor(), vertical.to_factor());
            let position =
                bounds.min + (bounds.size() - used.size()) * alignment - used.min.to_vec2();
            return Some((text, position.round_to_pixels(pixels_per_point)));
        }
        let ratio = (bounds.height() / used.height()).min(bounds.width() / used.width());
        size *= ratio.min(0.98) * 0.97;
        if size * pixels_per_point < 1. {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_filter_preserves_key_transitions_and_other_input() {
        let plain = egui::Modifiers::default();
        let shift = egui::Modifiers {
            shift: true,
            ..plain
        };
        let mut app = App::new();
        app.add_systems(Update, suppress_unchanged_modifiers);
        let entity = app
            .world_mut()
            .spawn((
                bevy_egui::EguiContext::default(),
                bevy_egui::EguiInput(egui::RawInput {
                    events: vec![
                        egui::Event::ModifiersChanged(plain),
                        egui::Event::ModifiersChanged(shift),
                        egui::Event::ModifiersChanged(shift),
                        egui::Event::Text("x".into()),
                        egui::Event::ModifiersChanged(plain),
                        egui::Event::ModifiersChanged(plain),
                    ],
                    ..default()
                }),
            ))
            .id();
        app.update();
        assert_eq!(
            app.world()
                .get::<bevy_egui::EguiInput>(entity)
                .unwrap()
                .events,
            vec![
                egui::Event::ModifiersChanged(shift),
                egui::Event::Text("x".into()),
                egui::Event::ModifiersChanged(plain),
            ]
        );
    }
}
