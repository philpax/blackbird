//! Key bindings: which key does what in each [`KeyContext`], and the help bar
//! entries that describe them.
//!
//! Every context's key map is a list of binding groups plus a [`Fallback`] for
//! keys no group binds. The same tables drive key handling ([`action_for`]) and
//! the keys the help bar shows ([`KeyMap::key_for`]), so the help bar always
//! shows the key that performs an entry's action.

use blackbird_client_shared::Direction;
use blackbird_core as bc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use smol_str::{SmolStr, ToSmolStr};

/// An entry in the help bar, either a single action or a merged pair.
///
/// A pair's description is given explicitly so that shared suffixes and
/// prefixes can be factored out (e.g. "next/prev group" instead of "next
/// group/prev group"); without one, it takes the first action's description.
///
/// `Custom` overrides the description for a single action; it is used when
/// the same key means something different in a substate (e.g. Enter confirms
/// an edit in the settings panel rather than playing a track).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpEntry {
    Single(Action),
    Pair(Action, Action, Option<&'static str>),
    Custom(Action, &'static str),
}

/// The editing substate of the settings panel. The help bar shows different
/// bindings depending on what is being edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsEditMode {
    /// Not editing any row; the panel-level bindings apply.
    Navigating,
    /// Typing into a text or number field.
    TextEdit,
    /// Adjusting the HSV components of a color field.
    HsvEdit,
    /// Rearranging/adding/removing entries in the sidebar component list.
    /// `armed` is true when an item is selected for manipulation.
    ComponentList { armed: bool },
}

/// Centrally defined key actions for the TUI.
///
/// Keys are mapped to actions per [`KeyContext`] by [`action_for`]; the help
/// bar dispatches the same actions when an entry is clicked, so a key and its
/// help-bar entry always do the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    PlayPause,
    Stop,
    Next,
    Previous,
    NextGroup,
    PreviousGroup,
    CyclePlaybackMode(Direction),
    ToggleSortOrder(Direction),
    Search,
    FocusSidebar,
    ToggleSidebar,
    Logs,
    Queue,
    VolumeMode,
    VolumeUp,
    VolumeDown,
    Star,
    SeekForward,
    SeekBackward,
    GotoPlaying,
    MoveUp,
    MoveDown,
    PageUp,
    PageDown,
    GotoTop,
    GotoBottom,
    Select,
    GotoSelected,
    Back,
    ClearLine,
    Char(char),
    DeleteChar,
    Settings,
    MoveLeft,
    MoveRight,
    ResetField,
    ResetSection,
    AddComponent,
}

/// Where a key press is interpreted: a modal layer if one is open, otherwise
/// the focused panel. Each context has its own key map (see [`key_map`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyContext {
    Library,
    Search,
    Sidebar,
    Logs,
    Queue,
    Settings(SettingsEditMode),
    Volume,
    PlaybackModeDropdown,
    AlbumArtOverlay,
    QuitConfirm,
}

/// A key a binding responds to: a key code and the modifiers it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Key {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Key {
    const fn new(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    const fn char(c: char) -> Self {
        Self::new(KeyCode::Char(c))
    }

    const fn with(self, modifiers: KeyModifiers) -> Self {
        Self { modifiers, ..self }
    }

    /// The modifiers a press must hold. Shift is not one of them for a
    /// character, whose case already says whether Shift is held.
    fn required_modifiers(&self) -> KeyModifiers {
        match self.code {
            KeyCode::Char(_) => self.modifiers.difference(KeyModifiers::SHIFT),
            _ => self.modifiers,
        }
    }

    /// Whether `event` presses this key.
    ///
    /// The event must hold at least this key's modifiers; any others it holds
    /// are ignored, so Ctrl+q quits as `q` does. A binding that needs a
    /// modifier is therefore listed before the plain binding of the same code
    /// (Shift+Enter before Enter), as the first match wins.
    pub(crate) fn matches(&self, event: &KeyEvent) -> bool {
        self.code == event.code && event.modifiers.contains(self.required_modifiers())
    }

    /// The key as the help bar shows it, e.g. `q`, `enter`, or `shift+enter`.
    pub(crate) fn label(&self) -> SmolStr {
        let modifiers = self.required_modifiers();
        let mut label = String::new();
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "ctrl"),
            (KeyModifiers::ALT, "alt"),
            (KeyModifiers::SHIFT, "shift"),
        ] {
            if modifiers.contains(modifier) {
                label.push_str(name);
                label.push('+');
            }
        }
        label.push_str(&code_label(self.code));
        label.into()
    }
}

fn code_label(code: KeyCode) -> SmolStr {
    match code {
        // Printable non-whitespace characters are already in the correct case.
        KeyCode::Char(c) if !c.is_whitespace() => SmolStr::new(c.to_string()),
        // Everything else (Space, Enter, Esc, PageUp, etc.) uses title case
        // in crossterm's Display impl; lowercase it for the help bar.
        other => other.to_smolstr().to_lowercase().into(),
    }
}

// ── Keys ─────────────────────────────────────────────────────────

const KEY_QUIT: Key = Key::char('q');
const KEY_PLAY_PAUSE: Key = Key::char(' ');
const KEY_STOP: Key = Key::char('s');
const KEY_NEXT: Key = Key::char('n');
const KEY_PREVIOUS: Key = Key::char('p');
const KEY_NEXT_GROUP: Key = Key::char('N');
const KEY_PREVIOUS_GROUP: Key = Key::char('P');
const KEY_CYCLE_MODE_FWD: Key = Key::char('m');
const KEY_CYCLE_MODE_BWD: Key = Key::char('M');
const KEY_TOGGLE_SORT_FWD: Key = Key::char('o');
const KEY_TOGGLE_SORT_BWD: Key = Key::char('O');
const KEY_SEARCH: Key = Key::char('/');
const KEY_FOCUS_SIDEBAR: Key = Key::char('l');
const KEY_TOGGLE_SIDEBAR: Key = Key::char('t');
const KEY_LOGS: Key = Key::char('L');
const KEY_QUEUE: Key = Key::char('u');
const KEY_VOLUME: Key = Key::char('v');
const KEY_GOTO_PLAYING: Key = Key::char('g');
const KEY_SEEK_BACK: Key = Key::char('<');
const KEY_SEEK_BACK_ALT: Key = Key::char(',');
const KEY_SEEK_FWD: Key = Key::char('>');
const KEY_SEEK_FWD_ALT: Key = Key::char('.');
const KEY_STAR: Key = Key::char('*');
const KEY_SELECT: Key = Key::new(KeyCode::Enter);
const KEY_GOTO_SELECTED: Key = Key::new(KeyCode::Enter).with(KeyModifiers::SHIFT);
/// Terminals that don't disambiguate Shift+Enter send a raw `\n` (0x0A),
/// which crossterm parses as Ctrl+J in raw mode, so it is bound alongside
/// Shift+Enter.
const KEY_GOTO_SELECTED_ALT: Key = Key::char('j').with(KeyModifiers::CONTROL);
const KEY_CLEAR_LINE: Key = Key::char('u').with(KeyModifiers::CONTROL);
const KEY_BACK: Key = Key::new(KeyCode::Esc);
const KEY_UP: Key = Key::new(KeyCode::Up);
const KEY_DOWN: Key = Key::new(KeyCode::Down);
const KEY_LEFT: Key = Key::new(KeyCode::Left);
const KEY_RIGHT: Key = Key::new(KeyCode::Right);
const KEY_PAGE_UP: Key = Key::new(KeyCode::PageUp);
const KEY_PAGE_DOWN: Key = Key::new(KeyCode::PageDown);
const KEY_GOTO_TOP: Key = Key::new(KeyCode::Home);
const KEY_GOTO_BOTTOM: Key = Key::new(KeyCode::End);
const KEY_DELETE_CHAR: Key = Key::new(KeyCode::Backspace);
const KEY_SETTINGS: Key = Key::char('i');
const KEY_RESET_FIELD: Key = Key::char('d');
const KEY_RESET_SECTION: Key = Key::char('D');
const KEY_ADD_COMPONENT: Key = Key::char('a');
const KEY_CONFIRM_YES: Key = Key::char('y');
/// Shown as the way to cancel the quit dialog; any key but a confirmation
/// cancels it.
const KEY_CONFIRM_NO: Key = Key::char('n');

// ── Binding groups ───────────────────────────────────────────────

/// A group of key bindings that several contexts share.
type Bindings = &'static [(Key, Action)];

const TRANSPORT_KEYS: Bindings = &[
    (KEY_PLAY_PAUSE, Action::PlayPause),
    (KEY_NEXT, Action::Next),
    (KEY_PREVIOUS, Action::Previous),
    (KEY_NEXT_GROUP, Action::NextGroup),
    (KEY_PREVIOUS_GROUP, Action::PreviousGroup),
];

const SEEK_KEYS: Bindings = &[
    (KEY_SEEK_BACK, Action::SeekBackward),
    (KEY_SEEK_BACK_ALT, Action::SeekBackward),
    (KEY_SEEK_FWD, Action::SeekForward),
    (KEY_SEEK_FWD_ALT, Action::SeekForward),
];

const CYCLE_MODE_KEYS: Bindings = &[
    (
        KEY_CYCLE_MODE_FWD,
        Action::CyclePlaybackMode(Direction::Forward),
    ),
    (
        KEY_CYCLE_MODE_BWD,
        Action::CyclePlaybackMode(Direction::Backward),
    ),
];

const LIST_KEYS: Bindings = &[
    (KEY_UP, Action::MoveUp),
    (KEY_DOWN, Action::MoveDown),
    (KEY_PAGE_UP, Action::PageUp),
    (KEY_PAGE_DOWN, Action::PageDown),
];

const JUMP_KEYS: Bindings = &[
    (KEY_GOTO_TOP, Action::GotoTop),
    (KEY_GOTO_BOTTOM, Action::GotoBottom),
];

const LIBRARY_KEYS: Bindings = &[
    (KEY_QUIT, Action::Quit),
    (KEY_STOP, Action::Stop),
    (
        KEY_TOGGLE_SORT_FWD,
        Action::ToggleSortOrder(Direction::Forward),
    ),
    (
        KEY_TOGGLE_SORT_BWD,
        Action::ToggleSortOrder(Direction::Backward),
    ),
    (KEY_SEARCH, Action::Search),
    (KEY_FOCUS_SIDEBAR, Action::FocusSidebar),
    (KEY_TOGGLE_SIDEBAR, Action::ToggleSidebar),
    (KEY_LOGS, Action::Logs),
    (KEY_QUEUE, Action::Queue),
    (KEY_VOLUME, Action::VolumeMode),
    (KEY_GOTO_PLAYING, Action::GotoPlaying),
    (KEY_STAR, Action::Star),
    (KEY_SELECT, Action::Select),
    (KEY_SETTINGS, Action::Settings),
];

// Panels other than the library close on their own key as well as on Esc
// and `q`, so `q` never quits from inside a panel.
const SIDEBAR_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_FOCUS_SIDEBAR, Action::Back),
    (KEY_QUIT, Action::Back),
    (KEY_TOGGLE_SIDEBAR, Action::ToggleSidebar),
    (KEY_SELECT, Action::Select),
];

const QUEUE_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_QUEUE, Action::Back),
    (KEY_QUIT, Action::Back),
    (KEY_SELECT, Action::Select),
];

const LOGS_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_LOGS, Action::Back),
    (KEY_QUIT, Action::Back),
];

// Shift+Enter comes before Enter, which would otherwise match it too.
const SEARCH_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_GOTO_SELECTED, Action::GotoSelected),
    (KEY_GOTO_SELECTED_ALT, Action::GotoSelected),
    (KEY_SELECT, Action::Select),
    (KEY_UP, Action::MoveUp),
    (KEY_DOWN, Action::MoveDown),
];

/// The keys that edit a text field (see
/// [`TextInput`](crate::ui::text_input::TextInput)) other than the characters
/// themselves, which the [`Fallback::Text`] of its context types.
const TEXT_EDIT_KEYS: Bindings = &[
    (KEY_DELETE_CHAR, Action::DeleteChar),
    (KEY_CLEAR_LINE, Action::ClearLine),
];

/// The settings keys in every editing substate. None of them is a character,
/// so letters stay free for text.
const SETTINGS_COMMON_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_SELECT, Action::Select),
    (KEY_UP, Action::MoveUp),
    (KEY_DOWN, Action::MoveDown),
    (KEY_LEFT, Action::MoveLeft),
    (KEY_RIGHT, Action::MoveRight),
    (KEY_PAGE_UP, Action::PageUp),
    (KEY_PAGE_DOWN, Action::PageDown),
    (KEY_DELETE_CHAR, Action::DeleteChar),
];

/// The settings letters that are commands while no row is being edited.
const SETTINGS_NAV_KEYS: Bindings = &[
    (KEY_QUIT, Action::Back),
    (KEY_RESET_FIELD, Action::ResetField),
    (KEY_RESET_SECTION, Action::ResetSection),
];

const ADD_COMPONENT_KEYS: Bindings = &[(KEY_ADD_COMPONENT, Action::AddComponent)];

const VOLUME_KEYS: Bindings = &[
    (KEY_UP, Action::VolumeUp),
    (KEY_RIGHT, Action::VolumeUp),
    (KEY_DOWN, Action::VolumeDown),
    (KEY_LEFT, Action::VolumeDown),
    (KEY_BACK, Action::Back),
    (KEY_VOLUME, Action::Back),
    (KEY_SELECT, Action::Back),
];

const OVERLAY_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_QUIT, Action::Back),
    (KEY_SELECT, Action::Back),
];

const DROPDOWN_KEYS: Bindings = &[
    (KEY_BACK, Action::Back),
    (KEY_QUIT, Action::Back),
    (KEY_SELECT, Action::Select),
    (KEY_UP, Action::MoveUp),
    (KEY_DOWN, Action::MoveDown),
];

// The cancel key is bound only so that it can be shown; the fallback cancels
// on it anyway.
const QUIT_CONFIRM_KEYS: Bindings = &[
    (KEY_CONFIRM_YES, Action::Select),
    (KEY_SELECT, Action::Select),
    (KEY_CONFIRM_NO, Action::Back),
];

// ── Key maps ─────────────────────────────────────────────────────

/// What a key that no binding matches does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// Nothing.
    None,
    /// A character is typed as text ([`Action::Char`]), whatever modifiers
    /// are held.
    Text,
    /// Any key cancels ([`Action::Back`]), as in the quit dialog.
    CancelOnAnyKey,
}

/// The key map of a context: binding groups searched in order, the first
/// match winning, then a fallback.
#[derive(Debug, Clone, Copy)]
pub(crate) struct KeyMap {
    groups: &'static [Bindings],
    fallback: Fallback,
}

impl KeyMap {
    const fn new(groups: &'static [Bindings], fallback: Fallback) -> Self {
        Self { groups, fallback }
    }

    fn bindings(&self) -> impl Iterator<Item = &'static (Key, Action)> {
        self.groups.iter().flat_map(|group| *group)
    }

    /// Resolves a key event into an action.
    pub(crate) fn action_for(&self, event: &KeyEvent) -> Option<Action> {
        if let Some(&(_, action)) = self.bindings().find(|(key, _)| key.matches(event)) {
            return Some(action);
        }
        match self.fallback {
            Fallback::None => None,
            Fallback::Text => match event.code {
                KeyCode::Char(c) => Some(Action::Char(c)),
                _ => None,
            },
            Fallback::CancelOnAnyKey => Some(Action::Back),
        }
    }

    /// The first key bound to `action`, which is the one the help bar shows.
    pub(crate) fn key_for(&self, action: Action) -> Option<Key> {
        self.bindings()
            .find(|(_, bound)| *bound == action)
            .map(|(key, _)| *key)
    }
}

/// The key map of `context`.
pub(crate) fn key_map(context: KeyContext) -> KeyMap {
    match context {
        KeyContext::Library => KeyMap::new(
            &[
                LIBRARY_KEYS,
                TRANSPORT_KEYS,
                SEEK_KEYS,
                CYCLE_MODE_KEYS,
                LIST_KEYS,
                JUMP_KEYS,
            ],
            Fallback::None,
        ),
        KeyContext::Sidebar => KeyMap::new(
            &[SIDEBAR_KEYS, LIST_KEYS, SEEK_KEYS, TRANSPORT_KEYS],
            Fallback::None,
        ),
        KeyContext::Queue => KeyMap::new(
            &[QUEUE_KEYS, LIST_KEYS, TRANSPORT_KEYS, CYCLE_MODE_KEYS],
            Fallback::None,
        ),
        KeyContext::Logs => KeyMap::new(&[LOGS_KEYS, LIST_KEYS, JUMP_KEYS], Fallback::None),
        KeyContext::Search => KeyMap::new(&[SEARCH_KEYS, TEXT_EDIT_KEYS], Fallback::Text),
        // While a field takes text, letters are text rather than commands.
        KeyContext::Settings(SettingsEditMode::Navigating) => {
            KeyMap::new(&[SETTINGS_COMMON_KEYS, SETTINGS_NAV_KEYS], Fallback::Text)
        }
        KeyContext::Settings(SettingsEditMode::TextEdit) => {
            KeyMap::new(&[SETTINGS_COMMON_KEYS, TEXT_EDIT_KEYS], Fallback::Text)
        }
        KeyContext::Settings(SettingsEditMode::HsvEdit) => {
            KeyMap::new(&[SETTINGS_COMMON_KEYS], Fallback::Text)
        }
        KeyContext::Settings(SettingsEditMode::ComponentList { .. }) => {
            KeyMap::new(&[SETTINGS_COMMON_KEYS, ADD_COMPONENT_KEYS], Fallback::Text)
        }
        KeyContext::Volume => KeyMap::new(&[VOLUME_KEYS], Fallback::None),
        KeyContext::PlaybackModeDropdown => KeyMap::new(&[DROPDOWN_KEYS], Fallback::None),
        KeyContext::AlbumArtOverlay => KeyMap::new(&[OVERLAY_KEYS], Fallback::None),
        KeyContext::QuitConfirm => KeyMap::new(&[QUIT_CONFIRM_KEYS], Fallback::CancelOnAnyKey),
    }
}

/// Resolves a key event into an action in `context`.
pub fn action_for(context: KeyContext, key: &KeyEvent) -> Option<Action> {
    key_map(context).action_for(key)
}

/// The label of the first key bound to `action` in `context`.
///
/// # Panics
///
/// Panics if no key in `context` is bound to `action`; the callers name
/// bindings that the tables have.
fn key_label(context: KeyContext, action: Action) -> SmolStr {
    key_map(context)
        .key_for(action)
        .unwrap_or_else(|| panic!("{action:?} has no key in {context:?}"))
        .label()
}

/// The key that opens the settings, for messages that point to them.
pub(crate) fn settings_key() -> SmolStr {
    key_label(KeyContext::Library, Action::Settings)
}

/// The quit dialog's prompt.
pub(crate) fn quit_prompt() -> String {
    format!(
        "Quit? {}/{}",
        key_label(KeyContext::QuitConfirm, Action::Select),
        key_label(KeyContext::QuitConfirm, Action::Back)
    )
}

// ── Help entries ─────────────────────────────────────────────────

impl Action {
    /// The description shown in the help bar. Returns `None` for actions that
    /// shouldn't appear: text input, and the group actions when the playback
    /// mode has no groups.
    pub(crate) fn description(&self, logic: &bc::Logic) -> Option<SmolStr> {
        let description = match self {
            Action::Quit => "quit",
            Action::PlayPause => {
                if logic.get_playback_state() == bc::PlaybackState::Playing {
                    "pause"
                } else {
                    "play"
                }
            }
            Action::Stop => "stop",
            Action::Next => "next",
            Action::Previous => "prev",
            Action::NextGroup | Action::PreviousGroup
                if !logic.get_playback_mode().has_group_structure() =>
            {
                return None;
            }
            Action::NextGroup => "next group",
            Action::PreviousGroup => "prev group",
            Action::CyclePlaybackMode(_) => {
                let mode = logic.get_playback_mode().as_str();
                return Some(format!("mode ({mode})").into());
            }
            Action::ToggleSortOrder(_) => {
                let order = logic.get_sort_order().as_str();
                return Some(format!("sort ({order})").into());
            }
            Action::Search => "search",
            Action::FocusSidebar => "focus sidebar",
            Action::ToggleSidebar => "sidebar",
            Action::Logs => "logs",
            Action::Queue => "queue",
            Action::VolumeMode => "vol",
            Action::VolumeUp => "vol+",
            Action::VolumeDown => "vol-",
            Action::Star => "star",
            Action::SeekForward => "seek+",
            Action::SeekBackward => "seek-",
            Action::GotoPlaying => "goto",
            Action::MoveUp => "up",
            Action::MoveDown => "down",
            Action::PageUp => "pgup",
            Action::PageDown => "pgdn",
            Action::GotoTop => "top",
            Action::GotoBottom => "bottom",
            Action::Select => "play",
            Action::GotoSelected => "goto",
            Action::Back => "close",
            Action::ClearLine => "clear",
            Action::Char(_) => return None,
            Action::DeleteChar => "delete",
            Action::Settings => "settings",
            Action::MoveLeft => "left",
            Action::MoveRight => "right",
            Action::ResetField => "reset field",
            Action::ResetSection => "reset section",
            Action::AddComponent => "add",
        };
        Some(description.into())
    }
}

/// The help bar entries for `context`.
pub fn help_entries(context: KeyContext) -> &'static [HelpEntry] {
    match context {
        KeyContext::Library => LIBRARY_HELP,
        KeyContext::Search => SEARCH_HELP,
        KeyContext::Sidebar => SIDEBAR_HELP,
        KeyContext::Logs => LOGS_HELP,
        KeyContext::Queue => QUEUE_HELP,
        KeyContext::Settings(mode) => settings_help(mode),
        KeyContext::Volume => VOLUME_HELP,
        KeyContext::PlaybackModeDropdown => DROPDOWN_HELP,
        KeyContext::AlbumArtOverlay => OVERLAY_HELP,
        KeyContext::QuitConfirm => QUIT_CONFIRM_HELP,
    }
}

/// Ordered list of entries to show in the library help bar.
const LIBRARY_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Quit),
    HelpEntry::Single(Action::PlayPause),
    HelpEntry::Pair(Action::Next, Action::Previous, Some("next/prev")),
    HelpEntry::Pair(
        Action::NextGroup,
        Action::PreviousGroup,
        Some("next/prev group"),
    ),
    HelpEntry::Single(Action::Stop),
    HelpEntry::Pair(Action::SeekBackward, Action::SeekForward, Some("seek-/+")),
    HelpEntry::Single(Action::Star),
    HelpEntry::Single(Action::GotoPlaying),
    HelpEntry::Single(Action::Search),
    HelpEntry::Single(Action::FocusSidebar),
    HelpEntry::Single(Action::ToggleSidebar),
    HelpEntry::Single(Action::Queue),
    HelpEntry::Single(Action::VolumeMode),
    HelpEntry::Single(Action::Select),
    HelpEntry::Pair(
        Action::CyclePlaybackMode(Direction::Forward),
        Action::CyclePlaybackMode(Direction::Backward),
        None,
    ),
    HelpEntry::Pair(
        Action::ToggleSortOrder(Direction::Forward),
        Action::ToggleSortOrder(Direction::Backward),
        None,
    ),
    HelpEntry::Single(Action::Settings),
];

/// Ordered list of entries to show in the settings help bar while navigating
/// (no row is being edited).
const SETTINGS_HELP: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "close"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("nav/adjust")),
    HelpEntry::Pair(Action::MoveLeft, Action::MoveRight, Some("hsv comp")),
    HelpEntry::Custom(Action::Select, "select"),
    HelpEntry::Single(Action::ResetField),
    HelpEntry::Single(Action::ResetSection),
];

/// Ordered list of entries to show in the settings help bar while editing a
/// text or numeric field.
const SETTINGS_HELP_EDITING: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "cancel"),
    HelpEntry::Custom(Action::Select, "confirm"),
    HelpEntry::Single(Action::DeleteChar),
];

/// Ordered list of entries to show in the settings help bar while adjusting
/// the HSV components of a color field.
const SETTINGS_HELP_HSV: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "cancel"),
    HelpEntry::Custom(Action::Select, "done"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("value")),
    HelpEntry::Pair(Action::MoveLeft, Action::MoveRight, Some("hsv comp")),
    HelpEntry::Pair(Action::PageUp, Action::PageDown, Some("jump")),
];

/// Ordered list of entries to show in the settings help bar while editing the
/// sidebar component list, navigating (no item is armed).
const SETTINGS_HELP_COMPONENT_LIST: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "cancel"),
    HelpEntry::Custom(Action::Select, "select"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("nav")),
    HelpEntry::Custom(Action::AddComponent, "add"),
];

/// Ordered list of entries to show in the settings help bar while editing the
/// sidebar component list with an item armed (selected for manipulation).
const SETTINGS_HELP_COMPONENT_LIST_ARMED: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "deselect"),
    HelpEntry::Custom(Action::Select, "done"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("move")),
    HelpEntry::Custom(Action::DeleteChar, "remove"),
];

/// Returns the help entries for the settings panel given its editing substate.
fn settings_help(mode: SettingsEditMode) -> &'static [HelpEntry] {
    match mode {
        SettingsEditMode::Navigating => SETTINGS_HELP,
        SettingsEditMode::TextEdit => SETTINGS_HELP_EDITING,
        SettingsEditMode::HsvEdit => SETTINGS_HELP_HSV,
        SettingsEditMode::ComponentList { armed } => {
            if armed {
                SETTINGS_HELP_COMPONENT_LIST_ARMED
            } else {
                SETTINGS_HELP_COMPONENT_LIST
            }
        }
    }
}

/// Ordered list of entries to show in the search help bar.
const SEARCH_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Single(Action::Select),
    HelpEntry::Single(Action::GotoSelected),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("up/down")),
];

/// Ordered list of entries to show in the sidebar help bar.
const SIDEBAR_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Single(Action::ToggleSidebar),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("up/down")),
    HelpEntry::Single(Action::Select),
    HelpEntry::Pair(Action::SeekBackward, Action::SeekForward, Some("seek-/+")),
    HelpEntry::Single(Action::PlayPause),
    HelpEntry::Pair(Action::Next, Action::Previous, Some("next/prev")),
    HelpEntry::Pair(
        Action::NextGroup,
        Action::PreviousGroup,
        Some("next/prev group"),
    ),
];

/// Ordered list of entries to show in the queue help bar.
const QUEUE_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("up/down")),
    HelpEntry::Single(Action::Select),
    HelpEntry::Single(Action::PlayPause),
    HelpEntry::Pair(Action::Next, Action::Previous, Some("next/prev")),
    HelpEntry::Pair(
        Action::NextGroup,
        Action::PreviousGroup,
        Some("next/prev group"),
    ),
    HelpEntry::Pair(
        Action::CyclePlaybackMode(Direction::Forward),
        Action::CyclePlaybackMode(Direction::Backward),
        None,
    ),
];

/// Ordered list of entries to show in the logs help bar.
const LOGS_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("up/down")),
];

/// Ordered list of entries to show in the help bar while the volume is being
/// adjusted.
const VOLUME_HELP: &[HelpEntry] = &[
    HelpEntry::Pair(Action::VolumeUp, Action::VolumeDown, Some("volume")),
    HelpEntry::Single(Action::Back),
];

/// Ordered list of entries to show in the help bar while the playback mode
/// dropdown is open.
const DROPDOWN_HELP: &[HelpEntry] = &[
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, Some("mode")),
    HelpEntry::Custom(Action::Select, "done"),
    HelpEntry::Single(Action::Back),
];

/// Ordered list of entries to show in the help bar while the album art
/// overlay is open.
const OVERLAY_HELP: &[HelpEntry] = &[HelpEntry::Single(Action::Back)];

/// Ordered list of entries to show in the help bar while the quit dialog is
/// open.
const QUIT_CONFIRM_HELP: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Select, "quit"),
    HelpEntry::Custom(Action::Back, "cancel"),
];

#[cfg(test)]
mod tests {
    use super::{Action::*, *};
    use crate::test_support::test_app;

    const CONTEXTS: [KeyContext; 14] = [
        KeyContext::Library,
        KeyContext::Search,
        KeyContext::Sidebar,
        KeyContext::Logs,
        KeyContext::Queue,
        KeyContext::Settings(SettingsEditMode::Navigating),
        KeyContext::Settings(SettingsEditMode::TextEdit),
        KeyContext::Settings(SettingsEditMode::HsvEdit),
        KeyContext::Settings(SettingsEditMode::ComponentList { armed: false }),
        KeyContext::Settings(SettingsEditMode::ComponentList { armed: true }),
        KeyContext::Volume,
        KeyContext::PlaybackModeDropdown,
        KeyContext::AlbumArtOverlay,
        KeyContext::QuitConfirm,
    ];

    fn press(key: Key) -> KeyEvent {
        KeyEvent::new(key.code, key.modifiers)
    }

    /// A help bar click dispatches the entry's action, so every entry must
    /// show a key that produces its action in the same context; otherwise the
    /// bar would show a key that does something else, or a click would do
    /// something no key does.
    #[test]
    fn every_help_entry_shows_a_key_for_its_action() {
        let app = test_app();
        for context in CONTEXTS {
            let map = key_map(context);
            for entry in help_entries(context) {
                let actions = match *entry {
                    HelpEntry::Single(a) | HelpEntry::Custom(a, _) => vec![a],
                    HelpEntry::Pair(a, b, _) => vec![a, b],
                };
                for action in actions {
                    let key = map.key_for(action).unwrap_or_else(|| {
                        panic!("{action:?} is in the help for {context:?} but has no key")
                    });
                    assert_eq!(
                        map.action_for(&press(key)),
                        Some(action),
                        "{action:?}'s key {key:?} does something else in {context:?}"
                    );
                    // The group actions are hidden only when the playback
                    // mode has no groups.
                    assert!(
                        action.description(&app.logic).is_some()
                            || matches!(action, Action::NextGroup | Action::PreviousGroup),
                        "{action:?} is in the help for {context:?} but has no description"
                    );
                }
            }
        }
    }

    /// Within a context the first matching binding wins, so a later binding
    /// for a different action that an earlier one also matches is dead.
    #[test]
    fn no_binding_is_shadowed_by_another_action() {
        for context in CONTEXTS {
            let bindings: Vec<_> = key_map(context).bindings().collect();
            for (index, (key, action)) in bindings.iter().enumerate() {
                for (earlier_key, earlier_action) in &bindings[..index] {
                    assert!(
                        earlier_action == action || !earlier_key.matches(&press(*key)),
                        "in {context:?}, {key:?} for {action:?} is shadowed by \
                         {earlier_key:?} for {earlier_action:?}"
                    );
                }
            }
        }
    }

    /// The bindings whose outcome depends on modifiers or on a fallback,
    /// which the tables alone don't show.
    #[test]
    fn modifiers_and_fallbacks_resolve_as_expected() {
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        let search = KeyContext::Search;
        let navigating = KeyContext::Settings(SettingsEditMode::Navigating);
        let text_edit = KeyContext::Settings(SettingsEditMode::TextEdit);
        let hsv = KeyContext::Settings(SettingsEditMode::HsvEdit);
        let list = KeyContext::Settings(SettingsEditMode::ComponentList { armed: false });
        let cases = [
            // Extra modifiers are ignored on a binding that needs none.
            (KeyContext::Library, KeyCode::Char('q'), CTRL, Some(Quit)),
            (
                KeyContext::Library,
                KeyCode::Char('N'),
                SHIFT,
                Some(NextGroup),
            ),
            (KeyContext::Library, KeyCode::Enter, SHIFT, Some(Select)),
            (KeyContext::Library, KeyCode::Enter, CTRL, Some(Select)),
            (KeyContext::Library, KeyCode::Char('j'), CTRL, None),
            (KeyContext::Library, KeyCode::Char('x'), NONE, None),
            (KeyContext::Sidebar, KeyCode::Char('l'), NONE, Some(Back)),
            (KeyContext::Volume, KeyCode::Right, ALT, Some(VolumeUp)),
            (KeyContext::Volume, KeyCode::Char('x'), NONE, None),
            // Search: Shift+Enter and Ctrl+J go to the selection, Ctrl+U
            // clears, and any other character is text.
            (search, KeyCode::Enter, NONE, Some(Select)),
            (search, KeyCode::Enter, SHIFT, Some(GotoSelected)),
            (search, KeyCode::Enter, SHIFT | CTRL, Some(GotoSelected)),
            (search, KeyCode::Char('j'), CTRL, Some(GotoSelected)),
            (search, KeyCode::Char('j'), NONE, Some(Char('j'))),
            (search, KeyCode::Char('u'), CTRL, Some(ClearLine)),
            (search, KeyCode::Char('u'), NONE, Some(Char('u'))),
            (search, KeyCode::Char('q'), NONE, Some(Char('q'))),
            (search, KeyCode::Char('x'), CTRL, Some(Char('x'))),
            (search, KeyCode::Char('X'), SHIFT, Some(Char('X'))),
            (search, KeyCode::Backspace, NONE, Some(DeleteChar)),
            (search, KeyCode::Left, NONE, None),
            (search, KeyCode::PageDown, NONE, None),
            // Settings: the letters are commands only while navigating.
            (navigating, KeyCode::Char('q'), NONE, Some(Back)),
            (navigating, KeyCode::Char('q'), CTRL, Some(Back)),
            (navigating, KeyCode::Char('d'), NONE, Some(ResetField)),
            (navigating, KeyCode::Char('D'), SHIFT, Some(ResetSection)),
            (navigating, KeyCode::Char('a'), NONE, Some(Char('a'))),
            (navigating, KeyCode::Char('u'), CTRL, Some(Char('u'))),
            (navigating, KeyCode::Home, NONE, None),
            (text_edit, KeyCode::Char('q'), NONE, Some(Char('q'))),
            (text_edit, KeyCode::Char('d'), NONE, Some(Char('d'))),
            (text_edit, KeyCode::Char('u'), CTRL, Some(ClearLine)),
            (text_edit, KeyCode::Left, NONE, Some(MoveLeft)),
            (hsv, KeyCode::Char('u'), CTRL, Some(Char('u'))),
            (hsv, KeyCode::PageUp, NONE, Some(PageUp)),
            (list, KeyCode::Char('a'), NONE, Some(AddComponent)),
            (list, KeyCode::Char('q'), NONE, Some(Char('q'))),
            (list, KeyCode::Backspace, NONE, Some(DeleteChar)),
            // The quit dialog: `y` or Enter confirms, any other key cancels.
            (
                KeyContext::QuitConfirm,
                KeyCode::Char('y'),
                NONE,
                Some(Select),
            ),
            (
                KeyContext::QuitConfirm,
                KeyCode::Char('y'),
                CTRL,
                Some(Select),
            ),
            (KeyContext::QuitConfirm, KeyCode::Enter, NONE, Some(Select)),
            (
                KeyContext::QuitConfirm,
                KeyCode::Char('n'),
                NONE,
                Some(Back),
            ),
            (
                KeyContext::QuitConfirm,
                KeyCode::Char('x'),
                NONE,
                Some(Back),
            ),
            (KeyContext::QuitConfirm, KeyCode::Esc, NONE, Some(Back)),
        ];
        for (context, code, modifiers, expected) in cases {
            assert_eq!(
                action_for(context, &KeyEvent::new(code, modifiers)),
                expected,
                "{code:?} with {modifiers:?} in {context:?}"
            );
        }
    }

    #[test]
    fn derived_prompts_show_their_keys() {
        assert_eq!(settings_key(), "i");
        assert_eq!(quit_prompt(), "Quit? y/n");
        assert_eq!(KEY_GOTO_SELECTED.label(), "shift+enter");
        assert_eq!(KEY_CLEAR_LINE.label(), "ctrl+u");
        assert_eq!(KEY_NEXT_GROUP.label(), "N");
    }
}
