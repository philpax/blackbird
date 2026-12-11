use blackbird_client_shared::Direction;
use blackbird_core as bc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use smol_str::{SmolStr, ToSmolStr};

/// An entry in the help bar, either a single action or a merged pair.
///
/// For pairs, the description is provided explicitly so that shared
/// suffixes/prefixes can be factored out (e.g. "next/prev group"
/// instead of "next group/prev group").
///
/// `Custom` overrides the description for a single action; it is used when
/// the same key means something different in a substate (e.g. Enter confirms
/// an edit in the settings panel rather than playing a track).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpEntry {
    Single(Action),
    Pair(Action, Action, &'static str),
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
    Lyrics,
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
/// the focused panel. Each context has its own key map (see [`action_for`]).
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

// ── Key code constants ───────────────────────────────────────────

const KEY_QUIT: KeyCode = KeyCode::Char('q');
const KEY_PLAY_PAUSE: KeyCode = KeyCode::Char(' ');
const KEY_STOP: KeyCode = KeyCode::Char('s');
const KEY_NEXT: KeyCode = KeyCode::Char('n');
const KEY_PREVIOUS: KeyCode = KeyCode::Char('p');
const KEY_NEXT_GROUP: KeyCode = KeyCode::Char('N');
const KEY_PREVIOUS_GROUP: KeyCode = KeyCode::Char('P');
const KEY_CYCLE_MODE_FWD: KeyCode = KeyCode::Char('m');
const KEY_CYCLE_MODE_BWD: KeyCode = KeyCode::Char('M');
const KEY_TOGGLE_SORT_FWD: KeyCode = KeyCode::Char('o');
const KEY_TOGGLE_SORT_BWD: KeyCode = KeyCode::Char('O');
const KEY_SEARCH: KeyCode = KeyCode::Char('/');
const KEY_LYRICS: KeyCode = KeyCode::Char('l');
const KEY_TOGGLE_SIDEBAR: KeyCode = KeyCode::Char('t');
const KEY_LOGS: KeyCode = KeyCode::Char('L');
const KEY_QUEUE: KeyCode = KeyCode::Char('u');
const KEY_VOLUME: KeyCode = KeyCode::Char('v');
const KEY_GOTO_PLAYING: KeyCode = KeyCode::Char('g');
const KEY_SEEK_BACK: KeyCode = KeyCode::Char('<');
const KEY_SEEK_BACK_ALT: KeyCode = KeyCode::Char(',');
const KEY_SEEK_FWD: KeyCode = KeyCode::Char('>');
const KEY_SEEK_FWD_ALT: KeyCode = KeyCode::Char('.');
const KEY_STAR: KeyCode = KeyCode::Char('*');
const KEY_SELECT: KeyCode = KeyCode::Enter;
const KEY_BACK: KeyCode = KeyCode::Esc;
const KEY_UP: KeyCode = KeyCode::Up;
const KEY_DOWN: KeyCode = KeyCode::Down;
const KEY_LEFT: KeyCode = KeyCode::Left;
const KEY_RIGHT: KeyCode = KeyCode::Right;
const KEY_PAGE_UP: KeyCode = KeyCode::PageUp;
const KEY_PAGE_DOWN: KeyCode = KeyCode::PageDown;
const KEY_GOTO_TOP: KeyCode = KeyCode::Home;
const KEY_GOTO_BOTTOM: KeyCode = KeyCode::End;
const KEY_DELETE_CHAR: KeyCode = KeyCode::Backspace;
const KEY_SETTINGS: KeyCode = KeyCode::Char('i');
const KEY_RESET_FIELD: KeyCode = KeyCode::Char('d');
const KEY_RESET_SECTION: KeyCode = KeyCode::Char('D');
const KEY_ADD_COMPONENT: KeyCode = KeyCode::Char('a');
const KEY_CONFIRM_YES: KeyCode = KeyCode::Char('y');
/// Shown as the way to cancel the quit dialog; any key but a confirmation
/// cancels it.
const KEY_CONFIRM_NO: KeyCode = KeyCode::Char('n');

impl Action {
    /// Label shown in the help bar. Returns `None` for actions that
    /// shouldn't appear (navigation, text input, etc.).
    pub fn help_label(&self, logic: &bc::Logic) -> Option<(SmolStr, SmolStr)> {
        let (key_str, desc): (SmolStr, SmolStr) = match self {
            Action::Quit => (key_label(KEY_QUIT), "quit".into()),
            Action::PlayPause => {
                let label = if logic.get_playback_state() == bc::PlaybackState::Playing {
                    "pause"
                } else {
                    "play"
                };
                (key_label(KEY_PLAY_PAUSE), label.into())
            }
            Action::Stop => (key_label(KEY_STOP), "stop".into()),
            Action::Next => (key_label(KEY_NEXT), "next".into()),
            Action::Previous => (key_label(KEY_PREVIOUS), "prev".into()),
            Action::NextGroup if logic.get_playback_mode().has_group_structure() => {
                (key_label(KEY_NEXT_GROUP), "next group".into())
            }
            Action::PreviousGroup if logic.get_playback_mode().has_group_structure() => {
                (key_label(KEY_PREVIOUS_GROUP), "prev group".into())
            }
            Action::Search => (key_label(KEY_SEARCH), "search".into()),
            Action::Lyrics => (key_label(KEY_LYRICS), "lyrics".into()),
            Action::ToggleSidebar => (key_label(KEY_TOGGLE_SIDEBAR), "sidebar".into()),
            Action::Logs => (key_label(KEY_LOGS), "logs".into()),
            Action::Queue => (key_label(KEY_QUEUE), "queue".into()),
            Action::VolumeMode => (key_label(KEY_VOLUME), "vol".into()),
            Action::Star => (key_label(KEY_STAR), "star".into()),
            Action::SeekForward => (key_label(KEY_SEEK_FWD), "seek+".into()),
            Action::SeekBackward => (key_label(KEY_SEEK_BACK), "seek-".into()),
            Action::GotoPlaying => (key_label(KEY_GOTO_PLAYING), "goto".into()),
            Action::Select => (key_label(KEY_SELECT), "play".into()),
            Action::GotoSelected => ("shift+enter".into(), "goto".into()),
            Action::PageUp => (key_label(KEY_PAGE_UP), "pgup".into()),
            Action::PageDown => (key_label(KEY_PAGE_DOWN), "pgdn".into()),
            Action::MoveUp => (key_label(KEY_UP), "up".into()),
            Action::MoveDown => (key_label(KEY_DOWN), "down".into()),
            Action::Back => (key_label(KEY_BACK), "close".into()),
            Action::CyclePlaybackMode(Direction::Forward) => {
                let mode = logic.get_playback_mode().as_str();
                (
                    pair_label(KEY_CYCLE_MODE_FWD, KEY_CYCLE_MODE_BWD),
                    format!("mode ({mode})").into(),
                )
            }
            Action::ToggleSortOrder(Direction::Forward) => {
                let order = logic.get_sort_order().as_str();
                (
                    pair_label(KEY_TOGGLE_SORT_FWD, KEY_TOGGLE_SORT_BWD),
                    format!("sort ({order})").into(),
                )
            }
            Action::Settings => (key_label(KEY_SETTINGS), "settings".into()),
            Action::MoveLeft => (key_label(KEY_LEFT), "left".into()),
            Action::MoveRight => (key_label(KEY_RIGHT), "right".into()),
            Action::ResetField => (key_label(KEY_RESET_FIELD), "reset field".into()),
            Action::ResetSection => (key_label(KEY_RESET_SECTION), "reset section".into()),
            Action::AddComponent => (key_label(KEY_ADD_COMPONENT), "add".into()),
            Action::DeleteChar => (key_label(KEY_DELETE_CHAR), "delete".into()),
            _ => return None,
        };
        Some((key_str, desc))
    }
}

/// The key that opens the settings, for messages that point to them.
pub(crate) fn settings_key() -> SmolStr {
    key_label(KEY_SETTINGS)
}

/// The quit dialog's prompt.
pub(crate) fn quit_prompt() -> String {
    format!(
        "Quit? {}/{}",
        key_label(KEY_CONFIRM_YES),
        key_label(KEY_CONFIRM_NO)
    )
}

fn key_label(key: KeyCode) -> SmolStr {
    match key {
        // Printable non-whitespace characters are already in the correct case.
        KeyCode::Char(c) if !c.is_whitespace() => SmolStr::new(c.to_string()),
        // Everything else (Space, Enter, Esc, PageUp, etc.) uses title case
        // in crossterm's Display impl; lowercase it for the help bar.
        other => other.to_smolstr().to_lowercase().into(),
    }
}

fn pair_label(forward: KeyCode, backward: KeyCode) -> SmolStr {
    format!("{}/{}", key_label(forward), key_label(backward)).into()
}

/// A group of key bindings that several contexts share.
type Bindings = &'static [(KeyCode, Action)];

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
    (KEY_LYRICS, Action::Lyrics),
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
    (KEY_LYRICS, Action::Back),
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

/// The first action bound to `code` in `groups`, searched in order.
fn lookup(code: KeyCode, groups: &[Bindings]) -> Option<Action> {
    groups
        .iter()
        .flat_map(|group| group.iter())
        .find(|(key, _)| *key == code)
        .map(|(_, action)| *action)
}

/// Resolves a key event into an action in `context`.
pub fn action_for(context: KeyContext, key: &KeyEvent) -> Option<Action> {
    let code = key.code;
    match context {
        KeyContext::Library => lookup(
            code,
            &[
                LIBRARY_KEYS,
                TRANSPORT_KEYS,
                SEEK_KEYS,
                CYCLE_MODE_KEYS,
                LIST_KEYS,
                JUMP_KEYS,
            ],
        ),
        KeyContext::Sidebar => lookup(code, &[SIDEBAR_KEYS, LIST_KEYS, SEEK_KEYS, TRANSPORT_KEYS]),
        KeyContext::Queue => lookup(
            code,
            &[QUEUE_KEYS, LIST_KEYS, TRANSPORT_KEYS, CYCLE_MODE_KEYS],
        ),
        KeyContext::Logs => lookup(code, &[LOGS_KEYS, LIST_KEYS, JUMP_KEYS]),
        KeyContext::Search => search_action(key),
        KeyContext::Settings(mode) => settings_action(key, mode),
        KeyContext::Volume => lookup(code, &[VOLUME_KEYS]),
        KeyContext::PlaybackModeDropdown => lookup(code, &[DROPDOWN_KEYS]),
        KeyContext::AlbumArtOverlay => lookup(code, &[OVERLAY_KEYS]),
        // `y` / Enter confirms; any other key cancels.
        KeyContext::QuitConfirm => Some(match code {
            KEY_CONFIRM_YES | KEY_SELECT => Action::Select,
            _ => Action::Back,
        }),
    }
}

/// The settings key map, which depends on what is being edited: while a
/// field takes text, letters are text rather than commands.
fn settings_action(key: &KeyEvent, mode: SettingsEditMode) -> Option<Action> {
    let code = key.code;
    match code {
        KEY_BACK => Some(Action::Back),
        KEY_SELECT => Some(Action::Select),
        KEY_UP => Some(Action::MoveUp),
        KEY_DOWN => Some(Action::MoveDown),
        KEY_LEFT => Some(Action::MoveLeft),
        KEY_RIGHT => Some(Action::MoveRight),
        KEY_PAGE_UP => Some(Action::PageUp),
        KEY_PAGE_DOWN => Some(Action::PageDown),
        KEY_DELETE_CHAR => Some(Action::DeleteChar),
        KeyCode::Char(c) => Some(match mode {
            SettingsEditMode::Navigating => match code {
                KEY_QUIT => Action::Back,
                KEY_RESET_FIELD => Action::ResetField,
                KEY_RESET_SECTION => Action::ResetSection,
                _ => Action::Char(c),
            },
            SettingsEditMode::ComponentList { .. } if code == KEY_ADD_COMPONENT => {
                Action::AddComponent
            }
            SettingsEditMode::TextEdit => return text_input_action(key),
            SettingsEditMode::HsvEdit | SettingsEditMode::ComponentList { .. } => Action::Char(c),
        }),
        _ => None,
    }
}

/// The search key map: everything printable is query text.
fn search_action(key: &KeyEvent) -> Option<Action> {
    match key.code {
        KEY_BACK => Some(Action::Back),
        KEY_SELECT if key.modifiers.contains(KeyModifiers::SHIFT) => Some(Action::GotoSelected),
        KEY_SELECT => Some(Action::Select),
        KEY_UP => Some(Action::MoveUp),
        KEY_DOWN => Some(Action::MoveDown),
        // Terminals that don't disambiguate shift+enter send a raw `\n`
        // (0x0A), which crossterm parses as Ctrl+J in raw mode. Treat it as
        // GotoSelected so shift+enter works there too.
        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(Action::GotoSelected)
        }
        _ => text_input_action(key),
    }
}

/// The keys that edit a text field (see
/// [`TextInput`](crate::ui::text_input::TextInput)): characters, Backspace,
/// and Ctrl+U, which clears the line.
fn text_input_action(key: &KeyEvent) -> Option<Action> {
    match key.code {
        KEY_DELETE_CHAR => Some(Action::DeleteChar),
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(Action::ClearLine)
        }
        KeyCode::Char(c) => Some(Action::Char(c)),
        _ => None,
    }
}

/// The help bar entries for `context`. Modal contexts have none.
pub fn help_entries(context: KeyContext) -> &'static [HelpEntry] {
    match context {
        KeyContext::Library => LIBRARY_HELP,
        KeyContext::Search => SEARCH_HELP,
        KeyContext::Sidebar => SIDEBAR_HELP,
        KeyContext::Logs => LOGS_HELP,
        KeyContext::Queue => QUEUE_HELP,
        KeyContext::Settings(mode) => settings_help(mode),
        KeyContext::Volume
        | KeyContext::PlaybackModeDropdown
        | KeyContext::AlbumArtOverlay
        | KeyContext::QuitConfirm => &[],
    }
}

/// Ordered list of entries to show in the library help bar.
pub const LIBRARY_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Quit),
    HelpEntry::Single(Action::PlayPause),
    HelpEntry::Pair(Action::Next, Action::Previous, "next/prev"),
    HelpEntry::Pair(Action::NextGroup, Action::PreviousGroup, "next/prev group"),
    HelpEntry::Single(Action::Stop),
    HelpEntry::Pair(Action::SeekBackward, Action::SeekForward, "seek-/+"),
    HelpEntry::Single(Action::Star),
    HelpEntry::Single(Action::GotoPlaying),
    HelpEntry::Single(Action::Search),
    HelpEntry::Single(Action::Lyrics),
    HelpEntry::Single(Action::ToggleSidebar),
    HelpEntry::Single(Action::Queue),
    HelpEntry::Single(Action::VolumeMode),
    HelpEntry::Single(Action::Select),
    HelpEntry::Single(Action::CyclePlaybackMode(Direction::Forward)),
    HelpEntry::Single(Action::ToggleSortOrder(Direction::Forward)),
    HelpEntry::Single(Action::Settings),
];

/// Ordered list of entries to show in the settings help bar while navigating
/// (no row is being edited).
pub const SETTINGS_HELP: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "close"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "nav/adjust"),
    HelpEntry::Pair(Action::MoveLeft, Action::MoveRight, "hsv comp"),
    HelpEntry::Custom(Action::Select, "select"),
    HelpEntry::Single(Action::ResetField),
    HelpEntry::Single(Action::ResetSection),
];

/// Ordered list of entries to show in the settings help bar while editing a
/// text or numeric field.
pub const SETTINGS_HELP_EDITING: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "cancel"),
    HelpEntry::Custom(Action::Select, "confirm"),
    HelpEntry::Single(Action::DeleteChar),
];

/// Ordered list of entries to show in the settings help bar while adjusting
/// the HSV components of a color field.
pub const SETTINGS_HELP_HSV: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "cancel"),
    HelpEntry::Custom(Action::Select, "done"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "value"),
    HelpEntry::Pair(Action::MoveLeft, Action::MoveRight, "hsv comp"),
    HelpEntry::Pair(Action::PageUp, Action::PageDown, "jump"),
];

/// Ordered list of entries to show in the settings help bar while editing the
/// sidebar component list, navigating (no item is armed).
pub const SETTINGS_HELP_COMPONENT_LIST: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "cancel"),
    HelpEntry::Custom(Action::Select, "select"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "nav"),
    HelpEntry::Custom(Action::AddComponent, "add"),
];

/// Ordered list of entries to show in the settings help bar while editing the
/// sidebar component list with an item armed (selected for manipulation).
pub const SETTINGS_HELP_COMPONENT_LIST_ARMED: &[HelpEntry] = &[
    HelpEntry::Custom(Action::Back, "deselect"),
    HelpEntry::Custom(Action::Select, "done"),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "move"),
    HelpEntry::Custom(Action::DeleteChar, "remove"),
];

/// Returns the help entries for the settings panel given its editing substate.
pub fn settings_help(mode: SettingsEditMode) -> &'static [HelpEntry] {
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
pub const SEARCH_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Single(Action::Select),
    HelpEntry::Single(Action::GotoSelected),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "up/down"),
];

/// Ordered list of entries to show in the sidebar help bar.
pub const SIDEBAR_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Single(Action::ToggleSidebar),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "up/down"),
    HelpEntry::Single(Action::Select),
    HelpEntry::Pair(Action::SeekBackward, Action::SeekForward, "seek-/+"),
    HelpEntry::Single(Action::PlayPause),
    HelpEntry::Pair(Action::Next, Action::Previous, "next/prev"),
    HelpEntry::Pair(Action::NextGroup, Action::PreviousGroup, "next/prev group"),
];

/// Ordered list of entries to show in the queue help bar.
pub const QUEUE_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "up/down"),
    HelpEntry::Single(Action::Select),
    HelpEntry::Single(Action::PlayPause),
    HelpEntry::Pair(Action::Next, Action::Previous, "next/prev"),
    HelpEntry::Pair(Action::NextGroup, Action::PreviousGroup, "next/prev group"),
    HelpEntry::Single(Action::CyclePlaybackMode(Direction::Forward)),
];

/// Ordered list of entries to show in the logs help bar.
pub const LOGS_HELP: &[HelpEntry] = &[
    HelpEntry::Single(Action::Back),
    HelpEntry::Pair(Action::MoveUp, Action::MoveDown, "up/down"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;

    /// Every key code a context could be sent, for searching its key map.
    fn candidate_keys() -> impl Iterator<Item = KeyEvent> {
        let codes = (' '..='~').map(KeyCode::Char).chain([
            KEY_SELECT,
            KEY_BACK,
            KEY_UP,
            KEY_DOWN,
            KEY_LEFT,
            KEY_RIGHT,
            KEY_PAGE_UP,
            KEY_PAGE_DOWN,
            KEY_GOTO_TOP,
            KEY_GOTO_BOTTOM,
            KEY_DELETE_CHAR,
        ]);
        codes.flat_map(|code| {
            [KeyModifiers::NONE, KeyModifiers::SHIFT]
                .map(|modifiers| KeyEvent::new(code, modifiers))
        })
    }

    /// A help bar click dispatches the entry's action, so every entry must be
    /// an action some key produces in the same context; otherwise a click
    /// would do something no key does.
    #[test]
    fn every_help_entry_is_a_key_in_its_context() {
        let contexts = [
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
        ];
        for context in contexts {
            let produced: Vec<Action> = candidate_keys()
                .filter_map(|key| action_for(context, &key))
                .collect();
            for entry in help_entries(context) {
                let actions = match *entry {
                    HelpEntry::Single(a) | HelpEntry::Custom(a, _) => vec![a],
                    HelpEntry::Pair(a, b, _) => vec![a, b],
                };
                for action in actions {
                    assert!(
                        produced.contains(&action),
                        "{action:?} is in the help for {context:?} but no key produces it"
                    );
                }
            }
        }
    }

    /// The settings letters are commands only while navigating; while a field
    /// takes text they are text.
    #[test]
    fn settings_letters_are_text_while_editing() {
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let navigating = KeyContext::Settings(SettingsEditMode::Navigating);
        assert_eq!(action_for(navigating, &key('q')), Some(Action::Back));
        assert_eq!(action_for(navigating, &key('d')), Some(Action::ResetField));
        assert_eq!(
            action_for(navigating, &key('D')),
            Some(Action::ResetSection)
        );
        let editing = KeyContext::Settings(SettingsEditMode::TextEdit);
        for c in ['q', 'd', 'D', 'a'] {
            assert_eq!(action_for(editing, &key(c)), Some(Action::Char(c)));
        }
        let list = KeyContext::Settings(SettingsEditMode::ComponentList { armed: false });
        assert_eq!(action_for(list, &key('a')), Some(Action::AddComponent));
    }

    /// Every entry in every `SETTINGS_HELP*` list must resolve to a label via
    /// `help_label`; a `None` here would render a dangling help entry (this
    /// would have caught the `Single(Select)` → `Custom(Select, "confirm")`
    /// regression and missing `PageUp`/`PageDown` arms).
    #[test]
    fn settings_help_labels_resolve() {
        let app = test_app();
        let logic = &app.logic;
        let lists: &[&[HelpEntry]] = &[
            SETTINGS_HELP,
            SETTINGS_HELP_EDITING,
            SETTINGS_HELP_HSV,
            SETTINGS_HELP_COMPONENT_LIST,
            SETTINGS_HELP_COMPONENT_LIST_ARMED,
        ];
        for (list_idx, list) in lists.iter().enumerate() {
            for entry in *list {
                let resolved = match entry {
                    HelpEntry::Single(a) => a.help_label(logic),
                    HelpEntry::Custom(a, _) => a.help_label(logic),
                    HelpEntry::Pair(a, b, _) => a.help_label(logic).or_else(|| b.help_label(logic)),
                };
                assert!(
                    resolved.is_some(),
                    "help entry {entry:?} in settings list #{list_idx} does not resolve to a label"
                );
            }
        }
        // Spot-check the labels that changed in the fix.
        assert_eq!(
            Action::Select.help_label(logic),
            Some((key_label(KEY_SELECT), "play".into()))
        );
        assert_eq!(
            Action::PageUp.help_label(logic),
            Some((key_label(KEY_PAGE_UP), "pgup".into()))
        );
        assert_eq!(
            Action::PageDown.help_label(logic),
            Some((key_label(KEY_PAGE_DOWN), "pgdn".into()))
        );
    }

    /// No two distinct char-key actions may share a single Char key, since
    /// binding collisions are resolved only by call-site scoping. Char keys
    /// that are intentionally *shared* across contexts (e.g. the confirmation
    /// keys) are asserted here. The intentional overlaps:
    /// - `n`: Next (transport) / ConfirmNo (quit confirmation)
    /// - `q`: Quit (transport) / Back-in-context (settings/search: "q" maps to
    ///   Back via KEY_QUIT fallthrough; scoped by panel)
    #[test]
    fn no_distinct_char_actions_share_a_key() {
        let char_keys = [
            KEY_QUIT,            // 'q' — Quit, also Back in editing contexts
            KEY_PLAY_PAUSE,      // ' '
            KEY_STOP,            // 's'
            KEY_NEXT,            // 'n' — also ConfirmNo
            KEY_PREVIOUS,        // 'p'
            KEY_NEXT_GROUP,      // 'N'
            KEY_PREVIOUS_GROUP,  // 'P'
            KEY_CYCLE_MODE_FWD,  // 'm'
            KEY_CYCLE_MODE_BWD,  // 'M'
            KEY_TOGGLE_SORT_FWD, // 'o'
            KEY_TOGGLE_SORT_BWD, // 'O'
            KEY_SEARCH,          // '/'
            KEY_LYRICS,          // 'l'
            KEY_TOGGLE_SIDEBAR,  // 't'
            KEY_LOGS,            // 'L'
            KEY_QUEUE,           // 'u'
            KEY_VOLUME,          // 'v'
            KEY_GOTO_PLAYING,    // 'g'
            KEY_SEEK_BACK,       // '<'
            KEY_SEEK_BACK_ALT,   // ','
            KEY_SEEK_FWD,        // '>'
            KEY_SEEK_FWD_ALT,    // '.'
            KEY_STAR,            // '*'
            KEY_SETTINGS,        // 'i'
            KEY_RESET_FIELD,     // 'd'
            KEY_RESET_SECTION,   // 'D'
            KEY_ADD_COMPONENT,   // 'a'
            KEY_CONFIRM_YES,     // 'y'
            KEY_CONFIRM_NO,      // 'n' — shared with Next
        ];
        let mut seen = std::collections::HashMap::new();
        // Intentional shared characters and their explanations.
        let intentional: std::collections::HashMap<char, &str> =
            [('n', "Next/ConfirmNo"), ('q', "Quit/Back-in-editing")]
                .into_iter()
                .collect();
        for key in char_keys {
            if let KeyCode::Char(c) = key {
                let action_label = match c {
                    'l' => "Lyrics",
                    't' => "ToggleSidebar",
                    'L' => "Logs",
                    'u' => "Queue",
                    'v' => "VolumeMode",
                    'g' => "GotoPlaying",
                    '*' => "Star",
                    'i' => "Settings",
                    'd' => "ResetField",
                    'D' => "ResetSection",
                    'a' => "AddComponent",
                    'y' => "ConfirmYes",
                    'n' => "Next/ConfirmNo",
                    _ => "other",
                };
                let prev = seen.insert(c, action_label);
                if let Some(prev_label) = prev {
                    assert!(
                        intentional.contains_key(&c),
                        "key '{c}' is bound to both '{prev_label:?}' and '{action_label}' without an intentional-overlap entry"
                    );
                }
            }
        }
    }
}
