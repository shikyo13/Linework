# Linework 1.17.0 maintenance guide

[Documentation index](index.md) · [Five-minute orientation](Getting-started.md) · [Architecture diagrams](Architecture.drawio) · [Architecture](Architecture.md)

All paths are relative to the Linework baseline `b02c66450ad679f51068b398f78ea20401ad7aba` (`fix/recent-wipe`).

## Where to change what

| To change... | Primary file & function | Also touch (coupled files) | Verify with |
|---|---|---|---|
| Desktop CLI flags, `file:line:col` parsing, or single-instance window reuse | `src/main.rs` (`run`), `src/launch.rs` (`parse`, `forward`, `receive`) | `src/open_order.rs`, `src/preview_page.rs` (`--page-only`), `src/window_place.rs` | `cargo test --locked launch` and launch verification through the shared helper `tests/acceptance/linework_desktop_check.py` |
| Piece tree, 24 MiB paging boundary, line index, or `lwlines` cache | `crates/storage/src/lib.rs`, `tree.rs`, `source.rs`, `line_cache.rs`, `lead.rs` | `src/app.rs` (`PAGE = 384 KiB` viewport), `crates/cli/src/read.rs` (`lines`) | `cargo test --manifest-path crates/storage/Cargo.toml --locked` |
| Encoding sniff, UTF-16/codepage tables, Hex mode, or EOL conversion | `crates/storage/src/codec.rs`, `eol.rs`, `lib.rs` (`open_core`) | `crates/project/src/text.rs` (`open_text`), `crates/search/src/input.rs` | `cargo test --manifest-path crates/storage/Cargo.toml --test encodings` |
| Save tiers (checkpoint rename, delta `LWSAVE01`/TxF, atomic `ReplaceFileW`) | `crates/storage/src/lib.rs` (`save_internal`), `delta_save.rs`, `inplace.rs`, `transactional.rs`, `revision.rs`, `checkpoint.rs` | `crates/storage/src/save_journal.rs`, `write_lease.rs` (deny-write + `Uncut` mapping), `source_delta.rs` | `cargo test --manifest-path crates/storage/Cargo.toml --test conflict_copy --test disk_state` |
| Crash recovery (`LWR1..4`, `LWB3`, ReFS Clone), disk reload, or moved Redo | `crates/storage/src/recovery.rs`, `history.rs`, `kept.rs`, `src/checkpoint.rs` | `src/disk_changes.rs`, `src/reread.rs`, `src/redo.rs`, `src/places.rs` | `cargo test --locked disk_change` + `tests/acceptance/immediate_undo.py` + `recovery_long_path.py` |
| Search query planner, ignore rules, Win32 walker, or 4 MiB piece crew | `crates/search/src/matcher.rs`, `plan.rs` (`needs_whole_text`, `lines_stand_alone`), `walk.rs`, `crew.rs` (`found_work`), `pieces.rs`, `ignore.rs` (`Rules::parse_from`, `verdict`, `decide`) | `crates/search/src/options.rs`, `settings.rs`, `sweep.rs`, `read.rs`, `turns.rs` | `cargo test --manifest-path crates/search/Cargo.toml --locked` |
| Workspace buffer precedence, multi-file replace/undo, symbols, or builds | `crates/project/src/search.rs`, `search/large.rs`, `change.rs`, `symbols.rs` (`Index::definitions`, `references`, `complete`, `vocabulary`), `process.rs` | `src/search_panel.rs`, `src/project_ui.rs`, `crates/cli/src/main.rs` (`replace`/`undo`/`defs`/`uses`) | `cargo test --manifest-path crates/project/Cargo.toml --locked` |
| `lw` CLI routing, GNU file tools, `lw edit`, `lw sort`, `lw wait`, or MCP server | `crates/cli/src/main.rs` (`keep_notes`), `serve.rs` (`run`, `TOOLS`), `live.rs`, `editfile.rs`, `sort.rs`, `wait.rs` (`ReadDirectoryChangesW`, `poll`, `settle`), `batch.rs` | `crates/cli/src/help.rs`, `generate.rs`, `response_limit.rs`, `activity.rs` | `cargo test --manifest-path crates/cli/Cargo.toml --locked` |
| Scintilla/Lexilla FFI, language detection, Sublime v2 syntax, completion, spelling | `crates/editor/src/lib.rs`, `sci.rs`, `language.rs`, `grammar.rs`, `sublime_v2.rs`, `completion.rs`, `spelling.rs` | `crates/editor/src/style.rs`, `log.rs`, `folds.rs`, `history.rs`, `src/extension_document.rs` | `cargo test --manifest-path crates/editor/Cargo.toml --locked` |
| Notepad++ plugin bridge or Sublime Python host runtime | `src/npp.rs`, `src/npp/*.rs`, `src/npp_app.rs`, `src/sublime.rs`, `src/sublime_paged.rs` | `runtime/sublime/{host.py,sublime.py,sublime_plugin.py}`, `src/extension_document.rs` | `tests/acceptance/linework12_extension_acceptance.py` & `sublime_multi_selection.py` |
| WebView2 preview, CSP/DOM allowlist, `--page-only`, or edit cues | `src/preview.rs`, `src/preview_page.rs`, `src/preview_web.rs`, `src/edit_cues.rs` | `assets/preview.html`, `assets/preview-render.js` | `python tools/qa/polish_check.py` |
| Split panes, DirectComposition edge drag, chrome painting, or caret glide | `src/panes.rs`, `src/divider.rs`, `src/edge_drag.rs`, `src/edge_drag/*`, `src/frame_paint.rs`, `src/glide.rs` | `src/editor_resize.rs`, `src/chrome.rs`, `src/frame_controls.rs`, `src/scroll_bar.rs`, `src/minimap.rs` | `cargo test --locked tab_regressions` + visual check |
| Build scripts, Windows per-user MSI, or file associations | `Cargo.toml`, `build.rs`, `.cargo/config.toml`, `tools/build.ps1`, `installer/build.py` | `crates/cli/Cargo.toml`, `crates/editor/assets/languages.json`, `tools/qa/verify_msi.py` | `python installer/build.py` + `python tools/qa/verify_msi.py` |

## Change validation

| Area | Invariant | Related guide |
|---|---|---|
| Concurrent settings | Pruning a missing file preserves new paths from other windows. Explicit history clearing replaces both lists on the next successful save, including in the backup. | [Recent history](Desktop.md#recent-files-across-windows) |
| Large documents | A visible page does not define document length. Preserve buffer revisions, logical offsets, fold mappings and pending write ownership. | [Desktop](Desktop.md) and [Storage](Storage.md) |
| Search and replacement | Preserve the open-buffer overlay, query flags, incomplete results and journal consistency across preview, apply and undo. | [Workspace services](Projects.md) and [Search](Search.md) |
| Extension host | Requests and delayed results must remain associated with their originating document, revision and view. | [Editor](Editor.md) and [Desktop](Desktop.md) |
| Preview and split views | Exercise preview restarts and compositor handoff on Windows with two panes and different scroll positions. | [Desktop](Desktop.md) |
| Package | Verify both binaries, native libraries and per-user install behavior on a staged build. | [Verification](Verification.md) |

The settings merge uses `src/state.rs:486-583`. The targeted cases are in `src/state.rs:595-647` and `src/tab_regressions.rs:197-259`. The CLI has its own Cargo manifest. A successful desktop build alone leaves CLI-dependent sort behavior untested.
