//! Sample devices in host coordinates and map the pointer into the guest viewport.
use super::*;
use ballance_core::input::InputState;

pub struct DeviceInput<'a> {
    pub delta: Duration,
    pub keys: &'a ButtonInput<KeyCode>,
    pub state: InputState,
    pub focused: bool,
    pub window_focused: bool,
    pub over_viewport: bool,
    pub left_pressed: bool,
    pub left_held: bool,
}

pub(super) fn sample<'a, R: ReplaySource>(
    g: &Gui<R>,
    delta: Duration,
    keys: &'a ButtonInput<KeyCode>,
    mouse: &ButtonInput<MouseButton>,
    motion: &AccumulatedMouseMotion,
    scroll: &AccumulatedMouseScroll,
    window: Option<&Window>,
) -> DeviceInput<'a> {
    let window_focused = window.is_some_and(|w| w.focused);
    let focused = window_focused && !g.keyboard_captured;
    let cursor = window.and_then(|window| {
        let p = window.cursor_position()? * (window.scale_factor() / g.ui_scale);
        Some(egui::pos2(p.x, p.y))
    });
    let over_viewport = cursor.is_some_and(|p| g.viewport.contains(p));
    let position = cursor.and_then(|p| g.guest_position(p));
    let mut state = InputState::default();
    if focused {
        state.keyboard = keyboard::sample(keys);
        if let Some(position) = position {
            let overlay = g.overlay_viewport();
            state.mouse.absolute_position = Some(position);
            state.mouse.relative_motion = [
                motion.delta.x * g.guest_size[0] / overlay.width().max(1.),
                motion.delta.y * g.guest_size[1] / overlay.height().max(1.),
            ];
            state.mouse.wheel = scroll.delta.y;
            for (index, button) in [MouseButton::Left, MouseButton::Right, MouseButton::Middle]
                .into_iter()
                .enumerate()
            {
                if mouse.pressed(button) {
                    state.mouse.buttons |= 1 << index;
                }
                if mouse.just_released(button) {
                    state.mouse.released_buttons |= 1 << index;
                }
            }
        }
    }
    DeviceInput {
        delta,
        keys,
        state,
        focused,
        window_focused,
        over_viewport,
        left_pressed: mouse.just_pressed(MouseButton::Left),
        left_held: mouse.pressed(MouseButton::Left),
    }
}
