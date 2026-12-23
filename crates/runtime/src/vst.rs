//! The plugin host of the process, and the numbers for a `.vst()` request.
//!
//! A plugin library loads one time in a process, so the process has one
//! host. The host starts when a score names a plugin, when the user opens
//! the plugin list, or with [`scan_in_background`]. Before this, the
//! process loads no plugin code.

mod chains;
mod lanes;

pub(crate) use chains::{
    Chains, NoteChain, RenderPlan, Want, assign, called_plugins, end_closed_documents, ensure,
    forget_document, forget_lanes_away, latencies, lead, link_sliders, load, plan_render,
    plugin_names, refused_calls, render_chains, retry_wants, returning, score_changed,
    slider_links, slider_moved, take_output_lines, take_problems, wants,
};
#[cfg(feature = "device-audio")]
pub(crate) use chains::{
    adopt_plan, forget_plan, named_chains, plan, retry, take_slider_values, tick,
};
pub(crate) use lanes::LaneTable;

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rustel_audio::InsertControls;
pub use rustel_vst3::{
    Host, MidiCcInfo, ParamInfo, ParamRole, PluginInfo, Resolved, ScanProgress, Status, canonical,
    serve,
};

/// Folders with plugins, in place of the standard VST3 folders of the
/// system. The form is the form of `PATH`.
pub const FOLDERS_ENV: &str = "RUSTEL_VST3_PATH";
/// Plugins whose copies run on the audio thread only, by name, split at
/// `;`. The variable takes the place of the switches of
/// [`toggle_audio_thread_only`].
pub const AUDIO_THREAD_ENV: &str = "RUSTEL_PLUGIN_AUDIO_THREAD";
/// The folder in the data folder with one folder of presets for each plugin.
pub const PRESETS_DIRECTORY_NAME: &str = "vst";

static HOST: OnceLock<Host> = OnceLock::new();
static USER_FOLDERS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static PINNED_FOLDERS: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);
/// The folders with `.vstpreset` files the player added: see
/// [`set_preset_folders`].
static PRESET_FOLDERS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static WORKER: Mutex<Option<rustel_vst3::WorkerProgram>> = Mutex::new(None);
/// The switches `audio thread only`: see [`audio_thread_plugins`].
static AUDIO_THREAD: Mutex<AudioThreadSwitches> = Mutex::new(AudioThreadSwitches::Unread);

/// The plugins whose copies run on the audio thread only, as the user
/// settings and [`set_audio_thread_plugins`] give them.
enum AudioThreadSwitches {
    /// The user settings have not been read yet.
    Unread,
    /// The names from the user settings, or from the last
    /// [`set_audio_thread_plugins`].
    Read(Vec<String>),
    /// The first read of the user settings failed, so no plugin is on the
    /// audio thread. `fault` is the plugin line that says why, until
    /// [`take_errors`] takes it.
    Unreadable { fault: Option<String> },
}

impl AudioThreadSwitches {
    /// Reads the switches in the user settings. Settings the host cannot
    /// read keep no plugin on the audio thread, and a plugin line says why.
    /// With no config folder there is no switch, as with no file.
    fn read() -> Self {
        match crate::settings::plugin_audio_thread() {
            Ok(names) => Self::Read(names),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Read(Vec::new()),
            Err(error) => {
                let fault = format!("audio thread only off for each plugin: {error}");
                Self::Unreadable { fault: Some(fault) }
            }
        }
    }

    /// The names of the plugins on the audio thread. The first call reads
    /// the user settings.
    fn names(&mut self) -> &[String] {
        if let Self::Unread = self {
            *self = Self::read();
        }
        match self {
            Self::Read(names) => names,
            Self::Unread | Self::Unreadable { .. } => &[],
        }
    }

    /// Takes the plugin line of a first read that failed.
    fn take_fault(&mut self) -> Option<String> {
        match self {
            Self::Unreadable { fault } => fault.take(),
            Self::Unread | Self::Read(_) => None,
        }
    }
}

/// The folders the host reads with no setting from the user: the folders of
/// [`FOLDERS_ENV`] when the variable is set, and the standard VST3 folders
/// of the system when not.
pub fn standard_folders() -> Vec<PathBuf> {
    if let Some(pinned) = PINNED_FOLDERS.lock().expect("plugin folders").clone() {
        return pinned;
    }
    match std::env::var_os(FOLDERS_ENV) {
        Some(listed) => std::env::split_paths(&listed)
            .filter(|path| !path.as_os_str().is_empty())
            .collect(),
        None => rustel_vst3::default_folders(),
    }
}

/// The folders the user added.
pub fn user_folders() -> Vec<PathBuf> {
    USER_FOLDERS.lock().expect("plugin folders").clone()
}

/// Every folder the host reads: the folders the user added, then
/// [`standard_folders`].
pub fn folders() -> Vec<PathBuf> {
    let mut folders = user_folders();
    folders.extend(standard_folders());
    folders
}

/// Test support: these folders take the place of [`standard_folders`], so a
/// test never reads the plugins of the machine. A host that starts after
/// the pin keeps its scan cache and preset folders in a folder of the test
/// process: see [`presets_folder`].
#[cfg(any(test, feature = "test-support"))]
pub fn pin_standard_folders(folders: Vec<PathBuf>) {
    *PINNED_FOLDERS.lock().expect("plugin folders") = Some(folders);
    if let Some(host) = started() {
        host.scan(&self::folders());
        host.wait_idle();
    }
}

/// The folder with the preset folders and the scan cache: `~/.rustel/vst`.
/// After [`pin_standard_folders`], a folder of the test process, so a test
/// never writes the plugin data of the user.
pub fn presets_folder() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if PINNED_FOLDERS.lock().expect("plugin folders").is_some() {
        return Some(test_presets_folder().to_owned());
    }
    crate::config_dir::canonical().map(|data| data.join(PRESETS_DIRECTORY_NAME))
}

/// The preset folder of this test process. A new process id can be the id
/// of an old run, so the first use empties the folder.
#[cfg(any(test, feature = "test-support"))]
fn test_presets_folder() -> &'static std::path::Path {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let folder = std::env::temp_dir().join(format!("rustel-test-vst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    })
}

/// The folders with `.vstpreset` files the player added, in any folder
/// structure: the header of each file says its plugin.
pub fn preset_folders() -> Vec<PathBuf> {
    PRESET_FOLDERS.lock().expect("preset folders").clone()
}

/// Sets the folders with `.vstpreset` files the player added, and the host
/// reads the preset folders again. The read runs on the plugin thread.
pub fn set_preset_folders(folders: Vec<PathBuf>) {
    *PRESET_FOLDERS.lock().expect("preset folders") = folders.clone();
    if let Some(host) = started() {
        host.set_preset_folders(folders);
    }
}

/// The host, started on first use.
pub fn host() -> &'static Host {
    #[cfg(test)]
    tests::HOST_CALLS.set(tests::HOST_CALLS.get() + 1);
    HOST.get_or_init(|| {
        let host = Host::new();
        if let Some(presets) = presets_folder() {
            host.set_preset_folder(presets);
        }
        host.set_preset_folders(PRESET_FOLDERS.lock().expect("preset folders").clone());
        host.set_worker(WORKER.lock().expect("worker program").clone());
        host.set_audio_thread_plugins(&audio_thread_plugins(std::env::var_os(AUDIO_THREAD_ENV)));
        host.scan(&folders());
        host
    })
}

/// Sets the program that loads a plugin bundle in a process of its own for
/// the scan: the host runs `program`, `args`, then the bundle path, and the
/// program calls [`serve`] with the path. A bundle with a fault at its load
/// then ends that process and not this one. With no such program, the host
/// runs no scan.
pub fn set_worker(program: PathBuf, args: Vec<std::ffi::OsString>) {
    let worker = rustel_vst3::WorkerProgram { program, args };
    *WORKER.lock().expect("worker program") = Some(worker.clone());
    if let Some(host) = started() {
        host.set_worker(Some(worker));
    }
}

/// Keeps the copies of the plugins in `names` on the audio thread, for a
/// plugin that breaks on another thread. A name is the whole name of a
/// plugin. A copy an output takes after the call follows the list. The
/// list takes the place of a first read of the switches that failed, and
/// of its plugin line. [`AUDIO_THREAD_ENV`] takes the place of this list.
fn set_audio_thread_plugins(names: Vec<String>) {
    *AUDIO_THREAD.lock().expect("audio thread plugins") = AudioThreadSwitches::Read(names);
    if let Some(host) = started() {
        host.set_audio_thread_plugins(&audio_thread_plugins(std::env::var_os(AUDIO_THREAD_ENV)));
    }
}

/// Turns the switch `audio thread only` of the plugin `name` on when the
/// user settings have it off, and off when they have it on, as Space on the
/// vst page of Studio does: see [`Host::set_audio_thread_plugins`]. The user
/// settings keep the switches, and the host reads them at its start, in
/// Studio and in `rustel play`. Gives the new state of the switch, or `None`
/// when [`AUDIO_THREAD_ENV`] takes the place of the switches.
pub fn toggle_audio_thread_only(name: &str) -> std::io::Result<Option<bool>> {
    let mut names = crate::settings::plugin_audio_thread()?;
    let key = canonical(name);
    let on = !names.iter().any(|listed| canonical(listed) == key);
    names.retain(|listed| canonical(listed) != key);
    if on {
        names.push(name.to_owned());
    }
    crate::settings::set_plugin_audio_thread(&names)?;
    set_audio_thread_plugins(names);
    Ok(std::env::var_os(AUDIO_THREAD_ENV).is_none().then_some(on))
}

/// The plugins whose copies run on the audio thread only: the names in
/// `listed`, the value of [`AUDIO_THREAD_ENV`], split at `;`. With no value,
/// the names of [`set_audio_thread_plugins`]. Before its first call, the
/// switches in the user settings: see [`toggle_audio_thread_only`].
fn audio_thread_plugins(listed: Option<std::ffi::OsString>) -> Vec<String> {
    match listed {
        Some(listed) => listed
            .to_string_lossy()
            .split(';')
            .map(str::to_owned)
            .collect(),
        None => {
            let mut switches = AUDIO_THREAD.lock().expect("audio thread plugins");
            switches.names().to_vec()
        }
    }
}

/// The host, if a score or the user asked for a plugin before.
pub fn started() -> Option<&'static Host> {
    #[cfg(test)]
    tests::HOST_CALLS.set(tests::HOST_CALLS.get() + 1);
    HOST.get()
}

/// Sets the folders the user added, and reads all folders again. The read
/// runs on the plugin thread: see [`scanning`].
pub fn set_user_folders(folders: Vec<PathBuf>) {
    *USER_FOLDERS.lock().expect("plugin folders") = folders;
    if let Some(host) = started() {
        host.scan(&self::folders());
    }
}

/// Reads all folders again: the scan reads each new bundle, and each
/// bundle with changed files. The read runs on the plugin thread: see
/// [`scanning`].
pub fn scan() {
    host().scan(&folders());
}

/// Reads all folders again, with an empty scan cache: the scan reads each
/// bundle that is not loaded again, a bundle that failed too. The read
/// runs on the plugin thread: see [`scanning`].
pub fn rescan() {
    host().rescan(&folders());
}

/// The plugin names a score text asks for with `.vst("name")` or
/// `.vsti("name")`, as the text writes them. A name in a comment counts
/// too: the list says which plugins to keep loaded, and one more does no
/// harm.
pub fn names_in_source(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    for call in ["vst(", "vsti("] {
        let mut rest = source;
        while let Some(at) = rest.find(call) {
            let before = rest[..at].chars().next_back();
            rest = &rest[at + call.len()..];
            // `myvst(` is a different call.
            if before.is_some_and(|char| char.is_alphanumeric() || char == '_') {
                continue;
            }
            let argument = rest.trim_start();
            let Some(quote) = argument
                .chars()
                .next()
                .filter(|char| "\"'`".contains(*char))
            else {
                continue;
            };
            if let Some(end) = argument[1..].find(quote) {
                let name = &argument[1..1 + end];
                if !name.is_empty() && !names.iter().any(|known| known == name) {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names
}

/// The quoted strings of a score text outside the comments. A call that
/// reads its name from a variable, as `.vst(fx)` after `const fx = 'ott'`,
/// has the name in a string: see [`whole_names`].
pub fn strings_in_source(source: &str) -> Vec<String> {
    let strings = crate::lint::string_literals(source).into_iter();
    let mut strings: Vec<String> = strings
        .map(|literal| source[literal.content].to_owned())
        .collect();
    strings.sort_unstable();
    strings.dedup();
    strings
}

/// The strings that are the whole name or the bundle name of a plugin:
/// see [`Host::whole_names`]. Such a string keeps its plugin loaded. A
/// part of a name keeps nothing, so `s('piano')` keeps no `Pianoteq 8`.
/// Empty before the host starts.
pub fn whole_names(strings: &[String]) -> Vec<String> {
    started().map_or_else(Vec::new, |host| host.whole_names(strings))
}

/// Unloads each plugin with no name in `keep` and no running copy: see
/// [`Host::unload_unused`]. Does nothing before the host starts, and waits
/// for nothing.
pub fn unload_unused(keep: &[String]) {
    if let Some(host) = started() {
        host.unload_unused(keep);
    }
}

/// True when an engine holds a copy of a plugin with no name in `keep`: see
/// [`Host::engine_holds_unkept`]. False before the host starts.
pub fn engine_holds_unkept(keep: &[String]) -> bool {
    started().is_some_and(|host| host.engine_holds_unkept(keep))
}

/// True while an engine holds a copy of a chain in `chains`: see
/// [`Host::engine_holds_chains`]. False before the host starts.
pub(crate) fn engine_holds_chains(chains: &[u64]) -> bool {
    started().is_some_and(|host| host.engine_holds_chains(chains))
}

/// True while a copy in an engine asks for a restart now: see
/// [`Host::restarts_pending`]. A stopped output then gives the copy back
/// before the next start. False before the host starts. With no request
/// since the last list of the restarts, the call takes no host lock.
pub fn restarts_pending() -> bool {
    started().is_some_and(Host::restarts_pending)
}

/// How long the end of the process waits for the plugin thread.
const EXIT_LIMIT: Duration = Duration::from_secs(10);

/// Unloads each plugin and waits for the plugin thread, [`EXIT_LIMIT`] at
/// most. A program calls this as its last step, after its outputs ended. A
/// plugin library that ends with the process while the plugin thread still
/// works in the library stops the process with a fault.
pub fn shutdown() {
    if let Some(host) = started() {
        host.shutdown(EXIT_LIMIT);
    }
}

/// Whether the plugins need the process's main thread: on macOS, yes.
/// See [`install_main_service`] for the contract.
pub fn needs_the_main_thread() -> bool {
    rustel_vst3::needs_the_main_thread()
}

/// Registers the process's main thread as the server of the plugin
/// creation and release steps, on macOS. No-op when the service is
/// already installed or the caller is not the process's main thread.
pub fn install_main_service() {
    rustel_vst3::install_main_service();
}

/// Serves the plugin steps that arrived, on the calling thread: the main
/// thread of a program with the service installed calls this every few
/// milliseconds, also while it shuts down.
pub fn pump_main() {
    rustel_vst3::pump_main();
}

/// True while the host reads the plugin folders. The plugin list is not
/// complete before the end of the read.
pub fn scanning() -> bool {
    started().is_some_and(Host::scanning)
}

/// The numbers the audio engine carries for a `.vst()` request.
///
/// The host loads the plugin on first use and does not wait: `Ok(None)`
/// means the plugin loads now. A note drops a value the plugin does not
/// take and keeps its plugin: see [`rustel_vst3::Plugin::controls`]. The
/// reason is a notice of the conversion, so a conversion that drops its
/// notices says nothing.
pub(crate) fn controls(
    request: &rustel_voice::PluginRequest<'_>,
) -> Result<Option<InsertControls>, String> {
    let Some((key, loaded)) = host().key(request.name, request.preset, request.instrument)? else {
        return Ok(None);
    };
    let (controls, dropped) = loaded.controls(key, request.params);
    for reason in dropped {
        rustel_voice::plugin_value_skipped(request, &reason);
    }
    Ok(Some(controls))
}

/// Resolves a parameter or mapped MIDI controller name on an already-loaded
/// plugin without starting the plugin host or waiting on a load.
pub(crate) fn param(name: &str, instrument: bool, param: &str) -> Option<(u32, f64)> {
    started()?.param(name, instrument, param)
}

/// The provider of the plugin copies of a render to a file: see
/// [`Host::render_provider`]. `stop` ends each wait for a build. `None`
/// before the host starts.
pub(crate) fn render_provider(
    stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
) -> Option<std::sync::Arc<rustel_audio::InsertProvider>> {
    started().map(|host| host.render_provider(stop))
}

/// Starts the host and the read of each plugin bundle with no plugin names
/// in the scan cache, as a DAW scans its plugins. The work runs on threads
/// of the host and in processes of their own, so the caller goes on at
/// once. The file `scan.json` in [`presets_folder`] keeps the result: a
/// bundle with the same files is not read again.
pub fn scan_in_background() {
    host().scan_plugins();
}

/// Where the scan is, while it runs: see [`scan_in_background`].
pub fn scan_progress() -> Option<ScanProgress> {
    started().and_then(Host::scan_progress)
}

/// True while the host reads the preset folders on its own thread: the
/// read of a change of the folders, or of the watch of them.
pub fn presets_reading() -> bool {
    started().is_some_and(Host::presets_reading)
}

/// The plugins in their load now, one name for each bundle. Empty before
/// the host starts.
pub fn loads() -> Vec<String> {
    started().map(Host::loads).unwrap_or_default()
}

/// The problems of the plugin thread since the last call, after the fault
/// of the first read of the switches: see [`audio_thread_plugins`].
pub(crate) fn take_errors() -> Vec<String> {
    let fault = match AUDIO_THREAD.try_lock() {
        // The first read of the switches holds them while it reads the user
        // settings. Its line comes with a later call.
        Err(std::sync::TryLockError::WouldBlock) => None,
        locked => locked.expect("audio thread plugins").take_fault(),
    };
    let errors = started().map(Host::take_errors).unwrap_or_default();
    fault.into_iter().chain(errors).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The calls of this thread to `host()` and `started()`. The host serves
    // the whole process, so a test reads the calls of its own thread.
    std::thread_local! {
        pub(super) static HOST_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn a_score_text_gives_the_plugin_names_of_its_calls_and_its_strings() {
        let source = r#"
            $: note("c2").vsti("Serum 2", { macro1: 0.5 }).vst( 'ott' )
            $: s("bd").vst(`valhalla supermassive`).myvst("no").vst(name)
            // .vst("ott") again, and .vsti("") with no name
        "#;
        assert_eq!(
            names_in_source(source),
            ["ott", "valhalla supermassive", "Serum 2"]
        );
        // Each string outside the comments counts, as a name in a variable. A
        // string in a comment does not.
        let variable = "const fx = 'Pro-Q 3' // 'Vital'\n$: s('bd').vst(fx) // .vst('OTT')";
        assert_eq!(names_in_source(variable), ["OTT"]);
        assert_eq!(strings_in_source(variable), ["Pro-Q 3", "bd"]);
    }

    /// The variable of the plugins on the audio thread splits its names at
    /// `;`, and takes the place of the switches. A switch set after a first
    /// read of the switches that failed drops the plugin line of that read.
    #[test]
    fn the_audio_thread_variable_takes_the_place_of_the_switches() {
        set_audio_thread_plugins(vec!["Vital".into()]);
        assert_eq!(audio_thread_plugins(None), ["Vital"]);
        let listed = audio_thread_plugins(Some("Serum 2;OTT".into()));
        assert_eq!(listed, ["Serum 2", "OTT"]);
        let fault = "audio thread only off for each plugin: invalid rustel.json";
        let failed = AudioThreadSwitches::Unreadable {
            fault: Some(fault.to_owned()),
        };
        *AUDIO_THREAD.lock().expect("audio thread plugins") = failed;
        set_audio_thread_plugins(vec!["Vital".into()]);
        assert_eq!(audio_thread_plugins(None), ["Vital"]);
        let lines = take_errors();
        assert!(!lines.iter().any(|line| line == fault), "{lines:?}");
        set_audio_thread_plugins(Vec::new());
        assert!(audio_thread_plugins(None).is_empty());
    }

    /// A call for the plugin lines does not wait for the first read of the
    /// switches, which holds them while it reads the user settings.
    #[test]
    fn the_plugin_lines_do_not_wait_for_the_first_read_of_the_switches() {
        let reading = AUDIO_THREAD.lock().expect("audio thread plugins");
        let (finished, completion) = std::sync::mpsc::channel();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                let _ = finished.send(take_errors());
            });
            let result = completion.recv_timeout(Duration::from_secs(2));
            // Release before the scoped join, also when the call waits.
            drop(reading);
            result
        });
        result.expect("the plugin lines came while the switches were read");
    }
}
