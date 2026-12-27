//! Keyboard shortcuts, the same keys as in the original software.

use egui::{Event, Key, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    ShorterTimebase,
    LongerTimebase,
    RunStop,
    FullScreen,
    LeaveFullScreen,
    TriggerOnOff,
    TriggerEdge,
    SaveImage,
    PreviousScreen,
    NextScreen,
}

/// Shown in the app.
pub const HELP: [(&str, &str); 8] = [
    ("S / End", "shorter Time/DIV"),
    ("A / Home", "longer Time/DIV"),
    ("Enter", "run / stop"),
    ("← / →", "previous / next screen"),
    ("Space", "full screen"),
    ("Ctrl+T", "trigger on / off"),
    ("Ctrl+D", "trigger edge"),
    ("Ctrl+S", "save PNG"),
];

fn action(key: Key, modifiers: Modifiers) -> Option<Action> {
    if modifiers.command_only() {
        return match key {
            Key::T => Some(Action::TriggerOnOff),
            Key::D => Some(Action::TriggerEdge),
            Key::S => Some(Action::SaveImage),
            _ => None,
        };
    }
    if modifiers.any() {
        return None;
    }
    match key {
        Key::S | Key::End => Some(Action::ShorterTimebase),
        Key::A | Key::Home => Some(Action::LongerTimebase),
        Key::Enter => Some(Action::RunStop),
        Key::ArrowLeft => Some(Action::PreviousScreen),
        Key::ArrowRight => Some(Action::NextScreen),
        Key::Space => Some(Action::FullScreen),
        Key::Escape => Some(Action::LeaveFullScreen),
        _ => None,
    }
}

/// Actions for the keys pressed since the last frame. Holding a key counts
/// once, because every timebase step is written to the scope; only the arrows go on.
pub fn pressed(events: &[Event]) -> Vec<Action> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Key { key, pressed: true, repeat, modifiers, .. } => {
                let repeats = |a: &Action| matches!(a, Action::PreviousScreen | Action::NextScreen);
                action(*key, *modifiers).filter(|a| !repeat || repeats(a))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(key: Key, modifiers: Modifiers, pressed: bool, repeat: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat, modifiers }
    }

    #[test]
    fn only_new_key_presses_count() {
        let none = Modifiers::NONE;
        let events = [
            event(Key::S, none, true, false),
            event(Key::S, none, true, true),
            event(Key::S, none, false, false),
            event(Key::Home, none, true, false),
        ];
        assert_eq!(pressed(&events), [Action::ShorterTimebase, Action::LongerTimebase]);
        let arrows = [event(Key::ArrowLeft, none, true, false), event(Key::ArrowLeft, none, true, true)];
        assert_eq!(pressed(&arrows), [Action::PreviousScreen; 2]);
    }

    #[test]
    fn modifiers_matter() {
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        assert_eq!(action(Key::T, ctrl), Some(Action::TriggerOnOff));
        assert_eq!(action(Key::D, ctrl), Some(Action::TriggerEdge));
        assert_eq!(action(Key::T, Modifiers::NONE), None);
        assert_eq!(action(Key::S, ctrl), Some(Action::SaveImage));
        assert_eq!(action(Key::A, ctrl), None);
        assert_eq!(action(Key::Enter, Modifiers::ALT), None);
        assert_eq!(action(Key::Enter, Modifiers::NONE), Some(Action::RunStop));
    }
}
