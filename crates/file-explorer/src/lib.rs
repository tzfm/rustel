//! Cross-platform centered modal TUI file explorer with OS sidebar discovery,
//! 100% GUI mouse parity, Neovim + everyday keyboard ergonomics, and an
//! open-closed preview registry.

pub mod config;
pub mod filter;
pub mod fs_worker;
pub mod input;
pub mod layout;
pub mod places;
pub mod preview;
pub mod render;
pub mod state;
pub mod text_input;

pub use config::{
    ExplorerConfig, ExplorerItemKind, ExplorerMode, ExplorerPalette, ExtensionOption, SortColumn,
    SortDirection, SortSpec,
};
pub use filter::{ConfirmTarget, DirEntry, EntryFilter, EntryKind, FilterPolicy, fuzzy_match};
pub use input::{
    ExplorerInput, ExplorerMouseButton, ExplorerMouseEvent, ExplorerMouseKind, ExplorerOutcome,
    ExplorerPointerShape,
};
pub use layout::{ExplorerLayout, HitTarget, LayoutTier};
pub use places::{
    DiscoveredPlaces, PlaceIcon, PlaceItem, PlaceProvider, PlaceSection, collect_places,
    detected_environment, expand_tilde, home_dir,
};
pub use preview::{
    BadgeTone, PreviewAudioAction, PreviewBadge, PreviewContext, PreviewDocument, PreviewProvider,
    PreviewRegistry, PreviewSelectableItem, WaveformPreview,
};
pub use render::render;
pub use state::{ExplorerFocus, ExplorerState, Pane, PendingPrefix, SubDialog, TextField};

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn key(code: KeyCode) -> ExplorerInput {
        ExplorerInput::Key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    fn key_mod(code: KeyCode, modifiers: KeyModifiers) -> ExplorerInput {
        ExplorerInput::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    fn key_repeat(code: KeyCode) -> ExplorerInput {
        ExplorerInput::Key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Repeat,
            state: KeyEventState::NONE,
        })
    }

    fn mouse_click(x: u16, y: u16) -> (ExplorerInput, ExplorerInput) {
        (
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::Down(ExplorerMouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }),
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::Up(ExplorerMouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }),
        )
    }

    #[test]
    fn linux_parsers_handle_xdg_gtk_kde_and_mountinfo() {
        let home = Path::new("/home/alex");
        let xdg = r#"
# comment
XDG_MUSIC_DIR="$HOME/My Music"
XDG_DOCUMENTS_DIR="${HOME}/Docs"
XDG_DESKTOP_DIR="$HOME"
"#;
        let dirs = places::linux_parsers::parse_xdg_user_dirs(xdg, home);
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].label, "Documents");
        assert_eq!(dirs[0].path, PathBuf::from("/home/alex/Docs"));
        assert_eq!(dirs[1].label, "Music");
        assert_eq!(dirs[1].path, PathBuf::from("/home/alex/My Music"));

        let gtk = "\
file:///home/alex/Sample%20Packs Packs\n\
smb://nas/audio NAS\n\
file:///home/alex/Beats\n";
        let g = places::linux_parsers::parse_gtk_bookmarks(gtk);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].label, "Packs");
        assert_eq!(g[0].path, PathBuf::from("/home/alex/Sample Packs"));
        assert_eq!(g[1].label, "Beats");

        let xbel = r#"<xbel>
<bookmark href="file:///home/alex/Club%20Sets"><title>Club &amp; Live</title></bookmark>
<bookmark href="file:///home/alex/Secret"><title>Hidden</title><info><metadata><IsHidden>true</IsHidden></metadata></info></bookmark>
<bookmark href="trash:/"><title>Trash</title></bookmark>
</xbel>"#;
        let k = places::linux_parsers::parse_kde_xbel(xbel);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].label, "Club & Live");
        assert_eq!(k[0].path, PathBuf::from("/home/alex/Club Sets"));

        let mountinfo = "\
42 1 8:17 / /run/media/alex/Audio\\040SSD rw - ext4 /dev/sdb1 rw\n\
43 1 0:44 / /mnt/nas rw - cifs //nas/share rw\n";
        let m = places::linux_parsers::parse_linux_mountinfo(mountinfo, Some("alex"));
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].path, PathBuf::from("/run/media/alex/Audio SSD"));
        assert!(!m[0].is_network);
        assert!(m[1].is_network);
    }

    #[test]
    fn windows_cfb_and_macos_sfl_parsers_survive_malformed_input() {
        // Truncated / garbage / cyclic inputs must never panic.
        for bad in [
            &[][..],
            b"not a cfb",
            b"bplist00short",
            &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0, 0, 0],
        ] {
            assert!(places::win_cfb_lnk::parse_quick_access_pins(bad).is_empty());
            assert!(places::mac_sfl::parse_finder_favorites(bad).is_empty());
        }

        // Valid synthetic ShellLink (.lnk) with ASCII LinkInfo LocalBasePath.
        let mut lnk = vec![0u8; 76];
        lnk[0..4].copy_from_slice(&76u32.to_le_bytes());
        lnk[4..20].copy_from_slice(&[
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]);
        lnk[0x14..0x18].copy_from_slice(&0x02u32.to_le_bytes()); // HasLinkInfo
        let path_bytes = b"D:\\Samples\\909\0";
        let info_hdr = 28u32;
        let info_size = info_hdr + path_bytes.len() as u32 + 1;
        let mut info = vec![0u8; info_size as usize];
        info[0..4].copy_from_slice(&info_size.to_le_bytes());
        info[4..8].copy_from_slice(&info_hdr.to_le_bytes());
        info[8..12].copy_from_slice(&1u32.to_le_bytes()); // VolumeIDAndLocalBasePath
        info[0x10..0x14].copy_from_slice(&info_hdr.to_le_bytes());
        let suffix_off = info_hdr + path_bytes.len() as u32;
        info[0x18..0x1C].copy_from_slice(&suffix_off.to_le_bytes());
        info[info_hdr as usize..info_hdr as usize + path_bytes.len()].copy_from_slice(path_bytes);
        lnk.extend_from_slice(&info);
        assert_eq!(
            places::win_cfb_lnk::parse_lnk_target_path(&lnk).as_deref(),
            Some(r"D:\Samples\909")
        );

        // Valid synthetic macOS `book` blob with path components ["Users", "alex", "Beats"].
        let mut blob = vec![0u8; 48];
        blob[0..4].copy_from_slice(b"book");
        blob[12..16].copy_from_slice(&48u32.to_le_bytes()); // header_size = 48
        let mut body = Vec::new();
        body.extend_from_slice(&0u32.to_le_bytes()); // placeholder for first_toc_rel
        let mut str_offs = Vec::new();
        for comp in ["Users", "alex", "Beats"] {
            let off = body.len() as u32;
            str_offs.push(off);
            body.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            body.extend_from_slice(&0x0101u32.to_le_bytes());
            body.extend_from_slice(comp.as_bytes());
            while body.len() % 4 != 0 {
                body.push(0);
            }
        }
        let arr_off = body.len() as u32;
        body.extend_from_slice(&((str_offs.len() * 4) as u32).to_le_bytes());
        body.extend_from_slice(&0x0601u32.to_le_bytes());
        for off in &str_offs {
            body.extend_from_slice(&off.to_le_bytes());
        }
        let toc_off = body.len() as u32;
        body[0..4].copy_from_slice(&toc_off.to_le_bytes());
        body.extend_from_slice(&32u32.to_le_bytes()); // toc size
        body.extend_from_slice(&0xFFFF_FFFEu32.to_le_bytes()); // toc type
        body.extend_from_slice(&0u32.to_le_bytes()); // flags
        body.extend_from_slice(&0u32.to_le_bytes()); // next_rel
        body.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        body.extend_from_slice(&0x1004u32.to_le_bytes()); // kBookmarkPath
        body.extend_from_slice(&arr_off.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        blob.extend_from_slice(&body);
        assert_eq!(
            places::mac_sfl::parse_macos_bookmark_path(&blob),
            Some(PathBuf::from("/Users/alex/Beats"))
        );
    }

    #[test]
    fn layered_esc_and_multi_pass_import_sample_workflow() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("kick_01.wav"), b"RIFF").expect("write");
        std::fs::write(dir.path().join("snare_01.wav"), b"RIFF").expect("write");
        std::fs::write(dir.path().join("notes.txt"), b"hi").expect("write");

        let mut cfg = ExplorerConfig::new(
            "Import Sample",
            "Import",
            ExplorerMode::ImportSample,
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;
        cfg.filter = EntryFilter::extensions("Audio", &["wav"]).with_policy(FilterPolicy::Dim);

        let frame = Rect::new(0, 0, 120, 36);
        let mut state = ExplorerState::open_sync(cfg);

        // Press `/` -> type "kick" -> Enter commits filter -> `m` marks kick_01.wav!
        state.handle_input(key(KeyCode::Char('/')), frame, 10);
        for c in "kick".chars() {
            state.handle_input(key(KeyCode::Char(c)), frame, 20);
        }
        state.handle_input(key(KeyCode::Enter), frame, 30);
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::List));
        state.handle_input(key(KeyCode::Char('m')), frame, 40);
        assert_eq!(state.marked_count(), 1);

        // Esc Layer 3 clears filter while RETAINING the marked kick!
        let out = state.handle_input(key(KeyCode::Esc), frame, 50);
        assert_eq!(out, ExplorerOutcome::Dirty);
        assert!(state.filter_query().is_empty());
        assert_eq!(state.marked_count(), 1);

        // Second pass: `/` -> "snare" -> Enter -> `m` marks snare too -> Enter imports BOTH!
        state.handle_input(key(KeyCode::Char('/')), frame, 60);
        for c in "snare".chars() {
            state.handle_input(key(KeyCode::Char(c)), frame, 70);
        }
        state.handle_input(key(KeyCode::Enter), frame, 80);
        state.handle_input(key(KeyCode::Char('m')), frame, 90);
        assert_eq!(state.marked_count(), 2);

        let out = state.handle_input(key(KeyCode::Enter), frame, 100);
        match out {
            ExplorerOutcome::Confirmed(paths) => assert_eq!(paths.len(), 2),
            other => panic!("expected Confirmed(2 paths), got {other:?}"),
        }
    }

    #[test]
    fn open_set_enter_vs_l_and_mouse_back_forward_side_buttons() {
        let dir = tempfile::tempdir().expect("tempdir");
        let set_dir = dir.path().join("club-night");
        std::fs::create_dir(&set_dir).expect("mkdir");
        std::fs::write(set_dir.join("rustel-set.json"), b"{}").expect("manifest");
        std::fs::write(set_dir.join("01-intro.strudel"), b"s(\"bd\")").expect("score");

        let mut cfg = ExplorerConfig::new(
            "Open Set",
            "Open Set",
            ExplorerMode::OpenSet,
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;

        let frame = Rect::new(0, 0, 120, 36);
        let mut state = ExplorerState::open_sync(cfg);

        // `l` ALWAYS browses inside even a Rustel Set folder!
        assert_eq!(
            state.handle_input(key(KeyCode::Char('l')), frame, 10),
            ExplorerOutcome::Dirty
        );
        assert_eq!(state.current_dir(), set_dir.as_path());

        // Hardware Mouse Back side button (Logitech G203 XButton1) returns to parent!
        state.handle_input(
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::Down(ExplorerMouseButton::Back),
                column: 50,
                row: 15,
                modifiers: KeyModifiers::NONE,
            }),
            frame,
            20,
        );
        assert_eq!(state.current_dir(), dir.path());

        // Hardware Mouse Forward side button returns into `club-night`!
        state.handle_input(
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::Down(ExplorerMouseButton::Forward),
                column: 50,
                row: 15,
                modifiers: KeyModifiers::NONE,
            }),
            frame,
            30,
        );
        assert_eq!(state.current_dir(), set_dir.as_path());

        // Go back with `H`, then Enter on `[SET] club-night` opens the Set immediately!
        state.handle_input(key(KeyCode::Char('H')), frame, 40);
        assert_eq!(state.current_dir(), dir.path());
        assert_eq!(
            state.handle_input(key(KeyCode::Enter), frame, 50),
            ExplorerOutcome::Confirmed(vec![set_dir])
        );
    }

    #[test]
    fn save_as_auto_extension_overwrite_confirm_defaults_to_cancel_and_backdrop_click() {
        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("groove.strudel");
        std::fs::write(&existing, b"s(\"bd\")").expect("write");

        let mut cfg = ExplorerConfig::new(
            "Save Score As",
            "Save",
            ExplorerMode::SaveAs {
                default_name: "groove.strudel".to_owned(),
                extensions: vec![
                    ExtensionOption::new(".strudel", "Strudel (.strudel)"),
                    ExtensionOption::new(".tidal", "Tidal (.tidal)"),
                ],
                selected_extension: 0,
                confirm_overwrite: true,
            },
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;

        let frame = Rect::new(0, 0, 120, 36);
        let mut state = ExplorerState::open_sync(cfg);

        // Press Enter -> triggers OverwriteConfirm with Cancel focused by default!
        assert_eq!(
            state.handle_input(key(KeyCode::Enter), frame, 10),
            ExplorerOutcome::Dirty
        );
        assert!(matches!(
            state.sub_dialog(),
            SubDialog::OverwriteConfirm {
                focus_replace: false,
                ..
            }
        ));

        // Accidental second Enter cancels overwrite safely!
        assert_eq!(
            state.handle_input(key(KeyCode::Enter), frame, 20),
            ExplorerOutcome::Dirty
        );
        assert_eq!(state.sub_dialog(), &SubDialog::None);

        // Clicking dimmed backdrop at (0, 0) dismisses cleanly; drag-out release does NOT!
        let mut buf = Buffer::empty(frame);
        let (modal_rect, _) = render(&mut state, frame, &mut buf);
        assert!(modal_rect.x > 0 && modal_rect.y > 0);

        // Press inside modal, release on backdrop (0, 0) -> MUST NOT close!
        state.handle_input(
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::Down(ExplorerMouseButton::Left),
                column: modal_rect.x + 2,
                row: modal_rect.y + 2,
                modifiers: KeyModifiers::NONE,
            }),
            frame,
            30,
        );
        assert_eq!(
            state.handle_input(
                ExplorerInput::Mouse(ExplorerMouseEvent {
                    kind: ExplorerMouseKind::Up(ExplorerMouseButton::Left),
                    column: 0,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                }),
                frame,
                40,
            ),
            ExplorerOutcome::None
        );

        // Fresh click directly on backdrop (0, 0) -> closes immediately!
        let (down, _up) = mouse_click(0, 0);
        assert_eq!(
            state.handle_input(down, frame, 50),
            ExplorerOutcome::Dismissed
        );
    }

    #[test]
    fn manual_audition_never_auto_plays_and_ignores_space_repeat() {
        struct MockAudioPreview;
        impl PreviewProvider for MockAudioPreview {
            fn name(&self) -> &'static str {
                "mock-audio"
            }
            fn priority(&self) -> i32 {
                100
            }
            fn supports(&self, path: &Path, is_dir: bool, _: bool) -> bool {
                !is_dir && path.extension().and_then(|e| e.to_str()) == Some("wav")
            }
            fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
                Some(PreviewDocument {
                    title: "kick.wav".to_owned(),
                    audio_action: Some(PreviewAudioAction {
                        path: ctx.path.to_path_buf(),
                        summary: "0.4s".to_owned(),
                    }),
                    ..PreviewDocument::default()
                })
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a_kick.wav");
        let b = dir.path().join("b_snare.wav");
        std::fs::write(&a, b"RIFF").expect("write");
        std::fs::write(&b, b"RIFF").expect("write");

        let mut reg = PreviewRegistry::with_builtins();
        reg.register(Arc::new(MockAudioPreview));

        let mut cfg = ExplorerConfig::new(
            "Import Sample",
            "Import",
            ExplorerMode::ImportSample,
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;
        cfg.previews = Arc::new(reg);

        let frame = Rect::new(0, 0, 120, 36);
        let mut state = ExplorerState::open_sync(cfg);

        // Moving with `j` MUST NOT trigger audition!
        assert_eq!(
            state.handle_input(key(KeyCode::Char('j')), frame, 10),
            ExplorerOutcome::Dirty
        );
        // Pressing `Space` triggers manual audition for b_snare.wav.
        assert_eq!(
            state.handle_input(key(KeyCode::Char(' ')), frame, 20),
            ExplorerOutcome::AuditionToggle(b.clone())
        );
        // KeyRepeat on `Space` is swallowed (never stutters/stops!).
        assert_eq!(
            state.handle_input(key_repeat(KeyCode::Char(' ')), frame, 30),
            ExplorerOutcome::None
        );
        // Moving cursor with `k` immediately stops audition (does NOT auto-play `a`!).
        assert_eq!(
            state.handle_input(key(KeyCode::Char('k')), frame, 40),
            ExplorerOutcome::AuditionStop
        );
        // Pressing Ctrl+L / FocusLost never closes modal.
        assert_eq!(
            state.handle_input(ExplorerInput::FocusLost, frame, 50),
            ExplorerOutcome::Dirty
        );
        assert_eq!(
            state.handle_input(
                key_mod(KeyCode::Char('l'), KeyModifiers::CONTROL),
                frame,
                60
            ),
            ExplorerOutcome::Dirty
        );
        assert!(state.is_editing_path());
    }

    #[test]
    fn renders_cleanly_at_wide_medium_narrow_and_tiny_sizes() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("demo.strudel"), b"s(\"bd\")").expect("write");
        let mut cfg = ExplorerConfig::new(
            "Open Score",
            "Open",
            ExplorerMode::OpenFile,
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;
        let mut state = ExplorerState::open_sync(cfg);

        for (w, h) in [(140, 40), (84, 28), (60, 22), (20, 8)] {
            let frame = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(frame);
            let (modal, _) = render(&mut state, frame, &mut buf);
            assert!(modal.width <= w && modal.height <= h);
        }
    }

    #[test]
    fn wheel_scroll_persists_across_render_and_sub_dialog_blocks_click_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..30 {
            std::fs::write(
                dir.path().join(format!("track_{i:02}.strudel")),
                b"s(\"bd\")",
            )
            .expect("write");
        }

        let mut cfg = ExplorerConfig::new(
            "Save Score As",
            "Save",
            ExplorerMode::SaveAs {
                default_name: "track_00.strudel".to_owned(),
                extensions: vec![ExtensionOption::new(".strudel", "Strudel (.strudel)")],
                selected_extension: 0,
                confirm_overwrite: true,
            },
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;

        let frame = Rect::new(0, 0, 120, 24);
        let mut state = ExplorerState::open_sync(cfg);
        let mut buf = Buffer::empty(frame);
        let _ = render(&mut state, frame, &mut buf);
        let lay = layout::compute(frame, &state);
        assert_eq!(state.list_scroll(), 0);

        // Scroll wheel down over the file list -> must stay scrolled even after render()!
        state.handle_input(
            ExplorerInput::Mouse(ExplorerMouseEvent {
                kind: ExplorerMouseKind::ScrollDown,
                column: lay.list_rows.x + 2,
                row: lay.list_rows.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            frame,
            10,
        );
        assert!(state.list_scroll() > 0, "wheel scrolled list down");
        let scrolled = state.list_scroll();
        let _ = render(&mut state, frame, &mut buf);
        assert_eq!(
            state.list_scroll(),
            scrolled,
            "render() must NOT snap wheel scroll back to list_selected"
        );

        // Trigger OverwriteConfirm -> hit_test must block click-through to list rows behind it!
        state.handle_input(key(KeyCode::Enter), frame, 20);
        assert!(matches!(
            state.sub_dialog(),
            SubDialog::OverwriteConfirm { .. }
        ));
        let sub_lay = layout::compute(frame, &state);
        let sub_rect = sub_lay.sub_dialog_rect.expect("sub dialog rect");
        assert_eq!(
            sub_lay.hit_test(sub_rect.x + 1, sub_rect.y + 1),
            layout::HitTarget::SubDialogBody
        );
        // Outside sub-dialog (even over file list behind it) must map to Backdrop, never FileListRow.
        assert_eq!(
            sub_lay.hit_test(lay.list_rows.x + 1, lay.list_rows.y),
            layout::HitTarget::Backdrop
        );
    }

    #[test]
    fn neovim_kitty_modifier_chord_alt_preview_scroll_and_altgr_input() {
        use crossterm::event::ModifierKeyCode;

        let dir = tempfile::tempdir().expect("tempdir");
        let big = (0..60)
            .map(|i| format!("line {i:02} hello world"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("long.txt"), big).expect("write");

        let mut cfg = ExplorerConfig::new(
            "Open File",
            "Open",
            ExplorerMode::OpenFile,
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;

        let wide = Rect::new(0, 0, 120, 32);
        let mut state = ExplorerState::open_sync(cfg);

        // Ctrl+W followed by Kitty standalone Modifier event then `l` cleanly focuses Preview!
        state.handle_input(key_mod(KeyCode::Char('w'), KeyModifiers::CONTROL), wide, 10);
        assert_eq!(state.pending_prefix(), state::PendingPrefix::CtrlW);
        state.handle_input(
            key(KeyCode::Modifier(ModifierKeyCode::LeftControl)),
            wide,
            12,
        );
        assert_eq!(state.pending_prefix(), state::PendingPrefix::CtrlW);
        state.handle_input(key(KeyCode::Char('l')), wide, 15);
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::Preview));

        // Alt+Down and Alt+Up scroll preview symmetrically without ascending out of current_dir!
        let start_dir = state.current_dir().to_path_buf();
        state.handle_input(key_mod(KeyCode::Down, KeyModifiers::ALT), wide, 20);
        assert!(state.preview_body_scroll() > 0);
        state.handle_input(key_mod(KeyCode::Up, KeyModifiers::ALT), wide, 25);
        assert_eq!(state.preview_body_scroll(), 0);
        assert_eq!(state.current_dir(), start_dir.as_path());

        // On Narrow tier, Tab must NEVER focus hidden Sidebar or Preview!
        let narrow = Rect::new(0, 0, 60, 22);
        state.handle_input(key(KeyCode::Tab), narrow, 30);
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::List));

        // Windows/EU AltGr (`CONTROL | ALT`) printable symbols type normally into Filter!
        state.handle_input(key(KeyCode::Char('/')), wide, 40);
        state.handle_input(
            key_mod(
                KeyCode::Char('@'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
            wide,
            45,
        );
        assert_eq!(state.filter_query(), "@");
    }

    #[test]
    fn os_parsers_utf8_truncation_and_folder_cta_edge_cases() {
        // KDE XBEL with <bookmarks> wrapper and self-closing <bookmark .../>
        let xbel = r#"<xbel><bookmarks>
<bookmark href="file:///home/alex/SelfClosed"/>
<bookmark href="file:///home/alex/Named"><title>My Packs</title></bookmark>
</bookmarks></xbel>"#;
        let kde = places::linux_parsers::parse_kde_xbel(xbel);
        assert_eq!(kde.len(), 2);
        assert_eq!(kde[0].path, PathBuf::from("/home/alex/SelfClosed"));
        assert_eq!(kde[1].label, "My Packs");

        // PlainTextPreviewProvider truncating in the middle of multi-byte UTF-8 must stay valid!
        let dir = tempfile::tempdir().expect("tempdir");
        let utf8_file = dir.path().join("emoji.txt");
        let content = "a".repeat(60) + "🎵🎵🎵🎵";
        std::fs::write(&utf8_file, content.as_bytes()).expect("write");
        let reg = PreviewRegistry::with_builtins();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctx = PreviewContext {
            path: &utf8_file,
            is_dir: false,
            is_set_folder: false,
            file_size: Some(content.len() as u64),
            max_bytes: 62, // lands right inside the first 4-byte 🎵
            selected_sub_item: 0,
            palette: ExplorerPalette::default(),
            unicode_symbols: true,
            cancelled: &cancel,
        };
        let doc = reg.load(&ctx);
        assert!(doc.truncated);
        let rendered: String = doc
            .body
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(
            !rendered.contains('\u{FFFD}'),
            "must not split UTF-8 codepoint: {rendered:?}"
        );

        // OpenSet mode must NOT confirm a regular non-set subfolder on `o` / CTA!
        let regular_sub = dir.path().join("regular-folder");
        std::fs::create_dir(&regular_sub).expect("mkdir");
        let mut cfg = ExplorerConfig::new(
            "Open Set",
            "Open Set",
            ExplorerMode::OpenSet,
            dir.path().to_path_buf(),
        );
        cfg.include_os_places = false;
        let frame = Rect::new(0, 0, 120, 32);
        let mut state = ExplorerState::open_sync(cfg);
        assert!(!state.primary_button_enabled());
        assert_eq!(
            state.handle_input(key(KeyCode::Char('o')), frame, 10),
            ExplorerOutcome::Dirty
        );
        assert!(state.error_message().is_some());
    }

    #[test]
    fn full_keyboard_only_navigation_covers_every_control() {
        struct ManyPlaces(Vec<PlaceItem>);
        impl PlaceProvider for ManyPlaces {
            fn places(&self) -> Vec<PlaceItem> {
                self.0.clone()
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let sub_a = root.join("alpha");
        let sub_b = root.join("beta");
        std::fs::create_dir_all(&sub_a).expect("alpha");
        std::fs::create_dir_all(&sub_b).expect("beta");
        std::fs::write(root.join("track.strudel"), "$: s(\"bd\")\n").expect("strudel");
        std::fs::write(root.join("notes.txt"), "hello world\n").expect("txt");
        std::fs::write(sub_a.join("inside.strudel"), "$: s(\"cp\")\n").expect("inside");

        // Create 12 sidebar places so Sidebar paging (`PageDown`/`PageUp`/`Ctrl+D`/`Ctrl+U`) is exercised.
        let mut places = Vec::new();
        for i in 0..12 {
            let p = if i % 2 == 0 {
                sub_a.clone()
            } else {
                sub_b.clone()
            };
            places.push(PlaceItem::new(
                format!("Place {i:02}"),
                p,
                if i < 4 {
                    PlaceSection::PinnedApp
                } else {
                    PlaceSection::Favorites
                },
                PlaceIcon::Folder,
            ));
        }

        // --- 1. OpenFile with unlocked filter + all-pane shortcuts + responsive drawers + Help ---
        let mut cfg = ExplorerConfig::new(
            "Open Score",
            "Open",
            ExplorerMode::OpenFile,
            root.to_path_buf(),
        );
        cfg.include_os_places = false;
        cfg.app_places = Some(Arc::new(ManyPlaces(places)));
        cfg.filter = EntryFilter {
            extensions: vec!["strudel".into()],
            label: Some("Scores".into()),
            policy: FilterPolicy::Hide,
            locked: false,
            ..EntryFilter::default()
        };

        let wide = Rect::new(0, 0, 120, 32);
        let medium = Rect::new(0, 0, 84, 24);
        let narrow = Rect::new(0, 0, 62, 20);
        let mut state = ExplorerState::open_sync(cfg);

        // `notes.txt` is initially hidden by FilterPolicy::Hide.
        assert!(
            !state
                .visible_rows()
                .iter()
                .filter_map(|r| state.entry_at_visible(r.entry_index))
                .any(|e| e.name == "notes.txt")
        );
        // Press `f` to toggle All Files -> `notes.txt` becomes visible!
        state.handle_input(key(KeyCode::Char('f')), wide, 10);
        assert_eq!(state.filter_chip_label(), "All Files");
        assert!(
            (0..state.visible_row_count())
                .filter_map(|i| state.entry_at_visible(i))
                .any(|e| e.name == "notes.txt"),
            "`f` must reveal filtered-out files"
        );
        // Second `f` restores filter!
        state.handle_input(key(KeyCode::Char('f')), wide, 20);
        assert!(state.filter_chip_label().starts_with("Scores"));

        // Press `?` -> opens Help overlay; `Esc` closes ONLY Help (never dismisses explorer!).
        assert_eq!(
            state.handle_input(key(KeyCode::Char('?')), wide, 30),
            ExplorerOutcome::Dirty
        );
        assert_eq!(*state.sub_dialog(), SubDialog::Help);
        assert_eq!(
            state.handle_input(key(KeyCode::Esc), wide, 40),
            ExplorerOutcome::Dirty
        );
        assert_eq!(*state.sub_dialog(), SubDialog::None);

        // Focus Sidebar via `Shift+Tab`, test `PageDown`/`Ctrl+D`/`Ctrl+U`/`PageUp`/`G`/`gg`.
        state.handle_input(key(KeyCode::BackTab), wide, 50);
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::Sidebar));
        state.handle_input(key(KeyCode::Char('G')), wide, 60);
        let last_sb = state.sidebar_selected();
        assert!(last_sb > 0);
        state.handle_input(key(KeyCode::PageUp), wide, 70);
        assert!(state.sidebar_selected() < last_sb);
        state.handle_input(key_mod(KeyCode::Char('d'), KeyModifiers::CONTROL), wide, 80);
        let after_d = state.sidebar_selected();
        state.handle_input(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL), wide, 90);
        assert!(state.sidebar_selected() <= after_d);
        state.handle_input(key(KeyCode::Home), wide, 100);
        assert_eq!(state.sidebar_selected(), 0);

        // Activate place 0 (`sub_a`) via Enter from Sidebar -> navigates and focuses List.
        state.handle_input(key(KeyCode::Enter), wide, 110);
        assert_eq!(state.current_dir(), sub_a);
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::List));

        // Switch to Preview via `Tab`, then use cross-pane `H` (Back) and `L` (Forward) & `s` (Sort)!
        state.handle_input(key(KeyCode::Tab), wide, 120);
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::Preview));
        state.handle_input(key(KeyCode::Char('H')), wide, 130);
        assert_eq!(state.current_dir(), root, "`H` works from Preview pane");
        state.handle_input(key(KeyCode::Char('L')), wide, 140);
        assert_eq!(state.current_dir(), sub_a, "`L` works from Preview pane");
        state.handle_input(key(KeyCode::Backspace), wide, 150);
        assert_eq!(
            state.current_dir(),
            root,
            "`Backspace` ascends from Preview pane"
        );
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::List));

        // Medium tier: `b` opens Sidebar drawer AND focuses Sidebar; `Esc` closes ONLY drawer!
        state.handle_input(key(KeyCode::Char('b')), medium, 160);
        assert!(state.sidebar_drawer_open());
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::Sidebar));
        assert_eq!(
            state.handle_input(key(KeyCode::Esc), medium, 170),
            ExplorerOutcome::Dirty
        );
        assert!(!state.sidebar_drawer_open());
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::List));

        // Narrow tier: `p` opens Preview drawer AND focuses Preview; `h` closes drawer back to List!
        state.handle_input(key(KeyCode::Char('p')), narrow, 180);
        assert!(state.preview_drawer_open());
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::Preview));
        state.handle_input(key(KeyCode::Char('h')), narrow, 190);
        assert!(!state.preview_drawer_open());
        assert_eq!(state.focus(), ExplorerFocus::Navigation(Pane::List));

        // --- 2. SaveAs mode: Format dropdown via F4 / Ctrl+E / Alt+Down / e + OverwriteConfirm ---
        let existing = root.join("existing.tidal");
        std::fs::write(&existing, "d1 $ s \"bd\"\n").expect("existing");
        let mut save_cfg = ExplorerConfig::new(
            "Save Score As",
            "Save",
            ExplorerMode::SaveAs {
                default_name: "existing.strudel".into(),
                extensions: vec![
                    ExtensionOption::new(".strudel", "Strudel (.strudel)"),
                    ExtensionOption::new(".tidal", "Tidal (.tidal)"),
                    ExtensionOption::new(".mondo", "Mondo (.mondo)"),
                ],
                selected_extension: 0,
                confirm_overwrite: true,
            },
            root.to_path_buf(),
        );
        save_cfg.include_os_places = false;
        let mut save = ExplorerState::open_sync(save_cfg);
        assert_eq!(save.focus(), ExplorerFocus::TextEdit(TextField::Filename));

        // `F4` opens Format dropdown from Filename!
        save.handle_input(key(KeyCode::F(4)), wide, 200);
        assert_eq!(*save.sub_dialog(), SubDialog::ExtensionDropdown);
        save.handle_input(key(KeyCode::End), wide, 210);
        save.handle_input(key(KeyCode::Char(' ')), wide, 220);
        assert_eq!(*save.sub_dialog(), SubDialog::None);
        assert_eq!(save.filename_input().text(), "existing.mondo");

        // `Alt+Down` opens Format dropdown from Filename!
        save.handle_input(key_mod(KeyCode::Down, KeyModifiers::ALT), wide, 230);
        assert_eq!(*save.sub_dialog(), SubDialog::ExtensionDropdown);
        save.handle_input(key(KeyCode::Esc), wide, 240);
        assert_eq!(*save.sub_dialog(), SubDialog::None);

        // `Ctrl+E` opens Format dropdown -> pick `.tidal` (index 1).
        save.handle_input(
            key_mod(KeyCode::Char('e'), KeyModifiers::CONTROL),
            wide,
            250,
        );
        assert_eq!(*save.sub_dialog(), SubDialog::ExtensionDropdown);
        save.handle_input(key(KeyCode::Home), wide, 260);
        save.handle_input(key(KeyCode::Down), wide, 270);
        save.handle_input(key(KeyCode::Enter), wide, 280);
        assert_eq!(save.filename_input().text(), "existing.tidal");

        // Leave Filename via Esc -> `e` in Navigation also opens Format dropdown!
        save.handle_input(key(KeyCode::Esc), wide, 290);
        assert_eq!(save.focus(), ExplorerFocus::Navigation(Pane::List));
        save.handle_input(key(KeyCode::Char('e')), wide, 300);
        assert_eq!(*save.sub_dialog(), SubDialog::ExtensionDropdown);
        save.handle_input(key(KeyCode::Esc), wide, 310);

        // `o` in SaveAs confirms -> hits OverwriteConfirm; `n` cancels safely!
        save.handle_input(key(KeyCode::Char('o')), wide, 320);
        assert!(matches!(
            save.sub_dialog(),
            SubDialog::OverwriteConfirm {
                focus_replace: false,
                ..
            }
        ));
        save.handle_input(key(KeyCode::Char('n')), wide, 330);
        assert_eq!(*save.sub_dialog(), SubDialog::None);

        // Confirm again -> `Tab` focuses Replace -> `Space` confirms overwrite!
        save.handle_input(key(KeyCode::Char('o')), wide, 340);
        save.handle_input(key(KeyCode::Tab), wide, 350);
        assert_eq!(
            save.handle_input(key(KeyCode::Char(' ')), wide, 360),
            ExplorerOutcome::Confirmed(vec![existing])
        );
    }

    #[test]
    fn conhost_ascii_mode_renders_zero_non_ascii_or_tofu_glyphs() {
        struct AllIconPlaces(PathBuf);
        impl PlaceProvider for AllIconPlaces {
            fn places(&self) -> Vec<PlaceItem> {
                let icons = [
                    ("Set", PlaceIcon::Set),
                    ("Audio", PlaceIcon::Audio),
                    ("Plugin", PlaceIcon::Plugin),
                    ("Recent", PlaceIcon::Recent),
                    ("Home", PlaceIcon::Home),
                    ("Folder", PlaceIcon::Folder),
                    ("Pin", PlaceIcon::Pin),
                    ("Drive", PlaceIcon::Drive),
                    ("Net", PlaceIcon::Network),
                ];
                icons
                    .into_iter()
                    .map(|(lbl, icon)| {
                        PlaceItem::new(lbl, self.0.clone(), PlaceSection::PinnedApp, icon)
                    })
                    .collect()
            }
        }

        struct RichAudioPreview;
        impl PreviewProvider for RichAudioPreview {
            fn name(&self) -> &'static str {
                "test-rich-audio"
            }
            fn priority(&self) -> i32 {
                100
            }
            fn supports(&self, path: &Path, is_dir: bool, _is_set: bool) -> bool {
                !is_dir && path.extension().and_then(|e| e.to_str()) == Some("wav")
            }
            fn load(&self, ctx: &PreviewContext<'_>) -> Option<PreviewDocument> {
                let sep = if ctx.unicode_symbols { "·" } else { "|" };
                Some(PreviewDocument {
                    title: "kick.wav".to_owned(),
                    badges: vec![PreviewBadge::new("WAV", BadgeTone::Ok)],
                    metadata: vec![("Format".to_owned(), format!("48 kHz {sep} 16-bit"))],
                    audio_action: Some(PreviewAudioAction {
                        path: ctx.path.to_path_buf(),
                        summary: "kick.wav".to_owned(),
                    }),
                    items_header: Some(format!("Samples (2) {sep} [ / ]")),
                    items: vec![
                        PreviewSelectableItem {
                            label: "kick.wav".into(),
                            detail: "12 KB".into(),
                            path: ctx.path.to_path_buf(),
                            badge: Some("WAV".into()),
                        },
                        PreviewSelectableItem {
                            label: "snare.wav".into(),
                            detail: "14 KB".into(),
                            path: ctx.path.to_path_buf(),
                            badge: Some("WAV".into()),
                        },
                    ],
                    waveform: Some(WaveformPreview {
                        peaks: vec![0.05, 0.2, 0.35, 0.5, 0.65, 0.8, 0.9, 1.0],
                        caption: Some("Peak: -1.0 dBFS".into()),
                    }),
                    body_header: Some("Info".into()),
                    body: vec![ratatui::text::Line::from("Sample ready")],
                    action_hint: Some("Space to audition".into()),
                    ..PreviewDocument::default()
                })
            }
        }

        fn assert_all_ascii(state: &mut ExplorerState, frame: Rect, label: &str) {
            let mut buf = Buffer::empty(frame);
            render(state, frame, &mut buf);
            for y in 0..frame.height {
                for x in 0..frame.width {
                    let sym = buf[(x, y)].symbol();
                    assert!(
                        sym.chars().all(|c| (' '..='~').contains(&c)),
                        "conhost ASCII mode leaked non-ASCII glyph {sym:?} at ({x},{y}) in {label}"
                    );
                }
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let deep = dir
            .path()
            .join("very-deep-parent-folder/nested-subfolder/sets");
        std::fs::create_dir_all(&deep).expect("deep");
        for i in 0..25 {
            std::fs::write(
                deep.join(format!("very_long_sample_filename_number_{i:02}.wav")),
                b"RIFF",
            )
            .expect("wav");
        }
        std::fs::write(deep.join("readme.txt"), "line 1\nline 2\n").expect("txt");

        let mut reg = PreviewRegistry::with_builtins();
        reg.register(Arc::new(RichAudioPreview));
        let frame = Rect::new(0, 0, 120, 32);

        // 1. ImportSample with all icons, scrollbar, waveform, audio Play/Stop, marks, filter, error, Help!
        let mut cfg = ExplorerConfig::new(
            "Import Sample",
            "Import",
            ExplorerMode::ImportSample,
            deep.clone(),
        );
        cfg.include_os_places = false;
        cfg.app_places = Some(Arc::new(AllIconPlaces(deep.clone())));
        cfg.previews = Arc::new(reg);
        cfg.unicode_symbols = false;
        cfg.filter = EntryFilter {
            extensions: vec!["wav".into()],
            label: Some("Audio".into()),
            policy: FilterPolicy::Hide,
            locked: false,
            ..EntryFilter::default()
        };
        cfg.hint = Some("Enter opens · l/→ enters · ↑↓ move · Esc closes".into());
        let mut state = ExplorerState::open_sync(cfg);
        assert_all_ascii(
            &mut state,
            frame,
            "initial 3-pane audio + waveform + scrollbar",
        );

        // Start manual audition (`[ # Stop (Space) ]` + `> ` gutter) + mark a row (`* `) + inline error (`! `).
        state.handle_input(key(KeyCode::Char(' ')), frame, 10);
        state.handle_input(key(KeyCode::Char('m')), frame, 20);
        state.set_error("Sample check error");
        assert_all_ascii(&mut state, frame, "auditioning + marked + error bar");

        // Active filter with clear button (`x `) + empty filtered state (`[ Clear Filter ]`).
        state.handle_input(key(KeyCode::Char('/')), frame, 30);
        for c in "zzzz-no-match".chars() {
            state.handle_input(key(KeyCode::Char(c)), frame, 35);
        }
        assert_all_ascii(&mut state, frame, "active filter + empty state");

        // Return to navigation, clear filter, open Help overlay.
        state.handle_input(key(KeyCode::Esc), frame, 40);
        state.handle_input(key(KeyCode::Esc), frame, 50);
        state.handle_input(key(KeyCode::Char('?')), frame, 60);
        assert_all_ascii(&mut state, frame, "Help sub-dialog");

        // 2. SaveAs with ExtensionDropdown, NewFolder, and OverwriteConfirm!
        let existing = deep.join("very_long_sample_filename_number_00.wav");
        let mut save_cfg = ExplorerConfig::new(
            "Save Score As",
            "Save",
            ExplorerMode::SaveAs {
                default_name: existing.file_name().unwrap().to_string_lossy().into_owned(),
                extensions: vec![
                    ExtensionOption::new(".wav", "WAV (.wav)"),
                    ExtensionOption::new(".strudel", "Strudel (.strudel)"),
                ],
                selected_extension: 0,
                confirm_overwrite: true,
            },
            deep,
        );
        save_cfg.include_os_places = false;
        save_cfg.unicode_symbols = false;
        let mut save = ExplorerState::open_sync(save_cfg);
        assert_all_ascii(&mut save, frame, "SaveAs bar");

        save.handle_input(key(KeyCode::F(4)), frame, 70);
        assert_all_ascii(&mut save, frame, "SaveAs ExtensionDropdown");
        save.handle_input(key(KeyCode::Esc), frame, 80);

        save.handle_input(key(KeyCode::F(7)), frame, 90);
        assert_all_ascii(&mut save, frame, "SaveAs NewFolder");
        save.handle_input(key(KeyCode::Esc), frame, 100);

        save.handle_input(key(KeyCode::Enter), frame, 110);
        assert!(matches!(
            save.sub_dialog(),
            SubDialog::OverwriteConfirm { .. }
        ));
        assert_all_ascii(&mut save, frame, "SaveAs OverwriteConfirm");
    }
}
