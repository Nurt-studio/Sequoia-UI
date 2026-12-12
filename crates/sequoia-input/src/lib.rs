#![forbid(unsafe_code)]

use bitflags::bitflags;

use sequoia_core::{Point, Vec2};

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct Modifiers: u8 {
        const NONE = 0;

        const SHIFT = 1 << 0;

        const CONTROL = 1 << 1;

        const ALT = 1 << 2;

        const SUPER = 1 << 3;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key(u32);

impl Key {
    pub const NONE: Self = Self(0);

    pub const TAB: Self = Self(1);

    pub const ENTER: Self = Self(2);

    pub const ESCAPE: Self = Self(3);

    pub const SPACE: Self = Self(4);

    pub const BACKSPACE: Self = Self(5);

    pub const DELETE: Self = Self(6);

    pub const ARROW_UP: Self = Self(7);

    pub const ARROW_DOWN: Self = Self(8);

    pub const ARROW_LEFT: Self = Self(9);

    pub const ARROW_RIGHT: Self = Self(10);

    pub const HOME: Self = Self(11);

    pub const END: Self = Self(12);

    pub const INSERT: Self = Self(13);

    pub const PAGE_UP: Self = Self(14);

    pub const PAGE_DOWN: Self = Self(15);

    pub const F1: Self = Self(20);

    pub const F2: Self = Self(21);

    pub const F3: Self = Self(22);

    pub const F4: Self = Self(23);

    pub const F5: Self = Self(24);

    pub const F6: Self = Self(25);

    pub const F7: Self = Self(26);

    pub const F8: Self = Self(27);

    pub const F9: Self = Self(28);

    pub const F10: Self = Self(29);

    pub const F11: Self = Self(30);

    pub const F12: Self = Self(31);

    pub const NUMPAD_0: Self = Self(32);

    pub const NUMPAD_1: Self = Self(33);

    pub const NUMPAD_2: Self = Self(34);

    pub const NUMPAD_3: Self = Self(35);

    pub const NUMPAD_4: Self = Self(36);

    pub const NUMPAD_5: Self = Self(37);

    pub const NUMPAD_6: Self = Self(38);

    pub const NUMPAD_7: Self = Self(39);

    pub const NUMPAD_8: Self = Self(40);

    pub const NUMPAD_9: Self = Self(41);

    pub const NUMPAD_ENTER: Self = Self(42);

    pub const NUMPAD_ADD: Self = Self(43);

    pub const NUMPAD_SUBTRACT: Self = Self(44);

    pub const NUMPAD_MULTIPLY: Self = Self(45);

    pub const NUMPAD_DIVIDE: Self = Self(46);

    pub const NUMPAD_DECIMAL: Self = Self(47);

    const CHAR_BASE: u32 = 0x1000;

    pub fn from_char(c: char) -> Self {
        Self(Self::CHAR_BASE + c as u32)
    }

    /// The character this key types, when it types one.
    ///
    /// Numpad keys report the character engraved on them (digits for
    /// `NUMPAD_0`–`NUMPAD_9`, `.`, `+`, `-`, `*` and `/`), so text widgets keep
    /// accepting numpad input while games can still tell the numpad apart from
    /// the main row.
    pub fn char(self) -> Option<char> {
        if self.0 >= Self::CHAR_BASE {
            return char::from_u32(self.0 - Self::CHAR_BASE);
        }
        if (Self::NUMPAD_0.0..=Self::NUMPAD_9.0).contains(&self.0) {
            return char::from_digit(self.0 - Self::NUMPAD_0.0, 10);
        }
        match self {
            Self::NUMPAD_DECIMAL => Some('.'),
            Self::NUMPAD_ADD => Some('+'),
            Self::NUMPAD_SUBTRACT => Some('-'),
            Self::NUMPAD_MULTIPLY => Some('*'),
            Self::NUMPAD_DIVIDE => Some('/'),
            _ => None,
        }
    }

    pub fn allows_repeat(self) -> bool {
        if self.char().is_some() {
            return true;
        }
        matches!(
            self,
            Self::SPACE
                | Self::BACKSPACE
                | Self::DELETE
                | Self::ARROW_UP
                | Self::ARROW_DOWN
                | Self::ARROW_LEFT
                | Self::ARROW_RIGHT
                | Self::HOME
                | Self::END
                | Self::PAGE_UP
                | Self::PAGE_DOWN
                | Self::INSERT
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PointerButton {
    Left,

    Right,

    Middle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PenTool {
    #[default]
    Mouse,

    Pen,

    Eraser,

    Touch,

    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum PointerEvent {
    Move {
        pos: Point,
        modifiers: Modifiers,
    },
    Down {
        button: PointerButton,
        pos: Point,
        modifiers: Modifiers,
    },
    Up {
        button: PointerButton,
        pos: Point,
        modifiers: Modifiers,
    },
    Cancel,
    Wheel {
        delta: Vec2,
        pos: Point,
        modifiers: Modifiers,
    },

    PenMove {
        pos: Point,
        pressure: f32,
        tilt: Vec2,
        tool: PenTool,
        modifiers: Modifiers,
    },
    PenDown {
        button: PointerButton,
        pos: Point,
        pressure: f32,
        tilt: Vec2,
        tool: PenTool,
        modifiers: Modifiers,
    },
    PenUp {
        button: PointerButton,
        pos: Point,
        pressure: f32,
        modifiers: Modifiers,
    },

    TouchDown {
        id: u64,
        pos: Point,
        force: Option<f32>,
        modifiers: Modifiers,
    },
    TouchMove {
        id: u64,
        pos: Point,
        force: Option<f32>,
        modifiers: Modifiers,
    },
    TouchUp {
        id: u64,
        pos: Point,
        modifiers: Modifiers,
    },

    Pinch {
        delta: f32,
        pos: Point,
        modifiers: Modifiers,
    },

    /// A second (or further) press of `button` within
    /// [`DOUBLE_CLICK_MAX_INTERVAL_MS`] and
    /// [`DOUBLE_CLICK_MAX_DISTANCE`] of the previous press at roughly
    /// the same position. Synthesized by the runtime after the second
    /// [`PointerEvent::Down`] is dispatched; `count` is 2 for a double
    /// click, 3 for a triple click, and so on.
    DoubleClick {
        button: PointerButton,
        pos: Point,
        modifiers: Modifiers,
        count: u32,
    },
}

/// Maximum interval between two presses for them to count as a double
/// click (milliseconds).
pub const DOUBLE_CLICK_MAX_INTERVAL_MS: u64 = 500;

/// Maximum distance between two presses for them to count as a double
/// click (logical pixels).
pub const DOUBLE_CLICK_MAX_DISTANCE: f32 = 5.0;

impl PointerEvent {
    pub fn pos(self) -> Point {
        match self {
            Self::Move { pos, .. }
            | Self::Down { pos, .. }
            | Self::Up { pos, .. }
            | Self::Wheel { pos, .. }
            | Self::PenMove { pos, .. }
            | Self::PenDown { pos, .. }
            | Self::PenUp { pos, .. }
            | Self::TouchDown { pos, .. }
            | Self::TouchMove { pos, .. }
            | Self::TouchUp { pos, .. }
            | Self::DoubleClick { pos, .. }
            | Self::Pinch { pos, .. } => pos,
            Self::Cancel => Point::ZERO,
        }
    }

    pub fn pressure(self) -> f32 {
        match self {
            Self::PenMove { pressure, .. }
            | Self::PenDown { pressure, .. }
            | Self::PenUp { pressure, .. } => pressure.clamp(0.0, 1.0),
            Self::TouchDown { force, .. } | Self::TouchMove { force, .. } => {
                force.unwrap_or(1.0).clamp(0.0, 1.0)
            }
            Self::Cancel => 0.0,
            _ => 1.0,
        }
    }

    pub fn tool(self) -> PenTool {
        match self {
            Self::PenMove { tool, .. } | Self::PenDown { tool, .. } => tool,
            Self::PenUp { .. } => PenTool::Pen,
            Self::TouchDown { .. } | Self::TouchMove { .. } | Self::TouchUp { .. } => {
                PenTool::Touch
            }
            _ => PenTool::Mouse,
        }
    }

    pub fn touch_id(self) -> Option<u64> {
        match self {
            Self::TouchDown { id, .. } | Self::TouchMove { id, .. } | Self::TouchUp { id, .. } => {
                Some(id)
            }
            _ => None,
        }
    }

    pub fn modifiers(self) -> Modifiers {
        match self {
            Self::Move { modifiers, .. }
            | Self::Down { modifiers, .. }
            | Self::Up { modifiers, .. }
            | Self::Wheel { modifiers, .. }
            | Self::PenMove { modifiers, .. }
            | Self::PenDown { modifiers, .. }
            | Self::PenUp { modifiers, .. }
            | Self::TouchDown { modifiers, .. }
            | Self::TouchMove { modifiers, .. }
            | Self::TouchUp { modifiers, .. }
            | Self::DoubleClick { modifiers, .. }
            | Self::Pinch { modifiers, .. } => modifiers,
            Self::Cancel => Modifiers::NONE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyEvent {
    pub key: Key,

    pub modifiers: Modifiers,
}

/// Platform input-method events.
///
/// A composition starts with [`ImeEvent::Preedit`], may update the preedit text
/// several times, and ends with [`ImeEvent::Commit`] (text was accepted) or
/// [`ImeEvent::Disabled`] (composition was cancelled). Hosts that only care
/// about the final text can handle `Commit` alone; text widgets show the
/// preedit while it lasts and write it to the model on commit.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ImeEvent {
    /// The input method is now active for the focused text input.
    Enabled,

    /// Composition in progress. `value` replaces the current selection (or
    /// sits at the caret when nothing is selected) and is not committed yet.
    ///
    /// `cursor` is an optional byte range inside `value`
    /// `(cursor, selection_end)`, in the units winit reports. It lets the
    /// widget place the caret inside the preedit, which CJK input relies on
    /// while the composition is being converted.
    Preedit {
        value: String,

        cursor: Option<(usize, usize)>,
    },

    /// Final text for the current composition. It replaces the selection the
    /// composition started with, so a commit after selecting text swaps the
    /// selection rather than inserting next to it.
    Commit(String),

    /// The input method lost focus or the composition was cancelled.
    Disabled,
}

impl ImeEvent {
    /// Whether this event leaves a composition visible.
    pub fn is_composing(&self) -> bool {
        matches!(self, Self::Preedit { value, .. } if !value.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    Pointer(PointerEvent),

    Key(KeyEvent),

    /// A key came back up.
    ///
    /// Releases are only delivered to views: they carry no text, never move
    /// focus or fire accelerators, and exist so hold-to-act controls (games,
    /// push-to-talk, canvas tools) can tell when a key is no longer held. The
    /// platform also sends one for every key still down when a window loses
    /// focus, because the matching OS key-up goes to another window.
    KeyUp(KeyEvent),

    Ime(ImeEvent),

    FilesHovered {
        paths: Vec<std::path::PathBuf>,
        position: Point,
    },

    FilesDropped {
        paths: Vec<std::path::PathBuf>,
        position: Point,
    },

    FilesCancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DropEffect {
    None,

    #[default]
    Move,

    Copy,

    Link,
}

pub fn effect_for_modifiers(mods: Modifiers) -> DropEffect {
    if mods.contains(Modifiers::CONTROL) {
        DropEffect::Copy
    } else if mods.contains(Modifiers::ALT) {
        DropEffect::Link
    } else {
        DropEffect::Move
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CursorIcon {
    #[default]
    Default,

    Pointer,

    Grab,

    Grabbing,

    Text,

    ColResize,

    RowResize,

    NwseResize,

    NeswResize,

    Crosshair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventPhase {
    Capture,

    Target,

    Bubble,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_char_roundtrip() {
        let k = Key::from_char('a');
        assert_eq!(k.char(), Some('a'));
        assert_ne!(k, Key::from_char('b'));
        assert_eq!(Key::TAB.char(), None);
    }

    #[test]
    fn numpad_keys_type_their_symbol_but_stay_distinct() {
        assert_eq!(Key::NUMPAD_0.char(), Some('0'));
        assert_eq!(Key::NUMPAD_9.char(), Some('9'));
        assert_eq!(Key::NUMPAD_ADD.char(), Some('+'));
        assert_eq!(Key::NUMPAD_DECIMAL.char(), Some('.'));
        assert_eq!(Key::NUMPAD_ENTER.char(), None);
        assert_ne!(Key::NUMPAD_0, Key::from_char('0'));
        assert!(Key::NUMPAD_5.allows_repeat());
        assert!(!Key::NUMPAD_ENTER.allows_repeat());
    }

    #[test]
    fn modifiers_ops() {
        let m = Modifiers::SHIFT | Modifiers::CONTROL;
        assert!(m.contains(Modifiers::SHIFT));
        assert!(!m.contains(Modifiers::ALT));
        assert_eq!(Modifiers::default(), Modifiers::NONE);
    }

    #[test]
    fn drop_effect_for_modifiers() {
        assert_eq!(effect_for_modifiers(Modifiers::NONE), DropEffect::Move);
        assert_eq!(effect_for_modifiers(Modifiers::CONTROL), DropEffect::Copy);
        assert_eq!(effect_for_modifiers(Modifiers::ALT), DropEffect::Link);

        assert_eq!(
            effect_for_modifiers(Modifiers::CONTROL | Modifiers::ALT),
            DropEffect::Copy
        );
    }
}
