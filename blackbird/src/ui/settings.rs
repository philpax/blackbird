//! The settings panel: every editable setting, grouped in sections.
//!
//! Each row is a [`Field`]: a label, how its value is edited (its
//! [`Kind`]), the config value it reads and writes, and whether a change
//! needs the library reloaded from the server. A field's default is the
//! value in `Config::default()`, so it is stated once, by the config's
//! `Default` impls. A [`Section`] is a list of fields, and resetting a
//! section resets exactly those fields.

use std::{str::FromStr, sync::LazyLock};

use blackbird_client_shared::{
    Direction,
    config::{AlbumArtStyle, EnumerableEnum, SidebarComponent, SidebarPosition, SidebarSettings},
    cycle,
    style::{self as shared_style, FieldInfo},
};
use blackbird_core::SIMILAR_SONGS_COUNT;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{List, ListItem, ListState},
};

use crate::{
    app::{App, FocusedPanel},
    config::Config,
    input::Handled,
    keys::{Action, SettingsEditMode},
};

use super::{
    framed_block,
    palette::{Palette, hsv_color},
    text_input::TextInput,
};

/// What handling an action did, for the caller to apply its side effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsOutcome {
    /// The panel asked to close.
    Close,
    /// The panel stays open, and the config may have been edited in memory.
    Open,
}

/// The default config, which every field's default comes from.
static DEFAULTS: LazyLock<Config> = LazyLock::new(Config::default);

/// A config value that a field reads and writes.
struct Access<T: 'static> {
    get: fn(&Config) -> &T,
    get_mut: fn(&mut Config) -> &mut T,
}

impl<T: Clone + PartialEq> Access<T> {
    fn get<'a>(&self, config: &'a Config) -> &'a T {
        (self.get)(config)
    }

    fn set(&self, config: &mut Config, value: T) {
        *(self.get_mut)(config) = value;
    }

    fn default(&self) -> &'static T {
        (self.get)(&DEFAULTS)
    }

    fn is_default(&self, config: &Config) -> bool {
        self.get(config) == self.default()
    }

    fn reset(&self, config: &mut Config) {
        self.set(config, self.default().clone());
    }
}

/// The [`Access`] of the config value at a field path, such as
/// `access!(shared.server.username)`.
macro_rules! access {
    ($($path:ident).+) => {
        Access {
            get: |config| &config.$($path).+,
            get_mut: |config| &mut config.$($path).+,
        }
    };
}

/// A number type a number field can hold.
trait Number: Copy + PartialOrd + FromStr + 'static {
    /// The value as the row shows it, and as editing starts from.
    fn format(self) -> String;
}

impl Number for usize {
    fn format(self) -> String {
        self.to_string()
    }
}

impl Number for u64 {
    fn format(self) -> String {
        self.to_string()
    }
}

impl Number for f32 {
    fn format(self) -> String {
        format!("{self:.1}")
    }
}

/// A number field, whose value is clamped to `min..=max`.
struct NumberField<T: 'static> {
    access: Access<T>,
    min: T,
    max: T,
}

/// Typed text that isn't a number.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InvalidNumber {
    min: String,
    max: String,
}

impl std::fmt::Display for InvalidNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "enter a number from {} to {}", self.min, self.max)
    }
}

impl std::error::Error for InvalidNumber {}

/// A number field of any [`Number`] type.
trait NumberSetting {
    fn text(&self, config: &Config) -> String;
    /// Sets the value from typed text, clamped to the field's range.
    fn commit(&self, config: &mut Config, text: &str) -> Result<(), InvalidNumber>;
    fn is_default(&self, config: &Config) -> bool;
    fn reset(&self, config: &mut Config);
}

impl<T: Number> NumberSetting for NumberField<T> {
    fn text(&self, config: &Config) -> String {
        self.access.get(config).format()
    }

    fn commit(&self, config: &mut Config, text: &str) -> Result<(), InvalidNumber> {
        let value = text.trim().parse::<T>().map_err(|_| InvalidNumber {
            min: self.min.format(),
            max: self.max.format(),
        })?;
        let clamped = if value < self.min {
            self.min
        } else if value > self.max {
            self.max
        } else {
            value
        };
        self.access.set(config, clamped);
        Ok(())
    }

    fn is_default(&self, config: &Config) -> bool {
        self.access.is_default(config)
    }

    fn reset(&self, config: &mut Config) {
        self.access.reset(config);
    }
}

/// A field that cycles through the variants of an [`EnumerableEnum`].
struct ChoiceField<T: 'static> {
    access: Access<T>,
}

/// A choice field of any [`EnumerableEnum`] type.
trait ChoiceSetting {
    fn text(&self, config: &Config) -> &'static str;
    fn cycle(&self, config: &mut Config);
    fn is_default(&self, config: &Config) -> bool;
    fn reset(&self, config: &mut Config);
}

impl<T: EnumerableEnum> ChoiceSetting for ChoiceField<T> {
    fn text(&self, config: &Config) -> &'static str {
        self.access.get(config).as_str()
    }

    fn cycle(&self, config: &mut Config) {
        let next = cycle(T::ALL, *self.access.get(config), Direction::Forward);
        self.access.set(config, next);
    }

    fn is_default(&self, config: &Config) -> bool {
        self.access.is_default(config)
    }

    fn reset(&self, config: &mut Config) {
        self.access.reset(config);
    }
}

/// How a field's value is shown and edited.
enum Kind {
    /// Toggled by activating the row.
    Toggle(Access<bool>),
    /// Typed; a password is shown masked.
    Text {
        access: Access<String>,
        password: bool,
    },
    /// Typed, and clamped to a range.
    Number(Box<dyn NumberSetting + Send + Sync>),
    /// Cycled by activating the row.
    Choice(Box<dyn ChoiceSetting + Send + Sync>),
    /// A style colour, adjusted one HSV component at a time.
    Color(&'static FieldInfo),
    /// The sidebar's components, reordered, added, and removed in place.
    Components,
}

/// One setting. See the module documentation.
struct Field {
    label: &'static str,
    kind: Kind,
    /// Whether a change needs the library reloaded from the server.
    reloads: bool,
}

impl Field {
    fn new(label: &'static str, kind: Kind) -> Self {
        Self {
            label,
            kind,
            reloads: false,
        }
    }

    /// The field, marked as needing a library reload when it changes.
    fn reloading(self) -> Self {
        Self {
            reloads: true,
            ..self
        }
    }

    fn toggle(label: &'static str, access: Access<bool>) -> Self {
        Self::new(label, Kind::Toggle(access))
    }

    fn text(label: &'static str, access: Access<String>) -> Self {
        Self::new(
            label,
            Kind::Text {
                access,
                password: false,
            },
        )
    }

    fn number<T: Number + Send + Sync>(
        label: &'static str,
        access: Access<T>,
        min: T,
        max: T,
    ) -> Self {
        Self::new(
            label,
            Kind::Number(Box::new(NumberField { access, min, max })),
        )
    }

    fn choice<T: EnumerableEnum + Send + Sync>(label: &'static str, access: Access<T>) -> Self {
        Self::new(label, Kind::Choice(Box::new(ChoiceField { access })))
    }

    fn is_default(&self, config: &Config) -> bool {
        match &self.kind {
            Kind::Toggle(access) => access.is_default(config),
            Kind::Text { access, .. } => access.is_default(config),
            Kind::Number(number) => number.is_default(config),
            Kind::Choice(choice) => choice.is_default(config),
            Kind::Color(field) => field.is_default(config.style()),
            Kind::Components => config.sidebar().components() == DEFAULTS.sidebar().components(),
        }
    }

    fn reset(&self, config: &mut Config) {
        match &self.kind {
            Kind::Toggle(access) => access.reset(config),
            Kind::Text { access, .. } => access.reset(config),
            Kind::Number(number) => number.reset(config),
            Kind::Choice(choice) => choice.reset(config),
            Kind::Color(field) => field.reset(config.style_mut()),
            Kind::Components => config
                .sidebar_mut()
                .set_components(DEFAULTS.sidebar().components().to_vec()),
        }
    }

    /// The value as typed text, for the fields that are typed.
    fn typed_text(&self, config: &Config) -> Option<String> {
        match &self.kind {
            Kind::Text { access, .. } => Some(access.get(config).clone()),
            Kind::Number(number) => Some(number.text(config)),
            Kind::Toggle(_) | Kind::Choice(_) | Kind::Color(_) | Kind::Components => None,
        }
    }
}

/// A titled group of fields.
struct Section {
    title: &'static str,
    fields: Vec<Field>,
}

impl Section {
    /// Resets every field of the section.
    fn reset(&self, config: &mut Config) {
        for field in &self.fields {
            field.reset(config);
        }
    }
}

/// Every section of the settings panel, in display order.
fn sections() -> Vec<Section> {
    let mut sections = vec![
        Section {
            title: "Server",
            fields: vec![
                Field::text("Base URL", access!(shared.server.base_url)).reloading(),
                Field::text("Username", access!(shared.server.username)).reloading(),
                Field::new(
                    "Password",
                    Kind::Text {
                        access: access!(shared.server.password),
                        password: true,
                    },
                )
                .reloading(),
                Field::toggle("Transcode", access!(shared.server.transcode)).reloading(),
            ],
        },
        Section {
            title: "Layout",
            fields: vec![
                Field::choice::<AlbumArtStyle>(
                    "Album art style",
                    access!(shared.layout.shared.album_art_style),
                ),
                Field::number(
                    "Album spacing",
                    access!(shared.layout.shared.album_spacing),
                    0,
                    10,
                ),
                Field::toggle(
                    "Use terminal background",
                    access!(shared.layout.use_terminal_background),
                ),
                Field::toggle(
                    "Inline lyrics overlay",
                    access!(shared.layout.show_inline_lyrics),
                ),
                Field::number(
                    "Scroll multiplier",
                    access!(shared.layout.shared.scroll_multiplier),
                    1.0,
                    200.0,
                ),
            ],
        },
        Section {
            title: "Sidebar",
            fields: vec![
                Field::toggle(
                    "Sidebar enabled",
                    access!(shared.layout.shared.sidebar.enabled),
                ),
                Field::choice::<SidebarPosition>(
                    "Sidebar position",
                    access!(shared.layout.shared.sidebar.position),
                ),
                Field::new("Sidebar components", Kind::Components),
                Field::number(
                    "Similar songs count",
                    access!(shared.layout.shared.sidebar.similar_songs_count),
                    *SIMILAR_SONGS_COUNT.start(),
                    *SIMILAR_SONGS_COUNT.end(),
                ),
            ],
        },
        Section {
            title: "Playback",
            fields: vec![
                Field::toggle(
                    "Apply ReplayGain",
                    access!(shared.playback.apply_replaygain),
                ),
                Field::number(
                    "ReplayGain preamp (dB)",
                    access!(shared.playback.replaygain_preamp_db),
                    -12.0,
                    12.0,
                ),
            ],
        },
    ];
    // A section per style group, with a row per colour, straight from the
    // style metadata.
    sections.extend(shared_style::GROUPS.iter().map(|group| {
        Section {
            title: group.name,
            fields: group
                .fields
                .iter()
                .map(|field| Field::new(field.label, Kind::Color(field)))
                .collect(),
        }
    }));
    sections.push(Section {
        title: "App",
        fields: vec![Field::number(
            "Tick rate (ms)",
            access!(general.tick_rate_ms),
            10,
            1000,
        )],
    });
    sections
}

/// A row of the settings list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// A blank line between sections.
    Spacer,
    /// A section's title.
    Header(usize),
    /// Field `.1` of section `.0`.
    Field(usize, usize),
}

impl Row {
    fn is_selectable(self) -> bool {
        matches!(self, Row::Field(..))
    }
}

/// Which HSV component of a colour is being adjusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HsvComponent {
    H,
    S,
    V,
}

impl HsvComponent {
    const ALL: [HsvComponent; 3] = [HsvComponent::H, HsvComponent::S, HsvComponent::V];

    /// The component's index in an HSV triple.
    fn index(self) -> usize {
        self as usize
    }

    fn name(self) -> &'static str {
        match self {
            HsvComponent::H => "H",
            HsvComponent::S => "S",
            HsvComponent::V => "V",
        }
    }
}

/// The edit in progress on the selected row.
#[derive(Debug, Clone, PartialEq)]
enum Editing {
    None,
    /// Typing into a text or number field; `error` is why the last commit
    /// was refused.
    Text {
        input: TextInput,
        error: Option<InvalidNumber>,
    },
    /// Adjusting a colour.
    Color {
        component: HsvComponent,
    },
    /// Editing the component list. While an item is `armed`, moving slides
    /// it and deleting removes it.
    Components {
        selected: usize,
        armed: bool,
    },
}

/// The rows of the settings list as they were last drawn, for mapping a row
/// on screen back to the item drawn there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ListRows {
    /// The area the items were drawn into.
    area: Rect,
    /// The first item drawn.
    first: usize,
    /// The height of every item, drawn or not.
    heights: Vec<u16>,
}

impl ListRows {
    /// The item drawn at row `y`, with the line of the item that row shows.
    fn item_at(&self, y: u16) -> Option<(usize, u16)> {
        if y < self.area.y || y >= self.area.bottom() {
            return None;
        }
        let mut row = y - self.area.y;
        for (index, &height) in self.heights.iter().enumerate().skip(self.first) {
            if row < height {
                return Some((index, row));
            }
            row -= height;
        }
        None
    }
}

pub struct SettingsState {
    selected_index: usize,
    editing: Editing,
    sections: Vec<Section>,
    rows: Vec<Row>,
    /// Where the rows were last drawn, which clicks are mapped through.
    drawn: ListRows,
}

impl SettingsState {
    pub fn new() -> Self {
        let sections = sections();
        let mut rows = Vec::new();
        for (s, section) in sections.iter().enumerate() {
            if s > 0 {
                rows.push(Row::Spacer);
            }
            rows.push(Row::Header(s));
            rows.extend((0..section.fields.len()).map(|f| Row::Field(s, f)));
        }
        let mut state = Self {
            selected_index: 0,
            editing: Editing::None,
            sections,
            rows,
            drawn: ListRows::default(),
        };
        state.reset();
        state
    }

    /// Returns to the first field, with nothing being edited.
    pub fn reset(&mut self) {
        self.selected_index = self
            .rows
            .iter()
            .position(|row| row.is_selectable())
            .unwrap_or(0);
        self.editing = Editing::None;
    }

    /// The editing substate of the panel, used to pick the help bar bindings.
    pub fn edit_mode(&self) -> SettingsEditMode {
        match self.editing {
            Editing::None => SettingsEditMode::Navigating,
            Editing::Text { .. } => SettingsEditMode::TextEdit,
            Editing::Color { .. } => SettingsEditMode::HsvEdit,
            Editing::Components { armed, .. } => SettingsEditMode::ComponentList { armed },
        }
    }

    /// The selected field, with the section it is in.
    fn selected(&self) -> Option<(&Section, &Field)> {
        match self.rows.get(self.selected_index)? {
            Row::Field(s, f) => {
                let section = &self.sections[*s];
                Some((section, &section.fields[*f]))
            }
            Row::Spacer | Row::Header(_) => None,
        }
    }

    /// Moves the selection by `delta` rows, skipping rows that can't be
    /// selected, and staying put if there is no selectable row that way.
    fn move_selection(&mut self, delta: isize) {
        let mut index = self.selected_index;
        while let Some(next) = index
            .checked_add_signed(delta)
            .filter(|&i| i < self.rows.len())
        {
            index = next;
            if self.rows[index].is_selectable() {
                self.selected_index = index;
                return;
            }
        }
    }

    /// Selects the row at `index`, or the nearest selectable row below it,
    /// or else above it.
    fn select_nearest(&mut self, index: usize) {
        let selectable = |&i: &usize| self.rows[i].is_selectable();
        if let Some(i) = (index..self.rows.len())
            .find(selectable)
            .or_else(|| (0..index.min(self.rows.len())).rev().find(selectable))
        {
            self.selected_index = i;
        }
    }
}

/// Draws the settings list into `area`, keeping where each row was drawn
/// for mouse hit-testing.
pub(crate) fn draw(
    frame: &mut Frame,
    state: &mut SettingsState,
    config: &Config,
    palette: &Palette,
    area: Rect,
) {
    let block = framed_block(" Settings ", palette.colors.panels.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        state.drawn = ListRows::default();
        return;
    }

    let look = RowLook::new(palette);
    let texts: Vec<Text> = state
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let editing = (index == state.selected_index).then_some(&state.editing);
            render_row(state, *row, config, &look, editing)
        })
        .collect();
    let heights: Vec<u16> = texts
        .iter()
        .map(|text| u16::try_from(text.height()).unwrap_or(u16::MAX))
        .collect();
    let first = list_offset(&heights, state.selected_index, inner.height);

    // The selection is drawn by `render_row`, so the list is given no
    // selection: it draws from exactly the offset computed here.
    let mut list_state = ListState::default().with_offset(first);
    frame.render_stateful_widget(
        List::new(texts.into_iter().map(ListItem::new)),
        inner,
        &mut list_state,
    );

    state.drawn = ListRows {
        area: inner,
        first,
        heights,
    };
}

/// The first row to draw so that the selected row is centred where possible
/// and is always shown in full, even when rows above it span several lines.
fn list_offset(heights: &[u16], selected: usize, visible_height: u16) -> usize {
    let mut first = selected.saturating_sub(visible_height as usize / 2);
    let height_through_selected = |first: usize| -> u32 {
        heights[first..=selected.min(heights.len().saturating_sub(1))]
            .iter()
            .map(|&h| h as u32)
            .sum()
    };
    while first < selected && height_through_selected(first) > visible_height as u32 {
        first += 1;
    }
    first
}

/// The colours of the settings rows.
struct RowLook {
    highlight: Color,
    text: Color,
    dim: Color,
    header: Color,
}

impl RowLook {
    fn new(palette: &Palette) -> Self {
        let colors = &palette.colors;
        Self {
            highlight: colors.general.accent,
            text: colors.general.text,
            dim: colors.general.dim,
            header: colors.library.album,
        }
    }

    /// The highlight colour if `on`, else the text colour.
    fn highlighted(&self, on: bool) -> Style {
        Style::default().fg(if on { self.highlight } else { self.text })
    }

    /// The style of the active part of an edit (a selected item, or a
    /// component being adjusted).
    fn active(&self, on: bool, modifier: Modifier) -> Style {
        self.highlighted(on)
            .add_modifier(if on { modifier } else { Modifier::empty() })
    }
}

/// Styles `row`. `editing` is the edit in progress if the row is selected.
fn render_row(
    state: &SettingsState,
    row: Row,
    config: &Config,
    look: &RowLook,
    editing: Option<&Editing>,
) -> Text<'static> {
    let (s, f) = match row {
        Row::Spacer => return Text::from(Line::from("")),
        Row::Header(s) => {
            let section = &state.sections[s];
            let reloads = if section.fields.iter().any(|field| field.reloads) {
                " (changes reload library)"
            } else {
                ""
            };
            return Text::from(Line::from(Span::styled(
                format!("── {}{reloads} ──", section.title),
                Style::default()
                    .fg(look.header)
                    .add_modifier(Modifier::BOLD),
            )));
        }
        Row::Field(s, f) => (s, f),
    };
    let field = &state.sections[s].fields[f];
    let selected = editing.is_some();
    let label_style = look.highlighted(selected);
    let label = field.label;

    let mut lines = match (&field.kind, editing) {
        (Kind::Toggle(access), _) => {
            let check = if *access.get(config) { "[x]" } else { "[ ]" };
            vec![Line::from(Span::styled(
                format!("{check} {label}"),
                label_style,
            ))]
        }
        (_, Some(Editing::Text { input, error })) => {
            let mut spans = vec![Span::styled(format!("{label}: "), label_style)];
            spans.extend(input.spans(look.highlighted(true), look.highlighted(true)));
            if let Some(error) = error {
                spans.push(Span::styled(
                    format!(" ({error})"),
                    Style::default().fg(Color::Red),
                ));
            }
            vec![Line::from(spans)]
        }
        (Kind::Text { access, password }, _) => {
            let value = access.get(config);
            let shown = if *password {
                "*".repeat(value.chars().count())
            } else {
                value.clone()
            };
            vec![Line::from(vec![
                Span::styled(format!("{label}: "), label_style),
                Span::styled(shown, look.highlighted(false)),
            ])]
        }
        (Kind::Number(number), _) => vec![Line::from(vec![
            Span::styled(format!("{label}: "), label_style),
            Span::styled(number.text(config), look.highlighted(false)),
        ])],
        (Kind::Choice(choice), _) => vec![Line::from(Span::styled(
            format!("{label}: {}", choice.text(config)),
            label_style,
        ))],
        (Kind::Color(info), editing) => {
            let hsv = info.get(config.style());
            let mut spans = vec![
                Span::styled("\u{2588}\u{2588}", Style::default().fg(hsv_color(hsv))),
                Span::raw(" "),
            ];
            if let Some(Editing::Color { component }) = editing {
                spans.push(Span::styled(format!("{label}: "), look.highlighted(true)));
                for (i, c) in HsvComponent::ALL.into_iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::raw(" "));
                    }
                    spans.push(Span::styled(
                        format!("{}:{:.2}", c.name(), hsv[c.index()]),
                        look.active(c == *component, Modifier::BOLD | Modifier::UNDERLINED),
                    ));
                }
            } else {
                spans.push(Span::styled(
                    format!("{label}: H:{:.2} S:{:.2} V:{:.2}", hsv[0], hsv[1], hsv[2]),
                    label_style,
                ));
            }
            vec![Line::from(spans)]
        }
        (Kind::Components, editing) => {
            let components = config.sidebar().components();
            if let Some(Editing::Components {
                selected: item,
                armed,
            }) = editing
            {
                // A header line, then one line per component.
                let mut lines = vec![Line::from(Span::styled(format!("{label}:"), label_style))];
                lines.extend(components.iter().enumerate().map(|(i, component)| {
                    let is_item = i == *item;
                    let marker = match (is_item, armed) {
                        (true, true) => ">>",
                        (true, false) => "> ",
                        (false, _) => "  ",
                    };
                    Line::from(Span::styled(
                        format!("  {marker} {}", component.as_str()),
                        look.active(is_item, Modifier::BOLD),
                    ))
                }));
                lines
            } else {
                let names: Vec<&str> = components.iter().map(EnumerableEnum::as_str).collect();
                vec![Line::from(vec![
                    Span::styled(format!("{label}:"), label_style),
                    Span::styled(format!(" {}", names.join(", ")), label_style),
                ])]
            }
        }
    };

    if !field.is_default(config) {
        lines[0]
            .spans
            .push(Span::styled(" *", Style::default().fg(look.dim)));
    }
    Text::from(lines)
}

/// Handles `action` with the settings panel focused. Settings take every
/// action, so nothing falls through to the global bindings.
pub(crate) fn handle_action(app: &mut App, action: Action) -> Handled {
    match handle_key(&mut app.settings, &mut app.config, action) {
        SettingsOutcome::Close => app.set_focus(FocusedPanel::Library),
        SettingsOutcome::Open => apply(app),
    }
    Handled::Yes
}

/// Applies what the panel may have edited. Settings are saved when the
/// panel closes, but a changed server is saved at once, as it reloads the
/// library.
fn apply(app: &mut App) {
    if app.apply_config_changes() {
        app.save();
    }
}

/// Handles `action` in the settings panel, editing `config` in memory.
pub(crate) fn handle_key(
    state: &mut SettingsState,
    config: &mut Config,
    action: Action,
) -> SettingsOutcome {
    if state.editing == Editing::None {
        navigate(state, config, action)
    } else {
        edit(state, config, action)
    }
}

/// Handles `action` while no row is being edited.
fn navigate(state: &mut SettingsState, config: &mut Config, action: Action) -> SettingsOutcome {
    match action {
        Action::Back => return SettingsOutcome::Close,
        Action::MoveUp => state.move_selection(-1),
        Action::MoveDown => state.move_selection(1),
        Action::Select => return activate(state, config),
        Action::ResetField => {
            if let Some((_, field)) = state.selected() {
                field.reset(config);
            }
        }
        Action::ResetSection => {
            if let Some((section, _)) = state.selected() {
                section.reset(config);
            }
        }
        _ => {}
    }
    SettingsOutcome::Open
}

/// Activates the selected row: a toggle or choice changes at once, and the
/// other kinds start an edit.
fn activate(state: &mut SettingsState, config: &mut Config) -> SettingsOutcome {
    let Some((_, field)) = state.selected() else {
        return SettingsOutcome::Open;
    };
    let editing = match &field.kind {
        Kind::Toggle(access) => {
            let value = !*access.get(config);
            access.set(config, value);
            return SettingsOutcome::Open;
        }
        Kind::Choice(choice) => {
            choice.cycle(config);
            return SettingsOutcome::Open;
        }
        Kind::Text { .. } | Kind::Number(_) => Editing::Text {
            input: TextInput::new(field.typed_text(config).unwrap_or_default()),
            error: None,
        },
        Kind::Color(_) => Editing::Color {
            component: HsvComponent::H,
        },
        Kind::Components => Editing::Components {
            selected: 0,
            armed: false,
        },
    };
    state.editing = editing;
    SettingsOutcome::Open
}

/// Handles `action` while the selected row is being edited.
fn edit(state: &mut SettingsState, config: &mut Config, action: Action) -> SettingsOutcome {
    let SettingsState {
        selected_index,
        editing,
        sections,
        rows,
        drawn: _,
    } = state;
    let Some(Row::Field(s, f)) = rows.get(*selected_index) else {
        *editing = Editing::None;
        return SettingsOutcome::Open;
    };
    let field = &sections[*s].fields[*f];
    let ended = match (&field.kind, &mut *editing) {
        (kind, Editing::Text { input, error }) => edit_text(kind, input, error, config, action),
        (Kind::Color(info), Editing::Color { component }) => {
            edit_color(info, component, config, action)
        }
        (Kind::Components, Editing::Components { selected, armed }) => {
            edit_components(config.sidebar_mut(), selected, armed, action)
        }
        _ => true,
    };
    if ended {
        *editing = Editing::None;
    }
    SettingsOutcome::Open
}

/// Handles `action` while typing into a field of `kind`, returning whether
/// the edit ended. A number that doesn't parse is refused with an `error`,
/// and the edit stays open.
fn edit_text(
    kind: &Kind,
    input: &mut TextInput,
    error: &mut Option<InvalidNumber>,
    config: &mut Config,
    action: Action,
) -> bool {
    match action {
        Action::Back => return true,
        Action::Select => {
            let committed = match kind {
                Kind::Text { access, .. } => {
                    access.set(config, input.text().to_string());
                    Ok(())
                }
                Kind::Number(number) => number.commit(config, input.text()),
                Kind::Toggle(_) | Kind::Choice(_) | Kind::Color(_) | Kind::Components => Ok(()),
            };
            match committed {
                Ok(()) => return true,
                Err(invalid) => *error = Some(invalid),
            }
        }
        _ if input.edit(action) => *error = None,
        _ => {}
    }
    false
}

/// Handles `action` while adjusting the colour `info`, returning whether the
/// edit ended. Changes apply as they are made.
fn edit_color(
    info: &FieldInfo,
    component: &mut HsvComponent,
    config: &mut Config,
    action: Action,
) -> bool {
    let step = match action {
        Action::Back | Action::Select => return true,
        Action::MoveLeft => {
            *component = cycle(&HsvComponent::ALL, *component, Direction::Backward);
            return false;
        }
        Action::MoveRight => {
            *component = cycle(&HsvComponent::ALL, *component, Direction::Forward);
            return false;
        }
        Action::MoveUp => 0.01,
        Action::MoveDown => -0.01,
        Action::PageUp => 0.05,
        Action::PageDown => -0.05,
        _ => return false,
    };
    let value = &mut info.get_mut(config.style_mut())[component.index()];
    *value = (*value + step).clamp(0.0, 1.0);
    false
}

/// Handles `action` in the component list editor, on `sidebar`'s
/// components, returning whether the edit ended. `selected` and `armed` are
/// the editor's state.
fn edit_components(
    sidebar: &mut SidebarSettings,
    selected: &mut usize,
    armed: &mut bool,
    action: Action,
) -> bool {
    let mut components = sidebar.components().to_vec();
    let len = components.len();
    match action {
        // Esc disarms an armed item first; a second Esc ends the edit.
        Action::Back if *armed => *armed = false,
        Action::Back => return true,
        // Enter confirms the edit while armed, or arms the item.
        Action::Select if *armed => return true,
        Action::Select => *armed = true,
        Action::MoveUp if *armed => {
            if *selected > 0 && *selected < len {
                components.swap(*selected, *selected - 1);
                sidebar.set_components(components);
                *selected -= 1;
            }
        }
        Action::MoveDown if *armed => {
            if *selected + 1 < len {
                components.swap(*selected, *selected + 1);
                sidebar.set_components(components);
                *selected += 1;
            }
        }
        Action::MoveUp if len > 0 => *selected = selected.checked_sub(1).unwrap_or(len - 1),
        Action::MoveDown if len > 0 => *selected = (*selected + 1) % len,
        // Adding appends the first component not in the list, and arms it.
        Action::AddComponent => {
            if let Some(&absent) = SidebarComponent::ALL
                .iter()
                .find(|c| !components.contains(c))
            {
                components.push(absent);
                sidebar.set_components(components);
                *selected = len;
            } else {
                *selected = len.saturating_sub(1);
            }
            *armed = true;
        }
        Action::DeleteChar if *armed && *selected < len => {
            components.remove(*selected);
            *selected = (*selected).min(len.saturating_sub(2));
            sidebar.set_components(components);
            *armed = false;
        }
        _ => {}
    }
    false
}

/// Handles a press at row `y` of the settings panel as it was last drawn,
/// applying what the press edited.
pub(crate) fn press(app: &mut App, y: u16) {
    handle_mouse_click(&mut app.settings, &mut app.config, y);
    apply(app);
}

/// Handles a mouse click at row `y` of the settings list as it was last
/// drawn. Selects the clicked row and activates it (toggles bools, cycles
/// enums, enters edit mode for text).
fn handle_mouse_click(state: &mut SettingsState, config: &mut Config, y: u16) {
    let Some((clicked_index, line)) = state.drawn.item_at(y) else {
        return;
    };
    if clicked_index >= state.rows.len() {
        return;
    }

    // While the component list is being edited, its row lists the
    // components below its header; only the header line activates it.
    if matches!(state.editing, Editing::Components { .. })
        && clicked_index == state.selected_index
        && line != 0
    {
        return;
    }

    // Clicking a different row cancels an edit in progress.
    if clicked_index != state.selected_index {
        state.editing = Editing::None;
    }

    state.select_nearest(clicked_index);
    handle_key(state, config, Action::Select);
}

/// Scrolls the settings selection by `delta` rows (used for mouse wheel).
pub fn scroll_selection(state: &mut SettingsState, delta: i32) {
    for _ in 0..delta.unsigned_abs() {
        state.move_selection(delta.signum() as isize);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::test_support::test_app;

    #[test]
    fn list_rows_map_multi_line_items() {
        let rows = ListRows {
            area: Rect::new(0, 10, 20, 6),
            first: 1,
            heights: vec![1, 1, 3, 1, 1],
        };
        assert_eq!(rows.item_at(9), None);
        assert_eq!(rows.item_at(10), Some((1, 0)));
        assert_eq!(rows.item_at(11), Some((2, 0)));
        assert_eq!(rows.item_at(13), Some((2, 2)));
        assert_eq!(rows.item_at(14), Some((3, 0)));
        assert_eq!(rows.item_at(15), Some((4, 0)));
        assert_eq!(rows.item_at(16), None);
    }

    /// The index of the row labelled `label`.
    fn row_of(state: &SettingsState, label: &str) -> usize {
        state
            .rows
            .iter()
            .position(|row| match row {
                Row::Field(s, f) => state.sections[*s].fields[*f].label == label,
                _ => false,
            })
            .unwrap_or_else(|| panic!("no row labelled {label}"))
    }

    fn select(state: &mut SettingsState, label: &str) {
        state.selected_index = row_of(state, label);
    }

    fn press(state: &mut SettingsState, config: &mut Config, actions: &[Action]) {
        for &action in actions {
            let _ = handle_key(state, config, action);
        }
    }

    fn components_editor(state: &SettingsState) -> (usize, bool) {
        match state.editing {
            Editing::Components { selected, armed } => (selected, armed),
            ref other => panic!("not editing the components: {other:?}"),
        }
    }

    fn typing(text: &str) -> Vec<Action> {
        text.chars().map(Action::Char).collect()
    }

    #[test]
    fn the_offset_keeps_a_tall_selected_row_in_full() {
        // Centred where it fits.
        assert_eq!(list_offset(&[1; 20], 10, 6), 7);
        assert_eq!(list_offset(&[1; 20], 2, 6), 0);
        // A four-line row selected below the centre pushes the offset on
        // until the whole row is shown.
        let mut heights = vec![1; 20];
        heights[10] = 4;
        assert_eq!(list_offset(&heights, 10, 6), 8);
    }

    /// While the component list is being edited, its row spans several lines;
    /// a click on the row below it selects that row, not one further down.
    #[test]
    fn a_click_below_an_expanded_component_list_selects_the_row_below() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        let list_row = row_of(&state, "Sidebar components");
        state.selected_index = list_row;
        press(&mut state, &mut config, &[Action::Select]);
        assert!(matches!(state.editing, Editing::Components { .. }));

        let area = Rect::new(0, 0, 40, 30);
        let mut terminal = Terminal::new(TestBackend::new(40, 30)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut state, &config, &Palette::default(), area))
            .unwrap();
        let rows = state.drawn.clone();
        let list_height = rows.heights[list_row];
        assert!(list_height > 1, "the edited list should be expanded");

        // Lines of the expanded row other than its header do nothing.
        let header_y = rows.area.y + rows.heights[rows.first..list_row].iter().sum::<u16>();
        handle_mouse_click(&mut state, &mut config, header_y + 1);
        assert_eq!(state.selected_index, list_row);
        assert!(matches!(state.editing, Editing::Components { .. }));

        // The first line below it is the next row, which the click selects
        // (cancelling the edit).
        let below_y = header_y + list_height;
        let below = (list_row + 1..state.rows.len())
            .find(|&i| state.rows[i].is_selectable())
            .unwrap();
        handle_mouse_click(&mut state, &mut config, below_y);
        assert_eq!(state.selected_index, below);
    }

    #[test]
    fn the_component_list_is_reordered_added_to_and_removed_from() {
        use SidebarComponent::{Lyrics, Queue, SimilarSongs};
        let mut state = SettingsState::new();
        let mut config = Config::default();
        select(&mut state, "Sidebar components");
        assert_eq!(config.sidebar().components(), [Lyrics, SimilarSongs]);

        // Navigating within the list doesn't reorder it.
        press(&mut state, &mut config, &[Action::Select, Action::MoveDown]);
        assert_eq!(components_editor(&state), (1, false));
        assert_eq!(config.sidebar().components(), [Lyrics, SimilarSongs]);

        // An armed item slides.
        press(&mut state, &mut config, &[Action::Select, Action::MoveUp]);
        assert_eq!(components_editor(&state), (0, true));
        assert_eq!(config.sidebar().components(), [SimilarSongs, Lyrics]);
        press(&mut state, &mut config, &[Action::MoveDown]);
        assert_eq!(config.sidebar().components(), [Lyrics, SimilarSongs]);
        assert_eq!(components_editor(&state), (1, true));

        // Adding appends the first absent component, rebalancing the heights.
        press(&mut state, &mut config, &[Action::AddComponent]);
        assert_eq!(config.sidebar().components(), [Lyrics, SimilarSongs, Queue]);
        assert_eq!(config.sidebar().heights().len(), 3);
        assert_eq!(components_editor(&state), (2, true));

        // Esc disarms first; then an armed Enter confirms and ends the edit.
        press(&mut state, &mut config, &[Action::Back]);
        assert_eq!(components_editor(&state), (2, false));
        press(&mut state, &mut config, &[Action::Select, Action::Select]);
        assert_eq!(state.editing, Editing::None);

        // An armed item is deleted.
        press(
            &mut state,
            &mut config,
            &[
                Action::Select,
                Action::MoveDown,
                Action::MoveDown,
                Action::Select,
                Action::DeleteChar,
            ],
        );
        assert_eq!(config.sidebar().components(), [Lyrics, SimilarSongs]);
        assert_eq!(components_editor(&state), (1, false));

        // A second Esc ends the edit.
        press(&mut state, &mut config, &[Action::Back]);
        assert_eq!(state.editing, Editing::None);
    }

    #[test]
    fn a_toggle_row_toggles_its_setting() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        select(&mut state, "Sidebar enabled");
        assert!(config.sidebar().enabled);
        press(&mut state, &mut config, &[Action::Select]);
        assert!(!config.sidebar().enabled);
    }

    #[test]
    fn a_choice_row_cycles_through_the_enum() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        select(&mut state, "Sidebar position");
        assert_eq!(config.sidebar().position, SidebarPosition::Right);
        press(&mut state, &mut config, &[Action::Select]);
        assert_eq!(config.sidebar().position, SidebarPosition::Left);
        press(&mut state, &mut config, &[Action::Select]);
        assert_eq!(config.sidebar().position, SidebarPosition::Right);
    }

    #[test]
    fn a_number_row_takes_typed_numbers_within_its_range() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        select(&mut state, "Similar songs count");
        assert_eq!(config.sidebar().similar_songs_count, 20);

        press(&mut state, &mut config, &[Action::Select]);
        // The buffer starts as "20".
        press(
            &mut state,
            &mut config,
            &[Action::DeleteChar, Action::DeleteChar],
        );
        press(&mut state, &mut config, &typing("50"));
        press(&mut state, &mut config, &[Action::Select]);
        assert_eq!(config.sidebar().similar_songs_count, 50);
        assert_eq!(state.editing, Editing::None);

        // A number past the range is clamped to it.
        press(
            &mut state,
            &mut config,
            &[Action::Select, Action::Char('0')],
        );
        press(&mut state, &mut config, &[Action::Select]);
        assert_eq!(config.sidebar().similar_songs_count, 100);
    }

    /// Text that isn't a number is refused with an error, and the edit
    /// stays open with the text, rather than being silently dropped.
    #[test]
    fn an_invalid_number_shows_an_error() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        select(&mut state, "Album spacing");
        press(
            &mut state,
            &mut config,
            &[Action::Select, Action::DeleteChar],
        );
        press(&mut state, &mut config, &typing("lots"));
        press(&mut state, &mut config, &[Action::Select]);

        assert_eq!(config.shared_layout().album_spacing, 1);
        let Editing::Text { input, error } = &state.editing else {
            panic!("the edit should stay open");
        };
        assert_eq!(input.text(), "lots");
        let error = error
            .as_ref()
            .expect("an error should be shown")
            .to_string();
        assert_eq!(error, "enter a number from 0 to 10");

        // The error is drawn beside the text.
        let area = Rect::new(0, 0, 60, 60);
        let mut terminal = Terminal::new(TestBackend::new(60, 60)).unwrap();
        terminal
            .draw(|frame| {
                draw(frame, &mut state, &config, &Palette::default(), area);
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains(&error), "{screen}");

        // Typing clears the error; a valid number is then taken.
        press(&mut state, &mut config, &typing("x"));
        assert!(matches!(&state.editing, Editing::Text { error: None, .. }));
        press(&mut state, &mut config, &[Action::DeleteChar]);
        press(&mut state, &mut config, &[Action::DeleteChar]);
        press(&mut state, &mut config, &[Action::DeleteChar]);
        press(&mut state, &mut config, &[Action::DeleteChar]);
        press(&mut state, &mut config, &[Action::DeleteChar]);
        press(&mut state, &mut config, &typing("3"));
        press(&mut state, &mut config, &[Action::Select]);
        assert_eq!(config.shared_layout().album_spacing, 3);
    }

    /// A section's reset resets the fields shown in it and nothing else: a
    /// layout reset leaves the sidebar and the panel widths alone, and a
    /// colour group's reset leaves the other groups alone.
    #[test]
    fn a_section_reset_only_resets_its_section() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        config.shared_layout_mut().album_spacing = 4;
        config.layout_mut().show_inline_lyrics = true;
        config.layout_mut().sidebar_width = 50;
        config.layout_mut().settings_sidebar_width = 60;
        config.sidebar_mut().enabled = false;
        config
            .sidebar_mut()
            .set_components(vec![SidebarComponent::Queue]);
        config.style_mut().library.album = [0.1, 0.2, 0.3];
        config.style_mut().panels.border = [0.4, 0.5, 0.6];

        select(&mut state, "Album spacing");
        press(&mut state, &mut config, &[Action::ResetSection]);
        assert_eq!(config.shared_layout().album_spacing, 1);
        assert!(!config.layout().show_inline_lyrics);
        assert_eq!(config.layout().sidebar_width, 50);
        assert_eq!(config.layout().settings_sidebar_width, 60);
        assert!(!config.sidebar().enabled);
        assert_eq!(config.sidebar().components(), [SidebarComponent::Queue]);

        // The library colours, of which "Album" is the first.
        let album = state
            .rows
            .iter()
            .position(|row| match row {
                Row::Field(s, f) => {
                    state.sections[*s].title == "Library"
                        && state.sections[*s].fields[*f].label == "Album"
                }
                _ => false,
            })
            .unwrap();
        state.selected_index = album;
        press(&mut state, &mut config, &[Action::ResetSection]);
        assert_eq!(config.style().library, Default::default());
        assert_eq!(config.style().panels.border, [0.4, 0.5, 0.6]);
    }

    #[test]
    fn a_field_reset_restores_its_default() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        config.shared.server.username = "someone".into();
        select(&mut state, "Username");
        press(&mut state, &mut config, &[Action::ResetField]);
        assert_eq!(
            config.shared.server.username,
            Config::default().shared.server.username
        );
    }

    /// Only a real change to the server reloads the library (which leaves
    /// it unloaded until the new server answers): committing a server field
    /// without editing it doesn't.
    #[test]
    fn only_a_changed_server_reloads_the_library() {
        let mut app = test_app();
        app.set_focus(FocusedPanel::Settings);
        select(&mut app.settings, "Username");
        for action in [Action::Select, Action::Select] {
            handle_action(&mut app, action);
        }
        assert!(app.logic.is_library_loaded());

        for action in [Action::Select, Action::Char('x'), Action::Select] {
            handle_action(&mut app, action);
        }
        assert!(!app.logic.is_library_loaded());
        // The new server is saved at once.
        let saved: Config = blackbird_shared::config::load_from(app.config_path()).unwrap();
        assert_eq!(
            saved.shared.server.username,
            app.config.shared.server.username
        );
    }

    /// A password is masked with one asterisk per character, however many
    /// bytes it takes.
    #[test]
    fn a_password_is_masked_by_characters() {
        let state = SettingsState::new();
        let mut config = Config::default();
        config.shared.server.password = "pässwörd".into();
        let row = row_of(&state, "Password");
        let text = render_row(
            &state,
            state.rows[row],
            &config,
            &RowLook::new(&Palette::default()),
            None,
        );
        let line: String = text.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(line.starts_with("Password: ********"), "{line}");
        assert!(!line.contains("*********"), "{line}");
    }

    #[test]
    fn colour_components_are_adjusted_in_turn() {
        let mut state = SettingsState::new();
        let mut config = Config::default();
        select(&mut state, "Background");
        let before = config.style().general.background;
        press(
            &mut state,
            &mut config,
            &[Action::Select, Action::MoveRight, Action::PageUp],
        );
        let after = config.style().general.background;
        assert_eq!(after[0], before[0]);
        assert!((after[1] - (before[1] + 0.05)).abs() < 1e-6);
        // Left from the first component wraps to the last.
        press(
            &mut state,
            &mut config,
            &[Action::MoveLeft, Action::MoveLeft, Action::MoveDown],
        );
        assert!((config.style().general.background[2] - (before[2] - 0.01).max(0.0)).abs() < 1e-6);
    }

    /// Sections are separated by exactly one blank row.
    #[test]
    fn sections_are_separated_by_one_spacer() {
        let state = SettingsState::new();
        for pair in state.rows.windows(2) {
            assert!(pair != [Row::Spacer, Row::Spacer]);
        }
        assert!(matches!(state.rows[0], Row::Header(0)));
    }
}
