//! macOS OS sidebar places: Finder Favorites (`.sfl4`/`.sfl3`/`.sfl2`), standard
//! folders, and mounted `/Volumes`.

use std::path::{Path, PathBuf};

use super::mac_sfl::{MAX_SFL_BYTES, parse_finder_favorites};
use super::{PlaceIcon, PlaceItem, PlaceSection, home_dir, read_bounded};

pub(super) fn discover() -> Vec<PlaceItem> {
    let mut items = Vec::new();

    if let Some(home) = home_dir() {
        // 1. User-pinned Finder Sidebar Favorites (newest format first; silent on TCC denial).
        let shared = home
            .join("Library")
            .join("Application Support")
            .join("com.apple.sharedfilelist");
        for ext in ["sfl4", "sfl3", "sfl2"] {
            let candidate = shared.join(format!("com.apple.LSSharedFileList.FavoriteItems.{ext}"));
            if let Ok(bytes) = read_bounded(&candidate, MAX_SFL_BYTES) {
                let favs = parse_finder_favorites(&bytes);
                if !favs.is_empty() {
                    for fav in favs {
                        items.push(PlaceItem::new(
                            fav.label,
                            fav.path,
                            PlaceSection::Favorites,
                            PlaceIcon::Pin,
                        ));
                    }
                    break;
                }
            }
        }

        // 2. Standard macOS folders.
        items.push(PlaceItem::new(
            "Home",
            home.clone(),
            PlaceSection::Standard,
            PlaceIcon::Home,
        ));
        for (name, icon) in [
            ("Desktop", PlaceIcon::Folder),
            ("Documents", PlaceIcon::Folder),
            ("Downloads", PlaceIcon::Folder),
            ("Music", PlaceIcon::Audio),
            ("Pictures", PlaceIcon::Folder),
            ("Movies", PlaceIcon::Folder),
        ] {
            items.push(PlaceItem::new(
                name,
                home.join(name),
                PlaceSection::Standard,
                icon,
            ));
        }
    }

    // 3. Mounted volumes under `/Volumes` plus root `/`.
    items.push(PlaceItem::new(
        "/",
        PathBuf::from("/"),
        PlaceSection::Drives,
        PlaceIcon::Drive,
    ));
    if let Ok(read) = std::fs::read_dir(Path::new("/Volumes")) {
        for entry in read.take(64).flatten() {
            let path = entry.path();
            // Skip symlink pointing to `/` (e.g., Macintosh HD).
            if std::fs::read_link(&path).is_ok_and(|target| target == Path::new("/")) {
                continue;
            }
            let label = entry.file_name().to_string_lossy().into_owned();
            items.push(PlaceItem::new(
                label,
                path,
                PlaceSection::Drives,
                PlaceIcon::Drive,
            ));
        }
    }

    items
}
