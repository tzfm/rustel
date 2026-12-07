//! Linux OS sidebar places: desktop detection (`XDG_CURRENT_DESKTOP`),
//! GNOME/GTK/XFCE/Cinnamon bookmarks, KDE Plasma Dolphin places (`user-places.xbel`),
//! XDG `user-dirs.dirs`, and `/proc/self/mountinfo` volumes.

use std::path::{Path, PathBuf};

use super::linux_parsers::{
    parse_gtk_bookmarks, parse_kde_xbel, parse_linux_mountinfo, parse_xdg_user_dirs,
};
use super::{PlaceIcon, PlaceItem, PlaceSection, home_dir, read_bounded};

pub(super) fn detect_desktop_label() -> Option<String> {
    let raw = std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("DESKTOP_SESSION"))
        .ok()?;
    let lower = raw.to_ascii_lowercase();
    if lower.contains("kde") || lower.contains("plasma") {
        Some("KDE".to_owned())
    } else if lower.contains("gnome") || lower.contains("ubuntu") {
        Some("GNOME".to_owned())
    } else if lower.contains("xfce") {
        Some("XFCE".to_owned())
    } else if lower.contains("cinnamon") {
        Some("Cinnamon".to_owned())
    } else if lower.contains("mate") {
        Some("MATE".to_owned())
    } else if lower.contains("hyprland") {
        Some("Hyprland".to_owned())
    } else if lower.contains("sway") {
        Some("Sway".to_owned())
    } else if lower.contains("cosmic") {
        Some("COSMIC".to_owned())
    } else {
        raw.split(':')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

pub(super) fn discover() -> Vec<PlaceItem> {
    let mut items = Vec::new();
    let Some(home) = home_dir() else {
        return items;
    };

    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));

    let is_kde = std::env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .is_some_and(|v| v.to_ascii_lowercase().contains("kde"));

    // 1. User-pinned sidebar favorites (prioritize KDE XBEL on Plasma, GTK bookmarks elsewhere,
    //    falling back gracefully so WM users like Hyprland/Sway pick up whichever file exists).
    let read_gtk = || -> Vec<PlaceItem> {
        let mut out = Vec::new();
        for path in [
            config_dir.join("gtk-3.0/bookmarks"),
            home.join(".gtk-bookmarks"),
        ] {
            if let Ok(bytes) = read_bounded(&path, 64 * 1024)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                for p in parse_gtk_bookmarks(text) {
                    out.push(PlaceItem::new(
                        p.label,
                        p.path,
                        PlaceSection::Favorites,
                        PlaceIcon::Pin,
                    ));
                }
                if !out.is_empty() {
                    break;
                }
            }
        }
        out
    };

    let read_kde = || -> Vec<PlaceItem> {
        let mut out = Vec::new();
        let xbel = data_dir.join("user-places.xbel");
        if let Ok(bytes) = read_bounded(&xbel, 256 * 1024)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            for p in parse_kde_xbel(text) {
                out.push(PlaceItem::new(
                    p.label,
                    p.path,
                    PlaceSection::Favorites,
                    PlaceIcon::Pin,
                ));
            }
        }
        out
    };

    if is_kde {
        items.extend(read_kde());
        items.extend(read_gtk());
    } else {
        items.extend(read_gtk());
        items.extend(read_kde());
    }

    // 2. Standard XDG directories.
    items.push(PlaceItem::new(
        "Home",
        home.clone(),
        PlaceSection::Standard,
        PlaceIcon::Home,
    ));

    let mut xdg_found = false;
    if let Ok(bytes) = read_bounded(&config_dir.join("user-dirs.dirs"), 64 * 1024)
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        for p in parse_xdg_user_dirs(text, &home) {
            xdg_found = true;
            let icon = if p.label == "Music" {
                PlaceIcon::Audio
            } else {
                PlaceIcon::Folder
            };
            items.push(PlaceItem::new(
                p.label,
                p.path,
                PlaceSection::Standard,
                icon,
            ));
        }
    }
    if !xdg_found {
        for (name, icon) in [
            ("Desktop", PlaceIcon::Folder),
            ("Documents", PlaceIcon::Folder),
            ("Downloads", PlaceIcon::Folder),
            ("Music", PlaceIcon::Audio),
        ] {
            items.push(PlaceItem::new(
                name,
                home.join(name),
                PlaceSection::Standard,
                icon,
            ));
        }
    }

    // 3. Mounted drives / media volumes.
    items.push(PlaceItem::new(
        "/",
        PathBuf::from("/"),
        PlaceSection::Drives,
        PlaceIcon::Drive,
    ));
    let user = std::env::var("USER").ok();
    let mut found_mounts = false;
    if let Ok(bytes) = read_bounded(Path::new("/proc/self/mountinfo"), 128 * 1024)
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        for m in parse_linux_mountinfo(text, user.as_deref()) {
            found_mounts = true;
            let icon = if m.is_network {
                PlaceIcon::Network
            } else {
                PlaceIcon::Drive
            };
            let mut item = PlaceItem::new(m.label, m.path, PlaceSection::Drives, icon);
            if m.is_network {
                item = item.lazy();
            }
            items.push(item);
        }
    }
    if !found_mounts {
        let mut fallback_roots: Vec<PathBuf> = vec![PathBuf::from("/mnt")];
        if let Some(u) = &user {
            fallback_roots.push(PathBuf::from("/run/media").join(u));
            fallback_roots.push(PathBuf::from("/media").join(u));
        }
        for root in fallback_roots {
            if let Ok(read) = std::fs::read_dir(&root) {
                for entry in read.take(32).flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        let label = entry.file_name().to_string_lossy().into_owned();
                        items.push(PlaceItem::new(
                            label,
                            p,
                            PlaceSection::Drives,
                            PlaceIcon::Drive,
                        ));
                    }
                }
            }
        }
    }

    items
}
