//! Shared editing sessions: the panes of a session, the people in it, and
//! the evaluations they send, over a collaboration protocol.
//!
//! Studio talks to a [`Session`] and picks a [`CollabProtocol`] by the id
//! the settings keep. A relay server is the one protocol today. A
//! server is data: each entry in the settings names one, such as Flok's
//! public server. Another protocol is a new module with its own `CollabProtocol`
//! and `Session`, added to [`PROTOCOLS`], and nothing else in Studio
//! changes.

pub mod diff;
mod relay;

/// Which language subset a shared session allows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CollabDialect {
    /// Pure Web-Strudel compatibility: Rustel-only calls are refused and dimmed.
    #[default]
    Strudel,
    /// Full Rustel feature set.
    Rustel,
}

impl CollabDialect {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Strudel => "strudel",
            Self::Rustel => "rustel",
        }
    }

    /// The subset a label names, as [`Self::label`] writes it.
    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Strudel, Self::Rustel]
            .into_iter()
            .find(|subset| subset.label().eq_ignore_ascii_case(label))
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Strudel => Self::Rustel,
            Self::Rustel => Self::Strudel,
        }
    }

    pub const fn enforces_web_strudel(self) -> bool {
        matches!(self, Self::Strudel)
    }

    /// Cap `self` to at most `max`: a `Strudel` ceiling never widens to `Rustel`.
    pub const fn clamp(self, max: Self) -> Self {
        match max {
            Self::Strudel => Self::Strudel,
            Self::Rustel => self,
        }
    }
}

/// Centralized capability policy for a scene, derived from whether it is in a
/// shared session and which dialect subset that session enforces.
///
/// One owner answers every room and dialect question across menus, keys,
/// evaluation, linting, and reference panels so rules cannot drift apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SceneCapabilities {
    /// The scene belongs to the set of a live shared session.
    pub in_room: bool,
    /// Enforce strict compatibility with the Strudel web page.
    pub web_strudel_subset: bool,
    /// Allow auto-evaluate on typing pause.
    pub allow_auto_evaluate: bool,
    /// Whose text the scene's evaluations run. Every room scene's text is
    /// [`rustel_runtime::ScoreOrigin::Shared`], whatever the dialect: anyone
    /// in the room can write it.
    pub origin: rustel_runtime::ScoreOrigin,
}

impl SceneCapabilities {
    /// Normal local scene: full Rustel features, the performer's own text.
    pub const FULL: Self = Self {
        in_room: false,
        web_strudel_subset: false,
        allow_auto_evaluate: true,
        origin: rustel_runtime::ScoreOrigin::Own,
    };

    /// Shared collaboration scene with the given dialect subset.
    pub const fn for_room(dialect: CollabDialect) -> Self {
        Self {
            in_room: true,
            web_strudel_subset: dialect.enforces_web_strudel(),
            allow_auto_evaluate: false,
            origin: rustel_runtime::ScoreOrigin::Shared,
        }
    }

    /// Whether `action` runs here, else the one line that says why not.
    pub const fn allows(self, action: LocalOnly) -> Result<(), &'static str> {
        if self.in_room {
            Err(action.refusal())
        } else {
            Ok(())
        }
    }
}

/// What a set of your own does that a shared session's set does not. Each
/// brings files in that the others do not have, sends the session's scores
/// out, or changes what a pane is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalOnly {
    RecordSample,
    /// Samples or scores from files: a drop, an import, a sample source.
    ImportFiles,
    /// Open, make or switch to another set.
    SwitchSet,
    /// Open, replay or start a session tape.
    Tapes,
    Export,
    LearnPad,
    /// Rewind on play, Rewind update.
    Rewind,
    SceneLanguage,
    RenameScene,
    DuplicateScene,
    CloseScene,
    Prebakes,
}

impl LocalOnly {
    const fn refusal(self) -> &'static str {
        match self {
            Self::RecordSample => "recording a sample is off in a shared session",
            Self::ImportFiles => "importing is off in a shared session: paste code into a pane",
            Self::SwitchSet => "leave the shared session to open another set",
            Self::Tapes => "session tapes are off in a shared session",
            Self::Export => "export is off in a shared session",
            Self::LearnPad => "MIDI pads are off in a shared session",
            Self::Rewind => "rewind is off in a shared session",
            Self::SceneLanguage => "a pane plays the language the session gives it",
            Self::RenameScene => "a pane keeps its name in a shared session",
            Self::DuplicateScene => "New scene adds a pane in a shared session",
            Self::CloseScene => "a pane's tab stays open in a shared session",
            Self::Prebakes => "prebakes are off in a shared session: the others do not have them",
        }
    }
}

/// One replacement in editor bytes. Edits come in order: each one's offset
/// is in the text left by the edit before it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ByteEdit {
    pub at: usize,
    pub delete: usize,
    pub insert: String,
}

/// Someone else in the session, with their caret in editor bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub client: u64,
    pub name: String,
    /// `#rrggbb`.
    pub colour: String,
    /// The pane their caret is in, if Studio can place it.
    pub pane: Option<String>,
    /// `anchor..head` in that pane's editor bytes; `None` while their
    /// caret is elsewhere, or hidden.
    pub caret: Option<(usize, usize)>,
}

/// Where the connection stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CollabStatus {
    Connecting,
    Connected,
    Reconnecting(String),
}

/// What changed since the last poll.
#[derive(Debug)]
pub enum CollabEvent {
    Status(CollabStatus),
    /// The session's document arrived. Its panes follow as
    /// [`CollabEvent::PaneAdded`]. `focus` is the pane a link named.
    Joined {
        focus: Option<String>,
    },
    /// A pane appeared, with its whole text. `language` is what Studio
    /// plays it in, or `None` when Studio does not play `kind`, the
    /// protocol's name for what the pane holds.
    PaneAdded {
        pane: String,
        kind: String,
        language: Option<rustel_transpiler::Language>,
        text: String,
    },
    /// What a pane holds changed.
    PaneRetargeted {
        pane: String,
        kind: String,
        language: Option<rustel_transpiler::Language>,
    },
    PaneRemoved {
        pane: String,
    },
    /// Text other people typed in a pane.
    Edits {
        pane: String,
        edits: Vec<ByteEdit>,
    },
    /// The session cannot continue (for example, an oversized document): the
    /// reason, for the status line. Studio leaves the session.
    Refused(String),
    /// The session's language subset changed.
    Subset(CollabDialect),
    /// Someone came, left, or moved their caret.
    Peers,
    /// Someone evaluated a pane's text.
    Evaluated {
        pane: String,
        user: String,
        body: String,
    },
}

/// A collaboration protocol Studio can host and join sessions on.
pub trait CollabProtocol: Sync {
    /// The settings' key for it.
    fn id(&self) -> &'static str;
    /// The protocol's name, where a person picks one.
    fn name(&self) -> &'static str;
    /// The most panes a session of this protocol holds.
    fn max_panes(&self) -> usize;
    /// Where a new pane belongs among the others. By default panes stay in arrival order.
    fn pane_order(&self, _left: &str, _right: &str) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
    /// A room name nobody else is likely to have picked.
    fn new_room(&self) -> String;
    /// Whether `room`, a name or a link, names a room on `server`.
    fn check(&self, server: &str, room: &str) -> Result<(), String>;
    /// Whether a session can play `language`, else why not.
    fn plays(&self, language: rustel_transpiler::Language) -> Result<(), String>;
    /// Join `room`, a name or a link to it, on `server` as `name`. A host
    /// passes `start`: what a session with no pane yet starts with.
    /// `max_dialect` caps the subset the session may ever use.
    fn join_with_dialect(
        &self,
        server: &str,
        room: &str,
        start: Option<NewSession>,
        max_dialect: CollabDialect,
        name: String,
    ) -> Result<Box<dyn Session>, String>;

    /// Join `room`, a name or a link to it, on `server` as `name`. A host
    /// passes `start`: what a session with no pane yet starts with.
    fn join(
        &self,
        server: &str,
        room: &str,
        start: Option<NewSession>,
        name: String,
    ) -> Result<Box<dyn Session>, String> {
        let max_dialect = start.map_or(CollabDialect::Rustel, |session| session.subset);
        self.join_with_dialect(server, room, start, max_dialect, name)
    }
}

/// What a session that this Studio hosts starts as. Everyone who joins it
/// takes the subset from the session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NewSession {
    pub language: rustel_transpiler::Language,
    pub subset: CollabDialect,
}

/// This Studio's place in a session, with every pane of it.
pub trait Session {
    /// Take what the network brought. Never waits.
    fn poll(&mut self) -> Vec<CollabEvent>;
    /// Pane `pane`'s text, after this person changed it.
    fn push_text(&mut self, pane: &str, text: &str);
    /// This person's caret, in pane `pane`'s editor bytes.
    fn push_caret(&mut self, pane: &str, anchor: usize, head: usize);
    /// Undo this person's own last edit in `pane`; `None` for a pane the
    /// session does not have.
    fn undo(&mut self, pane: &str) -> Option<Vec<ByteEdit>>;
    fn redo(&mut self, pane: &str) -> Option<Vec<ByteEdit>>;
    /// Add a pane that plays `language`, for everyone. It arrives as
    /// [`CollabEvent::PaneAdded`].
    fn add_pane(&mut self, language: rustel_transpiler::Language) -> Result<(), String>;
    /// Whether [`Session::remove_pane`] would remove `pane`, else why not.
    fn removable(&self, pane: &str) -> Result<(), String>;
    /// Remove `pane` and its text for everyone, or say why not.
    fn remove_pane(&mut self, pane: &str) -> Result<(), String>;
    /// Ask everyone in the session to play `body` in `pane`. Returns `true`
    /// when the message was queued for delivery.
    fn publish_evaluation(&mut self, pane: &str, body: &str) -> bool;
    /// Say goodbye and close the connection.
    fn leave(self: Box<Self>);
    fn status(&self) -> &CollabStatus;
    /// Whether the session's document has arrived.
    fn is_joined(&self) -> bool;
    /// The session's subset, read each time: the host's choice can arrive
    /// after its panes.
    fn subset(&self) -> CollabDialect;
    fn peers(&self) -> &[Peer];
    /// This person's name and `#rrggbb` colour as the others see them.
    fn me(&self) -> (&str, &str);
    /// The room's name.
    fn room(&self) -> &str;
    /// Where others join: a page to open, else the address to type.
    fn link(&self) -> &str;
    /// Pane `pane`'s text as the session has it, to start over from when
    /// an edit from it could not be placed.
    fn text(&self, pane: &str) -> Option<&str>;
    /// Facts only this protocol has, for the session panel.
    fn details(&self) -> Vec<(&'static str, String)>;
}

/// Every protocol Studio can join, the default first.
pub const PROTOCOLS: &[&dyn CollabProtocol] = &[&relay::Relay];

/// The protocol the settings name, or the default for a name no build has.
pub fn protocol(id: &str) -> &'static dyn CollabProtocol {
    PROTOCOLS
        .iter()
        .copied()
        .find(|protocol| protocol.id() == id)
        .unwrap_or(PROTOCOLS[0])
}

/// Eight random hex digits: enough to keep two new rooms apart. A room
/// name is not a secret, since anyone who has the link can join.
pub(crate) fn room_suffix() -> String {
    let mut bytes = [0u8; 4];
    // Without the system's randomness the clock still tells rooms apart.
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        bytes = nanos.to_le_bytes();
    }
    format!("{:08x}", u32::from_le_bytes(bytes))
}
