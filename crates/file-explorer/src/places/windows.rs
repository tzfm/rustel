//! Windows OS sidebar places: Quick Access pins, Known Folders, and Logical Drives.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_Videos, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::win_cfb_lnk::{MAX_CFB_BYTES, parse_quick_access_pins};
use super::{PlaceIcon, PlaceItem, PlaceSection, home_dir, read_bounded};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

pub(super) fn discover() -> Vec<PlaceItem> {
    let mut items = Vec::new();

    // 1. User-pinned Windows Explorer Quick Access folders.
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let qa_path = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Recent")
            .join("AutomaticDestinations")
            .join("f01b4d95cf55d32a.automaticDestinations-ms");
        if let Ok(bytes) = read_bounded(&qa_path, MAX_CFB_BYTES) {
            for pin in parse_quick_access_pins(&bytes) {
                let icon = if pin.is_network {
                    PlaceIcon::Network
                } else {
                    PlaceIcon::Pin
                };
                let mut item = PlaceItem::new(pin.label, pin.path, PlaceSection::Favorites, icon);
                if pin.is_network {
                    item = item.lazy();
                }
                items.push(item);
            }
        }
    }

    // 2. Standard Windows Known Folders.
    let known: [(&str, &GUID, PlaceIcon); 7] = [
        ("Home", &FOLDERID_Profile, PlaceIcon::Home),
        ("Desktop", &FOLDERID_Desktop, PlaceIcon::Folder),
        ("Documents", &FOLDERID_Documents, PlaceIcon::Folder),
        ("Downloads", &FOLDERID_Downloads, PlaceIcon::Folder),
        ("Music", &FOLDERID_Music, PlaceIcon::Audio),
        ("Pictures", &FOLDERID_Pictures, PlaceIcon::Folder),
        ("Videos", &FOLDERID_Videos, PlaceIcon::Folder),
    ];

    let mut found_standard = false;
    for (label, folder_id, icon) in known {
        if let Some(path) = known_folder_path(folder_id) {
            found_standard = true;
            items.push(PlaceItem::new(label, path, PlaceSection::Standard, icon));
        }
    }

    if !found_standard && let Some(home) = home_dir() {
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
        ] {
            items.push(PlaceItem::new(
                name,
                home.join(name),
                PlaceSection::Standard,
                icon,
            ));
        }
    }

    // 3. Logical drives (hang-safe: never probe disconnected network/removable media).
    items.extend(discover_drives());
    items
}

fn known_folder_path(folder_id: &GUID) -> Option<PathBuf> {
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `folder_id` points to a static GUID; `raw` is an out-pointer allocated
    // by Shell32 and freed below with `CoTaskMemFree` regardless of contents.
    let hr = unsafe {
        SHGetKnownFolderPath(
            folder_id,
            KF_FLAG_DONT_VERIFY as u32,
            std::ptr::null_mut(),
            &mut raw,
        )
    };
    if raw.is_null() {
        return None;
    }
    let result = if hr >= 0 {
        // SAFETY: `raw` is a valid NUL-terminated UTF-16 string returned by SHGetKnownFolderPath.
        let mut len = 0usize;
        unsafe {
            while *raw.add(len) != 0 && len < 32_768 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(raw, len);
            Some(PathBuf::from(OsString::from_wide(slice)))
        }
    } else {
        None
    };
    // SAFETY: Matches `SHGetKnownFolderPath`'s documented allocator contract.
    unsafe {
        CoTaskMemFree(raw.cast());
    }
    result
}

fn discover_drives() -> Vec<PlaceItem> {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is a writable stack buffer of length 256 u16s.
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for root_slice in buf[..len].split(|&u| u == 0) {
        if root_slice.is_empty() {
            continue;
        }
        let mut wide = Vec::with_capacity(root_slice.len() + 1);
        wide.extend_from_slice(root_slice);
        wide.push(0);

        let root_str = String::from_utf16_lossy(root_slice);
        let short = root_str.trim_end_matches('\\');

        // SAFETY: `wide` is NUL-terminated UTF-16.
        let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
        match drive_type {
            DRIVE_FIXED | DRIVE_RAMDISK => {
                let label = volume_label(&wide)
                    .filter(|v| !v.is_empty())
                    .map_or_else(|| short.to_owned(), |v| format!("{short} ({v})"));
                out.push(PlaceItem::new(
                    label,
                    PathBuf::from(&root_str),
                    PlaceSection::Drives,
                    PlaceIcon::Drive,
                ));
            }
            DRIVE_REMOTE => {
                out.push(
                    PlaceItem::new(
                        format!("{short} (Network)"),
                        PathBuf::from(&root_str),
                        PlaceSection::Drives,
                        PlaceIcon::Network,
                    )
                    .lazy(),
                );
            }
            DRIVE_REMOVABLE | DRIVE_CDROM => {
                out.push(
                    PlaceItem::new(
                        short.to_owned(),
                        PathBuf::from(&root_str),
                        PlaceSection::Drives,
                        PlaceIcon::Drive,
                    )
                    .lazy(),
                );
            }
            _ => {}
        }
    }
    out
}

fn volume_label(root_wide_nul: &[u16]) -> Option<String> {
    let mut name = [0u16; 128];
    // SAFETY: `root_wide_nul` is NUL-terminated; `name` is writable with matching length.
    let ok = unsafe {
        GetVolumeInformationW(
            root_wide_nul.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    let end = name.iter().position(|&u| u == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..end]))
}
