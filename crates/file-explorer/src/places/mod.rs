//! Cross-platform sidebar places: app-pinned places, OS user favorites
//! (Windows Explorer Quick Access, macOS Finder Favorites, Linux GNOME/GTK &
//! KDE Plasma Dolphin Places), standard folders, and mounted drives/volumes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub mod linux_parsers;
pub mod mac_sfl;
pub mod win_cfb_lnk;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// Visual grouping in the left sidebar.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PlaceSection {
    /// Application-defined destinations (always at the top: Sets, Samples, VST3, Recent).
    PinnedApp,
    /// User-pinned OS sidebar favorites (Windows Quick Access, Finder Favorites, GTK/KDE Places).
    Favorites,
    /// Standard OS user directories (Home, Desktop, Documents, Downloads, Music).
    Standard,
    /// Mounted drives, partitions, and external/network volumes.
    Drives,
}

impl PlaceSection {
    pub fn header(self, env_label: Option<&str>) -> String {
        match self {
            Self::PinnedApp => "RUSTEL".to_owned(),
            Self::Favorites => match env_label {
                Some(label) => format!("PINNED ({label})"),
                None => "PINNED".to_owned(),
            },
            Self::Standard => "FOLDERS".to_owned(),
            Self::Drives => {
                if cfg!(windows) {
                    "DRIVES".to_owned()
                } else if cfg!(target_os = "macos") {
                    "VOLUMES".to_owned()
                } else {
                    "MOUNTS".to_owned()
                }
            }
        }
    }
}

/// Compact monospace glyph category for sidebar items.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceIcon {
    Set,
    Audio,
    Plugin,
    Recent,
    Home,
    Folder,
    Pin,
    Drive,
    Network,
}

impl PlaceIcon {
    pub const fn glyph(self) -> &'static str {
        self.glyph_for(true)
    }

    pub const fn glyph_for(self, unicode: bool) -> &'static str {
        if unicode {
            match self {
                Self::Set => "◆",
                Self::Audio => "♪",
                Self::Plugin => "◈",
                Self::Recent => "◷",
                Self::Home => "⌂",
                Self::Folder => "▸",
                Self::Pin => "◎",
                Self::Drive => "■",
                Self::Network => "↔",
            }
        } else {
            match self {
                Self::Set => "*",
                Self::Audio => "~",
                Self::Plugin => "+",
                Self::Recent => "@",
                Self::Home => "~",
                Self::Folder => ">",
                Self::Pin => "*",
                Self::Drive => "#",
                Self::Network => "=",
            }
        }
    }
}

/// One clickable / jumpable entry in the left sidebar.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaceItem {
    pub label: String,
    pub path: PathBuf,
    pub section: PlaceSection,
    pub icon: PlaceIcon,
    /// When true (network shares, removable media), skip upfront `stat()` during discovery
    /// so offline mounts can never stall the UI.
    pub lazy_verify: bool,
}

impl PlaceItem {
    pub fn new(
        label: impl Into<String>,
        path: PathBuf,
        section: PlaceSection,
        icon: PlaceIcon,
    ) -> Self {
        Self {
            label: label.into(),
            path,
            section,
            icon,
            lazy_verify: false,
        }
    }

    pub fn lazy(mut self) -> Self {
        self.lazy_verify = true;
        self
    }
}

/// Open-closed hook for hosts (such as `rustel-studio`) to contribute custom sidebar places.
pub trait PlaceProvider: Send + Sync {
    fn places(&self) -> Vec<PlaceItem>;
}

/// Snapshot of discovered places plus the detected OS/desktop environment label.
#[derive(Clone, Debug, Default)]
pub struct DiscoveredPlaces {
    pub env_label: Option<String>,
    pub items: Vec<PlaceItem>,
}

/// Detect the active OS / Linux desktop environment for display & parser prioritization.
pub fn detected_environment() -> Option<String> {
    #[cfg(windows)]
    {
        Some("Explorer".to_owned())
    }
    #[cfg(target_os = "macos")]
    {
        Some("Finder".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        linux::detect_desktop_label()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Collect app places + OS sidebar places, deduplicating by normalized path while
/// keeping earlier/higher-priority sections (app > favorites > standard > drives).
pub fn collect_places(
    app_provider: Option<&dyn PlaceProvider>,
    include_os: bool,
) -> DiscoveredPlaces {
    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_dedup = |item: PlaceItem| {
        if item.path.as_os_str().is_empty() {
            return;
        }
        if !item.lazy_verify && !item.path.is_dir() {
            return;
        }
        let key = dedup_key(&item.path);
        // App places are always kept (even if an OS standard folder has the same path,
        // the OS duplicate will be skipped later).
        if seen.insert(key) {
            items.push(item);
        }
    };

    if let Some(provider) = app_provider {
        for item in provider.places() {
            push_dedup(item);
        }
    }

    let env_label = if include_os {
        for item in discover_os_places() {
            push_dedup(item);
        }
        detected_environment()
    } else {
        None
    };

    // Ensure at least home or current directory exists as a fallback.
    drop(push_dedup);
    if items.is_empty()
        && let Some(home) = home_dir()
        && home.is_dir()
    {
        items.push(PlaceItem::new(
            "Home",
            home,
            PlaceSection::Standard,
            PlaceIcon::Home,
        ));
    }

    DiscoveredPlaces { env_label, items }
}

/// Fast, synchronous home-directory lookup (env-based, zero external deps).
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                let mut combined = drive;
                combined.push(path);
                Some(PathBuf::from(combined))
            })
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Expand a leading `~` or `~/` (or `~\` on Windows) to the user's home directory.
pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(home) = home_dir() {
        if trimmed == "~" {
            return home;
        }
        if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix("~\\"))
        {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn dedup_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut norm = if cfg!(windows) {
        text.replace('/', "\\").to_ascii_lowercase()
    } else {
        text.into_owned()
    };
    while norm.len() > 1 && (norm.ends_with('/') || norm.ends_with('\\')) {
        // Keep Windows drive root `c:\` intact.
        let bytes = norm.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            break;
        }
        norm.pop();
    }
    norm
}

fn discover_os_places() -> Vec<PlaceItem> {
    #[cfg(windows)]
    {
        windows::discover()
    }
    #[cfg(target_os = "macos")]
    {
        macos::discover()
    }
    #[cfg(target_os = "linux")]
    {
        linux::discover()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let mut out = Vec::new();
        if let Some(home) = home_dir() {
            out.push(PlaceItem::new(
                "Home",
                home,
                PlaceSection::Standard,
                PlaceIcon::Home,
            ));
        }
        out
    }
}

/// Read at most `max_bytes` from a file without ever allocating unbounded memory.
pub(crate) fn read_bounded(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let cap = file
        .metadata()
        .ok()
        .and_then(|m| usize::try_from(m.len()).ok())
        .map_or(4096, |len| len.min(max_bytes));
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes as u64).read_to_end(&mut buf)?;
    Ok(buf)
}
