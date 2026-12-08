//! Dual-lane non-blocking background worker for places, directory reads, and previews.
//!
//! - **Lane 1 (`explorer-dir`)**: directory listing and OS sidebar discovery so
//!   a slow preview never stalls folder navigation.
//! - **Lane 2 (`explorer-preview`)**: latest-wins slot with cooperative
//!   cancellation so rapid `j/k` or scroll-wheel movement never builds a backlog.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;

use crate::config::{ExplorerItemKind, ExplorerPalette};
use crate::filter::{DirEntry, EntryFilter, EntryKind};
use crate::places::{DiscoveredPlaces, PlaceProvider, collect_places};
use crate::preview::{PreviewContext, PreviewDocument, PreviewRegistry};

/// Set manifest filename used to classify Rustel Set folders during directory reads.
pub const RUSTEL_SET_MANIFEST: &str = "rustel-set.json";

/// Results pushed back from background worker threads to [`crate::ExplorerState::poll`].
pub enum WorkerEvent {
    PlacesLoaded(DiscoveredPlaces),
    DirLoaded {
        generation: u64,
        path: PathBuf,
        entries: Vec<DirEntry>,
        truncated: bool,
        dir_is_set: bool,
        error: Option<String>,
    },
    PreviewLoaded {
        generation: u64,
        path: PathBuf,
        sub_item: usize,
        document: Box<PreviewDocument>,
    },
}

struct DirJob {
    generation: u64,
    path: PathBuf,
    max_entries: usize,
    filter: EntryFilter,
}

struct PreviewJob {
    generation: u64,
    path: PathBuf,
    is_dir: bool,
    is_set_folder: bool,
    file_size: Option<u64>,
    max_bytes: usize,
    sub_item: usize,
    palette: ExplorerPalette,
    unicode_symbols: bool,
    cancelled: Arc<AtomicBool>,
}

struct PreviewSlot {
    pending: Mutex<Option<PreviewJob>>,
    closed: AtomicBool,
    condvar: Condvar,
}

/// Handle owning both worker lanes; stops cleanly on `Drop`.
pub struct FsWorker {
    dir_tx: Option<mpsc::Sender<DirJob>>,
    places_out: mpsc::Sender<WorkerEvent>,
    latest_dir_gen: Arc<AtomicU64>,
    preview_slot: Arc<PreviewSlot>,
    latest_preview_gen: Arc<AtomicU64>,
    active_preview_cancel: Mutex<Option<Arc<AtomicBool>>>,
    rx: mpsc::Receiver<WorkerEvent>,
}

impl FsWorker {
    pub fn spawn(previews: Arc<PreviewRegistry>) -> Self {
        let (tx, rx) = mpsc::channel();
        let places_out = tx.clone();

        // Lane 1: directory reads with latest-generation skipping so rapid
        // folder clicks/Backspaces never execute a FIFO backlog of stale dirs.
        let (dir_tx, dir_rx) = mpsc::channel::<DirJob>();
        let latest_dir_gen = Arc::new(AtomicU64::new(0));
        let dir_gen_bg = Arc::clone(&latest_dir_gen);
        let dir_out = tx.clone();
        let _ = thread::Builder::new()
            .name("explorer-dir".to_owned())
            .spawn(move || {
                while let Ok(job) = dir_rx.recv() {
                    if job.generation != dir_gen_bg.load(Ordering::Acquire) {
                        continue;
                    }
                    let (entries, truncated, dir_is_set, error) = read_directory_bounded_cancel(
                        &job.path,
                        job.max_entries,
                        &job.filter,
                        Some((&dir_gen_bg, job.generation)),
                    );
                    if job.generation != dir_gen_bg.load(Ordering::Acquire) {
                        continue;
                    }
                    if dir_out
                        .send(WorkerEvent::DirLoaded {
                            generation: job.generation,
                            path: job.path,
                            entries,
                            truncated,
                            dir_is_set,
                            error,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });

        // Lane 2: latest-wins preview loader.
        let preview_slot = Arc::new(PreviewSlot {
            pending: Mutex::new(None),
            closed: AtomicBool::new(false),
            condvar: Condvar::new(),
        });
        let latest_preview_gen = Arc::new(AtomicU64::new(0));
        let slot_bg = Arc::clone(&preview_slot);
        let gen_bg = Arc::clone(&latest_preview_gen);

        let _ = thread::Builder::new()
            .name("explorer-preview".to_owned())
            .spawn(move || {
                loop {
                    let job = {
                        let Ok(mut guard) = slot_bg.pending.lock() else {
                            break;
                        };
                        while guard.is_none() && !slot_bg.closed.load(Ordering::Acquire) {
                            match slot_bg.condvar.wait(guard) {
                                Ok(g) => guard = g,
                                Err(_) => return,
                            }
                        }
                        if slot_bg.closed.load(Ordering::Acquire) {
                            break;
                        }
                        guard.take()
                    };
                    let Some(job) = job else { continue };
                    if job.generation != gen_bg.load(Ordering::Acquire)
                        || job.cancelled.load(Ordering::Relaxed)
                    {
                        continue;
                    }
                    let ctx = PreviewContext {
                        path: &job.path,
                        is_dir: job.is_dir,
                        is_set_folder: job.is_set_folder,
                        file_size: job.file_size,
                        max_bytes: job.max_bytes,
                        selected_sub_item: job.sub_item,
                        palette: job.palette,
                        unicode_symbols: job.unicode_symbols,
                        cancelled: &job.cancelled,
                    };
                    let document = previews.load(&ctx);
                    if job.generation != gen_bg.load(Ordering::Acquire)
                        || job.cancelled.load(Ordering::Relaxed)
                    {
                        continue;
                    }
                    if tx
                        .send(WorkerEvent::PreviewLoaded {
                            generation: job.generation,
                            path: job.path,
                            sub_item: job.sub_item,
                            document: Box::new(document),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });

        Self {
            dir_tx: Some(dir_tx),
            places_out,
            latest_dir_gen,
            preview_slot,
            latest_preview_gen,
            active_preview_cancel: Mutex::new(None),
            rx,
        }
    }

    /// Discover OS sidebar places on a dedicated one-shot thread so slow mounts
    /// or shell queries never delay initial directory listing.
    pub fn request_places(&self, app_places: Option<Arc<dyn PlaceProvider>>, include_os: bool) {
        let out = self.places_out.clone();
        let _ = thread::Builder::new()
            .name("explorer-places".to_owned())
            .spawn(move || {
                let discovered = collect_places(app_places.as_deref(), include_os);
                let _ = out.send(WorkerEvent::PlacesLoaded(discovered));
            });
    }

    pub fn request_dir(
        &self,
        generation: u64,
        path: PathBuf,
        max_entries: usize,
        filter: EntryFilter,
    ) {
        self.latest_dir_gen.store(generation, Ordering::Release);
        if let Some(tx) = &self.dir_tx {
            let _ = tx.send(DirJob {
                generation,
                path,
                max_entries,
                filter,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_preview(
        &self,
        generation: u64,
        path: PathBuf,
        is_dir: bool,
        is_set_folder: bool,
        file_size: Option<u64>,
        max_bytes: usize,
        sub_item: usize,
        palette: ExplorerPalette,
        unicode_symbols: bool,
    ) {
        self.latest_preview_gen.store(generation, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut prev) = self.active_preview_cancel.lock()
            && let Some(old) = prev.replace(Arc::clone(&cancel))
        {
            old.store(true, Ordering::Relaxed);
        }
        if let Ok(mut pending) = self.preview_slot.pending.lock() {
            *pending = Some(PreviewJob {
                generation,
                path,
                is_dir,
                is_set_folder,
                file_size,
                max_bytes,
                sub_item,
                palette,
                unicode_symbols,
                cancelled: cancel,
            });
            self.preview_slot.condvar.notify_one();
        }
    }

    pub fn try_recv(&self) -> Option<WorkerEvent> {
        self.rx.try_recv().ok()
    }
}

impl Drop for FsWorker {
    fn drop(&mut self) {
        self.dir_tx.take();
        if let Ok(mut prev) = self.active_preview_cancel.lock()
            && let Some(old) = prev.take()
        {
            old.store(true, Ordering::Relaxed);
        }
        self.preview_slot.closed.store(true, Ordering::Release);
        self.preview_slot.condvar.notify_all();
    }
}

/// Synchronously read a directory with strict entry caps and symlink safety.
/// Returns `(entries, truncated, dir_is_set, error)`.
pub fn read_directory_bounded(
    dir: &Path,
    max_entries: usize,
    filter: &EntryFilter,
) -> (Vec<DirEntry>, bool, bool, Option<String>) {
    read_directory_bounded_cancel(dir, max_entries, filter, None)
}

fn read_directory_bounded_cancel(
    dir: &Path,
    max_entries: usize,
    filter: &EntryFilter,
    cancel: Option<(&AtomicU64, u64)>,
) -> (Vec<DirEntry>, bool, bool, Option<String>) {
    let read = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(err) => return (Vec::new(), false, false, Some(err.to_string())),
    };

    let cap = max_entries.max(1);
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut dir_is_set = false;
    let mut set_peek_budget: usize = 64;

    for raw in read {
        if let Some((latest, my_gen)) = cancel
            && latest.load(Ordering::Relaxed) != my_gen
        {
            return (Vec::new(), false, false, None);
        }
        let Ok(entry) = raw else { continue };
        if entries.len() >= cap {
            truncated = true;
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();

        let sym_meta = std::fs::symlink_metadata(&path).ok();
        let is_hidden = is_hidden_entry(&name, sym_meta.as_ref());
        let is_symlink = sym_meta
            .as_ref()
            .is_some_and(|m| m.file_type().is_symlink());

        let (kind, meta) = if is_symlink {
            match std::fs::metadata(&path) {
                Ok(target_meta) => {
                    let k = if target_meta.is_dir() {
                        EntryKind::SymlinkDir
                    } else {
                        EntryKind::SymlinkFile
                    };
                    (k, Some(target_meta))
                }
                Err(_) => (EntryKind::BrokenSymlink, sym_meta),
            }
        } else if let Some(m) = sym_meta {
            let k = if m.is_dir() {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            (k, Some(m))
        } else {
            (EntryKind::File, None)
        };

        let is_dir = kind.is_dir();
        if !is_dir && (name.eq_ignore_ascii_case(RUSTEL_SET_MANIFEST) || is_score_ext(&path)) {
            dir_is_set = true;
        }
        let is_set_folder =
            is_dir && !is_hidden && detect_rustel_set_folder(&path, &mut set_peek_budget);
        let item_kind = ExplorerItemKind::classify(&path, is_dir, is_set_folder);
        let size = if is_dir {
            None
        } else {
            meta.as_ref().map(|m| m.len())
        };
        let modified = meta.as_ref().and_then(|m| m.modified().ok());

        let mut dir_entry = DirEntry {
            name,
            path,
            kind,
            item_kind,
            size,
            modified,
            is_hidden,
            is_set_folder,
            matches_filter: true,
            custom_badge: None,
        };
        dir_entry.matches_filter = filter.matches_entry(&dir_entry);
        if let Some(classifier) = &filter.badge_for {
            dir_entry.custom_badge = classifier(&dir_entry);
        }
        entries.push(dir_entry);
    }

    (entries, truncated, dir_is_set, None)
}

fn is_score_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("strudel")
            || e.eq_ignore_ascii_case("tidal")
            || e.eq_ignore_ascii_case("mondo")
            || e.eq_ignore_ascii_case("mini")
            || e.eq_ignore_ascii_case("scd")
    })
}

fn detect_rustel_set_folder(path: &Path, peek_budget: &mut usize) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vst3"))
    {
        return false;
    }
    if *peek_budget == 0 {
        return false;
    }
    *peek_budget -= 1;
    if path.join(RUSTEL_SET_MANIFEST).is_file() {
        return true;
    }
    let Ok(read) = std::fs::read_dir(path) else {
        return false;
    };
    for child in read.take(32).flatten() {
        let p = child.path();
        if is_score_ext(&p) && p.is_file() {
            return true;
        }
    }
    false
}

fn is_hidden_entry(name: &str, sym_meta: Option<&std::fs::Metadata>) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
        if let Some(meta) = sym_meta {
            let attrs = meta.file_attributes();
            if (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0 {
                return true;
            }
        }
    }
    #[cfg(not(windows))]
    let _ = sym_meta;
    false
}
