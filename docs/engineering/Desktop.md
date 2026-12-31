# Linework 1.17.0 Windows desktop reference

[Project index](index.md) · [Architecture](Architecture.drawio)

Rust paths refer to `src/` unless marked as project root paths. The behavior described here comes from source inspection. The window tests identify expected outcomes. Runtime behavior and display performance remain unverified.

| Subject | Reference |
|---|---|
| Lifecycle | [Startup](#process-startup-and-window-reuse) · [Event delivery](#application-and-event-delivery) · [Placement and tabs](#window-placement-and-tab-continuity) · [Settings](#settings-and-local-files) |
| Data integrity | [Opening and undo](#open-edit-and-undo) · [Saving](#session-and-save-state) · [Recovery](#external-changes-and-recovery) · [Position mapping](#external-change-placement) · [Zero bytes](#long-runs-of-zero-bytes) |
| Editing | [Document-wide operations](#document-wide-editing) · [Selections](#native-selection-and-scrolling) · [Sorting](#large-selections-and-sorting) · [Navigation](#interaction-and-navigation) |
| Workspace | [Projects and tools](#workspace-data-and-commands) · [Search scope](#search-scope-and-review) · [Replacement](#search-reports-and-editing) · [Comparison](#file-comparison) |
| Integrations | [Native extensions](#native-extensions) · [Python packages](#python-package-integration) · [Document preview](#document-preview) · [Rendering](#window-input-and-rendering) |
| Verification | [Regression coverage](#regression-coverage) · [Guide corrections](#guide-corrections) · [Other findings](#other-source-findings) |

## Application and event delivery

`App` owns two editor panes, one hidden editor for operations on inactive documents, scratch documents for paged views, shared buffers, project reports and a queue of worker replies. A pane assignment stores a buffer ID. The active pane determines the current buffer. Each buffer tracks its own revision, native document, storage snapshot, per-pane view data, pending edits, save and recovery state. See `app.rs:12-14,82-142,160-343,366-378,571-594`.

| Path | Operation | Source |
|---|---|---|
| Initialization | Older preview widths become a share of remaining space. Invalid encoding detection settings fall back to Windows-1252. Storage receives the profile's `line-index` cache and `save-records` journal before files open. | `app.rs:346-365` |
| Session | The instance creates `sessions/<milliseconds>-<pid>/active.lock` with exclusive sharing, creates the reply channel and applies saved styles, dictionary, snippets and macro. | `app.rs:426-461,527-554` |
| Startup | Grammar loading precedes optional project indexing, draft pruning, restoration and launch targets. A directory replaces the root. The project root takes precedence over the current file's parent and the process working directory. | `app.rs:556-570,624-670` |
| Window messages | Notepad++ handling, drag handling and window chrome have precedence in that order. Close, timer, worker wake and macro tick enter the application queue. Destruction shuts down glide and edge input, releases controls and unregisters the launch endpoint. | `events.rs:154-227` |
| Editor notifications | The active binding resolves document identity. Paged edits carry physical positions and copied bytes. Resident modifications carry lengths and flags. The hidden editor records undo spans separately. | `events.rs:400-512` |
| Dispatch | Adjacent size updates coalesce. Dispatch groups queued edits by document for undo, then finishes paste, refreshes the preview and updates drag pictures. A separate drain handles pending edits before decisions about file changes. | `events.rs:134-153`, `app.rs:1303-1349`, `disk_changes.rs:163-170,227-239` |
| Worker completion | A sender enqueues a typed reply, then posts one outstanding `WORK_READY` wake. The wake owns a mutex around the window handle and pending flag. Dropping the application disarms all clones. Starting a job of the same kind signals cancellation on its predecessor. | `app.rs:49-81,160-227,604-623,1351-1355` |

## Open, edit and undo

1. Path keys prevent opening files under replacement, select existing buffers and suppress duplicate pending opens. A worker calls `Document::open_deferred` and returns an open result or missing path. File order uses a turn assigned at the request. See `app.rs:637-657,678-714,775-783`.
2. A sample of up to 8,192 bytes supplies language detection unless a valid stored language takes precedence. A document over 24 MiB opens paged. A smaller document, including exactly 24 MiB, loads into a shared native document with a save point. The cutoff uses `Document::len()`. A later reload can keep a short document paged to preserve history. See `app.rs:46-47,737-770`, `disk_changes.rs:274-293`.
3. A tab switch saves view state per pane and restores the saved view when its revision matches and no explicit offset takes precedence. A paged binding loads a nominal 384 KiB window starting up to one third of a page before the target, with additional alignment near line boundaries and UTF-8 edges. The projection distinguishes start and end offsets across hidden folds. See `app.rs:859-920,943-1027,1364-1398`, `events.rs:14-61`.
4. Resident edits synchronize to storage by replacing only the middle between equal ends. A paged edit first attempts preparation without copying. If a copy is necessary, both assigned editors become read-only until the worker returns. Escape signals cancellation. See `app.rs:1145-1216`, `actions.rs:82-89`.
5. Undo and redo requests wait behind a save or an outstanding redo placement. Follow mode prevents direct history changes. Paged history can cross a reload or request placement on a worker. Native history uses a visible editor or the hidden editor and updates bookmarks. See `actions.rs:585-596,763-839`, `disk_changes.rs:337-354`.

A complete resident read failure stops tab creation with an error. During paged binding, a window read error becomes an empty view at offset zero. An empty pane alone cannot establish an empty backing document. See `app.rs:754-760,962-979`.

### Position and selection semantics

| Operation | Semantics | Source |
|---|---|---|
| Bulk rewrite | Tracked points include bookmarks, fold edges, pane selections and visible line starts. A streaming rewrite updates those points in order. Inside replacements the distance from the start is clamped to the inserted length. Sorting can preserve a selected block and its direction. | `bulk.rs:14-121,122-180` |
| Extension edits | A checked change map validates old and new lengths, collapses interior points to the replacement start and drops intersecting folds. A replacement snapshot updates the revision, bookmarks and both bound carets. | `extension_document.rs:16-74,255-327` |
| Extension selections | Global UTF-8 byte pairs carry anchor followed by caret, primary pair first. Arrays over 65,536 ranges are rejected. Validation requires a caret, in-bounds endpoints and no distinct overlapping ranges. Native selections use the editor. Paged selections can use a storage selection set. | `extension_document.rs:3-6,78-254` |
| Navigation | Go To accepts a percentage, a byte offset prefixed by `@`, or a one-based line and optional column. Paged jumps can use a provisional line estimate. A zero-based column over 4,096 uses a worker with a request serial. | `actions.rs:874-951` |

## External changes and recovery

The normal disk check interval is 750 ms. Pending changes shorten the interval to 200 ms. Polling pauses during minimization or macro playback. Each eligible tab can have one outstanding probe so a blocked share does not delay local replies. Follow mode, saving, active preparation, pending global edits and an ongoing reread exclude a tab from ordinary polling. See `disk_changes.rs:8-26,116-162`.

| Condition | Outcome | Source |
|---|---|---|
| Nonempty file changing | A stable observation for 200 ms or three seconds since the first change permits a reread. Counting a large file can defer another read. Empty or missing files receive a three-second settling period. | `disk_changes.rs:78-104,182-196` |
| Dirty tab or deleted file | The text stays in memory. A status message records the difference. A clean file that still exists can be reread on a worker. | `disk_changes.rs:106-115,163-225` |
| Reply overtaken by editing | The handler drains pending edits and checks identity, revision, saving, follow mode and editing state. Automatic reload also checks dirty state and macro playback. A failed read schedules a ten-second retry. | `disk_changes.rs:227-267` |
| Native reload | More than 2,000 changes trigger an attempt to combine them. When eligible, a grouped replacement preserves pending redo or suspends displaced edits. Over 64 MiB of cumulative reload changes clears native undo on the in-place path. Whole-text loading starts fresh history. | `disk_changes.rs:22-26,274-316,383-446` |
| Save conflict | Save As is the default. Compare and Reload require an existing target. Overwrite or Recreate requires a writable target. Cancellation keeps the draft. | `dialogs.rs:30-94` |

A checkpoint records buffer IDs, revisions and dirty flags. Changed dirty documents produce `<id>-<revision>.lwr` files in the session directory. A worker writes the recovery data. The application then excludes closed tabs and removes references superseded by saves before storing `recovery.json`. A failed checkpoint at exit offers an explicit exit choice. The captured revision may be published while newer typing remains pending. See `checkpoint.rs:5-79,89-175`.

Pruning retains references from `settings.json`, `settings.bak` and active session manifests. A malformed reference source stops the pass. Only the current session and archived sessions are candidates. Archived sessions require access to their exclusive lock. Referenced recovery archives protect their `.lwbase` files. See `checkpoint.rs:180-283`.

## File comparison

`compare.rs:12-80,88-154,172-315,318-329` operates on two indexed storage documents. Equal ends are trimmed in 128 KiB blocks while retaining complete records. Regions within both 2 MiB and 24,000 lines per side use histogram diff. Larger regions use matching anchors near proportional line positions, then midpoint subdivision where possible. Arbitrary subdivision can affect hunk boundaries. Adjacent hunks coalesce.

The temporary index stores four little-endian 64-bit endpoints per hunk, before and after line ranges, at byte offset `32 × index`. Cancellation returns an interrupted error. Source tests reconstruct the revised bytes from hunks, cover mixed endings and widely separated changes, and expect cancellation before partial publication (`compare.rs:348-445`).

## Window, input and rendering

The command catalog specifies menu membership, defaults and overrides. Imported duplicate bindings resolve to the first entry. The palette combines built-ins with Notepad++ and Sublime commands. Search fields, macro playback, completion and snippet navigation can consume keys before general shortcut lookup. See `commands.rs:1-9,232-315`, `actions.rs:56-194,264-315`.

Named presets retain both light and dark colors. Five phrase slots per file accept terms up to 512 bytes. Untitled terms use a transient buffer key. High contrast restores system tooltip colors. See `appearance.rs:12-60,106-180,212-278`, `chrome.rs:319-338`.

The sidebar and preview divider use a separate input thread. A press receives an epoch so delayed captures cannot replace a new drag. The window thread prints visible panes and temporarily switches incompatible editor renderers to a DirectWrite device context. Direct3D 11 tries hardware then WARP. DirectComposition moves the snapshots by offsets and clips, while the window thread receives the most recent coordinate. Acknowledgement follows layout and redraw. A lost grip restores window painting. The window procedure also supports direct capture when handoff fails. See `edge_drag.rs:209-241,281-375,407-434,458-480,542-608,611-686,725-745`, `edge_drag/scene.rs:104-199,444-474`, `edge_drag/visual.rs:81-121,175-224`, `events.rs:228-280,323-348`, `editor_resize.rs:66-90`.

Undo, redo and paste feedback uses editor indicator 15. Up to 256 spans are drawn. A paged undo marks the reported position. A source jump can map across one recorded typed edit. A task toggle requires a current writable resident document and a recognized checkbox at the supplied offset. Source peeks require the current revision and return at most 4,096 bytes. See `edit_cues.rs:11-45,65-153,229-251,279-387,419-510`.

## Regression coverage

`app.rs:1451-1469` checks aligned page tails. `commands.rs:317-334` checks catalog and menu correspondence. `disk_change_regressions.rs:44-79,97-178,243-326,327-413,414-521,527-634` exercises blocked probes, partial writes, selection stability, unsaved edits, deletion and reappearance, hidden tabs, chosen encodings and history through size changes.

## Process startup and window reuse

`main.rs:50-134` selects per-monitor DPI handling. An initial `--page-only` starts the standalone viewer. The normal editor attempts launch forwarding before starting its own COM apartment. The local path constructs the window and application, initializes drag, caret and native extension support, paints, registers its endpoint, starts document loading and notifies plugins. A 140 ms timer drives periodic checks. The message loop drains application events, pumps extension requests and handles shortcuts. AltGr bypasses application shortcut translation. Character handling can route input to global selections or Markdown editing before native dispatch.

| Input or state | Result | Source |
|---|---|---|
| Existing literal name | Takes priority over interpreting a trailing positive `:line[:column]`. | `launch.rs:38-81` |
| Normal launch | A new window is the default. `--reuse-window` and `--new-window` select the policy. `--` ends option parsing. | `launch.rs:84-129` |
| Forwarded targets | Tagged `WM_COPYDATA` with identifier `0x4C574F31` carries JSON up to 1 MiB. Targets contain absolute UTF-16 path units, optional positions and a request time. Old timestamps fall back to current time. | `launch.rs:132-175` |
| Reuse candidate | A profile-specific mutex coordinates startup for up to ten seconds. Class and profile property select a window. The forwarding timeout is three seconds. After successful delivery and an acceptance reply, the sender requests restoration only for a minimized window and requests foreground activation. `--wait` waits for its process to end. A declined request proceeds locally. | `launch.rs:177-224,228-305` |
| Asynchronous completion | The request time and an ID order opens, keeping restored tabs ahead of explicit requests and the last requested tab in front. | `open_order.rs:7-72` |

The main thread checks the elapsed time after each worker reply and posts another wake when a drain reaches 32 replies or three milliseconds. One reply may itself exceed the interval. Directory enumeration cancels the preceding request, skips symbolic links and sorts directories first in a listing paged by 512 entries. Open results can prompt for binary or encoding handling. Line counting waits for paint with a one-second fallback, except for jumps requiring an index without a usable estimate. See `lifecycle.rs:905-1015,1053-1056,1114-1118,1435-1471,1813-1895`.

## Session and save state

| Transition | Conditions and effects | Source |
|---|---|---|
| Restore | Explicit launch targets limit restoration to drafts. Normal restoration includes prior files. A recovery candidate must be unlocked, open, undismissed and contain drafts or postdate the previous exit. The newest candidate takes priority. | `lifecycle.rs:8-101` |
| Recover | The session lock excludes another owner. Legacy recovery can detach a copy. Salvage marks missing ranges. Failure retains the candidate unless explicitly dismissed. | `lifecycle.rs:102-287` |
| Save | The before-save notification and text synchronization precede the worker. Bound editors become read-only. A normal save and a confirmed overwrite take separate storage paths. | `lifecycle.rs:345-424` |
| Save reply | Success adopts the saved result, restores the save point, notifies extensions and resumes queued actions. Failure clears queued history actions. An existing target can trigger a conflict dialog. | `lifecycle.rs:1897-1997` |
| Idle maintenance | A resident buffer over the threshold can become paged outside macro, save and follow activity. Dirty documents become eligible for checkpoint after a typing pause over 1.1 seconds or five seconds since scheduling, with a two-second minimum spacing. Follow checks run after 750 ms with one outstanding read, ignore stale replies, stop on error and move the view to the end on success. | `lifecycle.rs:1505-1529,1558-1581,1728-1757` |
| Exit | Preparation, document-wide edits, save, commit and checkpoint must settle first. Final persistence records preferences and pane state, then session closure and last exit. A failed snapshot requires an exit decision. | `lifecycle.rs:222-344` |

## Interaction and navigation

The frame shares layout with hit testing. Labeled painted controls receive native owner-drawn buttons for accessibility and keyboard navigation. F10, Tab, arrows, Enter, Down and Escape move between commands and menus. High contrast selects the system popup path. Repeated mnemonics cycle through matching commands. The picker supports substring and subsequence matching and displays up to 300 entries. See `frame.rs:101-175,508-566`, `frame_controls.rs:124-259,275-358`, `popup_menu.rs:46-76,358-449,456-616`, `forms.rs:214-296,588-699`.

Frame painting caches dimensions in 64-pixel increments and combines pending presentation work. A parked clock uses DWM synchronization and coalesces caret ticks. The native caret returns before the overlay disappears. A 600 ms watchdog handles stalls. Reduced motion suppresses caret animation. Paragraph focus covers a neighborhood of 400 lines on either side. Resident edit markers fade over ten seconds with a limit of 512 marks. See `frame_paint.rs:14-57,66-89,157-225,246-270`, `glide.rs:28-37,157-196,303-401,405-486`, `polish.rs:55-87,118-161,168-218,227-305`.

The sidebar width is bounded from 150 to 900. The preview reserves at least 160 with 340 reserved for text and defaults to 40 percent of available space. The minimap uses an 80 by 384 grid, native styles for resident documents and sparse 512-byte worker reads for large documents. Mapping uses line or byte positions, including byte mapping for a single long line. Split scrolling aligns logical top lines. Bookmarks use a 96-byte sample, checking original and length-adjusted locations before accepting a unique nearby match. See `panes.rs:5-45`, `minimap.rs:28-34,291-417,469-555`, `navigation.rs:68-134`, `places.rs:8-45,96-139`.

Imported syntax definitions use profile grammars in Sublime syntax format. Manual language selection takes priority. Otherwise the lowercase filename, extension and detection supply the language in order. Markdown editing supports list continuation, task resets, leaving empty quotes and toggling delimiters. Smart typing requires one resident selection outside macro playback. Matching considers up to 4,096 bytes. See `grammar_ui.rs:7-62`, `navigation.rs:3-14`, `mdsmart.rs:16-138,164-237,249-269,274-343`, `polish.rs:118-161,312-468`.

## Document-wide editing

Global selections live in storage. The application projects them through folds, keeps 32 selection history states and draws indicators 26 and 27. Results carry revisions to prevent application after edits. Searches accept up to 1 MiB of query text. Above 1,024 cursors the edit path can use a worker snapshot while further input queues. Case conversion allows 64 MiB per selection. Copy limits text to 32 MiB. See `global_edit.rs:327-363,421-450,484-548,585-635,726-826,859-919,921-1034,1036-1112,1344-1384`.

Line commands handle comments, sorting and deduplication. Large sorts can use the Linework command-line program. Other transforms enforce size and delimiter limits. Work above 512 KiB can move to a worker outside macro execution. Original line endings follow the output positions. See `line_tools.rs:4-85,136-224,232-311`.

Recorded native operations own their UTF-8 data. The record limit is 8 MiB, with 1 MiB for a find query. Playback groups undo, repeats between one and one million times or advances toward end of file, checks progress, yields after six milliseconds and can pause for asynchronous find. Escape interrupts playback. The manager displays 250 steps per page, supports additions up to 100,000 steps and accepts names of one to 160 bytes. See `macros.rs:13-85,96-198,201-291,369-468,471-510,513-592,594-659`, `macro_manager.rs:264-309,401-458,487-531`.

## Native extensions

The Notepad++ adapter discovers `plugins/<name>/<name>.dll` in the profile, skipping Config and disabled entries. Installation stages a DLL or matching folder, rejects reparse entries and archives a replaced package under Removed Plugins. Attachment failure supports restoration. Trusted libraries remain loaded in the application process. The Unicode contract uses `isUnicode`, `setInfo`, `getName`, `getFuncsArray`, `beNotified` and `messageProc`, with one to 4,096 commands. The adapter reports version 8.9.9 and implements a subset of messages. Docking uses a floating tool frame. See `npp.rs:86-196`, `npp_app.rs:4-24,64-148`, `npp/abi.rs:39-47,63-140`, `npp/messages.rs:264-368,424-458,516-560`, `npp/docking.rs:47-143`.

Callbacks collect changes and guard against command recursion. Paged documents omit native document notifications. Synchronous paged saves include a checkpoint. Hidden endpoints 720 and 721 translate Scintilla requests against the full document. A paged operation stages a per-document snapshot and change map. Data can spill above 8 MiB. Copy requests are bounded at 16 MiB and selections at 65,536. Search handles literal text with case and whole-word options. Unsupported operations report failure. Small pointers use a vector through 64 KiB. Larger pointers use read-only file mapping or a temporary terminated copy. The converter includes a separate path for version 4.7.0.0. See `npp.rs:217-329,342-442,473-488`, `npp_app.rs:169-209`, `npp/panes.rs:7-57`, `npp/scintilla.rs:21-97`, `npp/paged.rs:73-225,521-585,629-692,720-763,874-971`, `npp/paged_pointer.rs:30-55,74-142`, `npp/converter.rs:12-81`.

## Document preview

1. The standalone viewer accepts one file, escapes an unrecognized format as literal text and owns its own COM apartment, window and formatting path. Editor session restoration and source editing belong to the main window. See `preview_page.rs:19-51,59-112,122-176`.
2. The formatter uses Markdown events and offsets, passes through HTML and SVG, and escapes flexible CSV or TSV fields. An exact UTF-8 correspondence permits precise source offsets. Transformed entities can map only to a wider range. The worker keeps the newest pending request and the application discards outdated replies. See `preview.rs:37-51,115-208,235-249,312-564,734-831,859-1056`.
3. The embedded `assets/preview.html` shell at `https://linework-preview.invalid/view` receives `assets/preview-render.js` and the first render together. The editor retains two mapped revisions and checks view, revision and range for source actions. Standalone and editor modes have separate WebView data folders. Only editor mode accepts host messages. See `preview_web.rs:22-31,95-101,171-282,298-424,455-545,701-842,953-981`.
4. The request handler serves the shell and permitted images or stylesheets under the current document mount. Asset reads validate the canonical path, resource context and 8 MiB size limit. Other requests receive 403. The shell and reading frame have separate navigation restrictions. See `preview_web.rs:746-815,846-952,1143-1165`.
5. Divider dragging raises and clips the preview over temporary editor pictures. A read-only browser buffer receives two atomic values for overlap and drag state. Ordinary updates allow one cover script in flight. See `preview_web.rs:559-629,656-687,903-912,995-1012`.
6. A successful current draw reveals the controller. Outdated generations trigger the latest draw. A failed draw can retry three times at 60 ms before browser recovery. Recovery schedules controller restarts after 100, 200 and 300 ms. A new render can retry after that limit. Old controller callbacks carry an engine ID so they can be discarded. See `preview_web.rs:29-31,264-269,455-525,730-745,871-902,982-1096,1122-1133`.

## Workspace data and commands

Search reads a dirty resident buffer through an in-memory cursor and other documents through a 256 KiB buffered storage snapshot. Both carry a buffer ID and revision. A rooted search excludes untitled buffers. A project index overlays dirty resident text only. A new generation cancels the previous index. A changed root also clears old completions. Results must match the current root and generation. See `project_ui.rs:48-165`.

The local symbol cache uses the buffer ID, revision, path and language. Resident sources up to 4 MiB qualify. The active file can replace its workspace entries for definitions and references. A single definition opens directly. A build uses a saved command per root or a detected default. Diagnostics precede the first 3,000 lines of output. External tools use profile `tools.json`, with a two-second cache for shortcuts. They accept up to 16 MiB of selected UTF-8. Successful filter output replaces the captured range only if its buffer and revision still match. See `project_ui.rs:678-850,852-931,932-1072`.

Recent items show up to 15 files and ten folders in the menu. The picker uses both full lists. Shortened labels preserve distinct parent components even beyond the width budget. Failed opens remove an absent path only for missing-file or missing-directory errors on an accessible root. Folder checks run on workers and carry serial numbers. See `recent.rs:7-102,105-171,181-231`.

### Search reports and editing

| Stage | Behavior | Source |
|---|---|---|
| Presentation | File headings group definitions, context, matched lines and breaks. Search reports flag cancellation, truncation and errors. Sorted results use matching lines and omit headings and context. | `project_ui.rs:180-400` |
| Order | File, matched text, text from the match, field, length or frequency. Frequency groups by the text from the separator before the first match to the end of the line. The first occurrence represents the group. Reverse also reverses lexical ties. | `result_order.rs:7-56,79-165` |
| Review | Preview starts with all matches checked in file order. Line and file toggles act on ranges of hits. Only a nonempty selection can proceed. Saving, an existing commit or a matching pending open prevents application. | `project_ui.rs:180-186,401-414,460-527` |
| Disk application | Selected paths enter the commit list. The worker passes selected indices, open paths and profile `changes` to the project library. | `project_ui.rs:528-547` |
| Open application | The reply clears the commit list. Each open plan resolves a buffer, synchronizes it and checks its revision. Paged plans compare matched bytes at each offset. Resident plans validate against the current text. Closed, changed or invalid targets are skipped. The report can include both saved files and errors. | `project_ui.rs:548-633` |
| Folder undo | A worker reads the last disk change record, excluding paths dirty when undo began. Results distinguish restored and refused paths. Activation prompts disk checks. Changes applied in open buffers have their own edit history. | `project_ui.rs:635-676`, `actions.rs:763-839` |

### External change placement

A reread retains old and new storage documents and can compare an earlier snapshot for missing positions. The detailed map is absent when either decoded document exceeds the comparison limit or comparison fails. Otherwise the comparison trims equal UTF-8 ends from each hunk. Positions within replacements keep their relative line and byte column where possible, clamped to line and character boundaries. The viewport at zero remains anchored. Without a detailed map the storage layer searches for retained text. See `reread.rs:13-105,108-154,159-223`.

Redo translation adjusts later external changes as each history item is replayed. A whole-line insertion at a shared boundary can precede the edit. Missing text or endpoints stop translation at the last complete group. Source tests cover adjacent changes, deletion, insertion and group integrity. See `redo.rs:5-88,94-174`.

## Search scope and review

The sidebar uses the project search engine. Typing schedules a search after a 250 ms pause. A switch runs immediately. File and Open use open streams only. Folder uses the absolute root and overlays open streams. A single-line selection up to 2,048 bytes can populate the search box. Copied commands include absolute paths when available. A command run against disk cannot reproduce unsaved edits or an untitled buffer. See `search_panel.rs:18-47,92-161,184-297,351-407`.

**Captured selection applies to direct Find, Replace and Replace All.** The File panel's replacement preview sends the full buffer to project search. Preview includes all returned matches by default, so its checked changes can extend beyond a captured selection. See `search_ui.rs:142-197,335-343,577-625`, `search_panel.rs:184-239`, `project_ui.rs:180-184`.

Direct Find compiles through the shared matcher and searches one document as multiline text. Patterns requiring PCRE2 produce a diagnostic. The selection records document identity, revision, bounds and storage version. Direct replacement adjusts the bounds. A zero-width hit advances by a UTF-8 character. At up to 1 MiB the operation runs inline. Larger documents use a worker, with checks for cancellation, active revision and selection stability. Replace All uses a worker with an observed rewrite. The reply validates state before installing a snapshot or replacing resident text and restoring positions. See `search_ui.rs:35-103,120-191,289-382,383-493,494-532,577-707,736-747`.

The review window displays 128 list entries per page and 32 KiB of text per side, aligned to UTF-8 boundaries. A replacement detail constructs complete before and after strings first. File comparison reads the current page. For a single page with at most 512 lines per side, gutters can include two identical adjacent lines at each end with a 4,096-byte limit per line. Two read-only Scintilla controls stack below 680 logical pixels. File comparison synchronizes wrapped scrolling. See `review.rs:27-116,188-373,545-657`.

F7 and Shift+F7 navigate changes. In the replacement list Space or Enter toggles inclusion. Ctrl+Enter applies included edits. Cancel clears the report. In a comparison, Enter opens the revised location. The comparison uses the saved file or a selected original against a snapshot. A changed revision produces a warning after the jump to the captured offset. See `review.rs:713-877,880-1015`.

## Native selection and scrolling

Resident literal selection uses 256 KiB reads with overlap for queries up to 64 KiB and a limit of 8,192 matches. Transformations reject overlapping ranges and apply changes in reverse order as one undo operation. Moving a line group moves its neighbor and delimiter, preserving virtual offsets. Selection history retains 32 entries keyed by window, document pointer and epoch. It records spans and the primary selection, omitting rectangular mode and virtual offsets. See `selection.rs:5-120,121-223,224-309,340-355`.

Scrollbars retain standard Windows control information. Resident documents follow native visible lines and paged documents send scroll requests to the parent. A preview divider captures scrolling on the thumb and passes surrounding hits to the resize handle. The compositor snapshots visible sidebar rows and scrollbar geometry. See `scroll_bar.rs:13-56,77-118,168-233,254-328`, `sidebar_art.rs:82-139,141-233`.

Window regressions create a separate Windows desktop. Their assertions cover recovery snapshots while typing, settings salvage, callbacks, background edits, folded filters, visible controls, invalidation during resizing, search diagnostics, focus traversal and selected pixels during native repositioning. The MIME plugin check returns early unless `LINEWORK_TEST_MIME_DLL` is supplied. See `review_regressions.rs:10-58,107-192,193-326,327-483,484-636,637-699,701-811`.

## Settings and local files

The profile is `LINEWORK_PROFILE`, falling back to `%LOCALAPPDATA%/Linework` or the temporary directory's `Linework` child. Settings are JSON. Missing settings use defaults. Read failures also yield a warning. On deserialization failure a valid backup or defaults form the base, and valid top-level fields are reapplied individually. See `state.rs:269-315`.

| Data | Fields and defaults | Source |
|---|---|---|
| Session | Each file stores optional path, name, byte offset, language, marks and optional recovery reference. Session preferences include tab list, active and second tab, active pane and optional view offsets. | `state.rs:31-40,194-217` |
| Editing | Four-column tabs, automatic indentation and completion, threshold three, current-line highlighting and dark theme. Wrapping, spelling and whitespace display start disabled. Encoding defaults to detection with Windows-1252 fallback and UTF-8 new files. | `state.rs:137-156,219-268` |
| Effects | Preview defaults include pill style, 23 percent dimming, click navigation, ink, echo, ghosts, peek, mirror and tasks. Source defaults enable both glide effects, pair glow and smart typing. Heat and paragraph focus start disabled. | `state.rs:41-136` |
| Snippets | Entries carry name, trigger, language and body. A wildcard applies to all languages. Matching labels in overlapping languages are rejected. Changes update both panes. | `snippet_ui.rs:5-87` |
| Macro steps | Native messages with argument and optional text, named commands or searches with options. Legacy searches default to wrapping. | `state.rs:10-30,470-472`, `sci.rs:98-210` |

An exclusive `settings.lock` serializes saves, retrying a sharing conflict at 12 ms intervals for up to two seconds. Object fields merge from the local baseline. Recent lists separately track promotions and removals, with limits of 40 files and 20 folders. Window placement is one value. Final session saving can preserve other windows' unclaimed drafts. The backup retains the new tabs and recent lists. Damaged originals are preserved as `settings-damaged-*.json`. Writes synchronize a sibling temporary file and then call `MoveFileExW` with replacement and write-through. The temporary name is process-specific and a failed write or rename can leave it behind. See `state.rs:7-9,316-440,477-583,595-647`.

### Recent files across windows

The menu's Clear action calls `Prefs::clear_recent` in `src/recent.rs:144-149` and `src/state.rs:198-217`. It empties both lists and increments a window-local generation excluded from serialization. Removing a missing file does not advance that generation.

Under the exclusive settings lock, `save_settings_in` compares the current generation with the last successful save baseline. Ordinary saves merge local promotions and removals with the latest disk lists. Removing the last local item leaves another window's additions eligible for the merge. An explicit clear selects the current local lists instead. If the first save fails and a new file opens before retry, the new path survives. The valid-file backup receives the new tabs and both new lists so backup recovery respects the clear. A later normal save can merge new additions again. A failed write leaves the baseline generation unchanged (src/lifecycle.rs:8-14). The valid backup is written before settings.json in a separate operation. No previous file means no backup, while an unreadable JSON structure follows the damaged-file path.

The focused cases in `src/state.rs:595-647` and `src/tab_regressions.rs:197-259` exercise pruning, first-save clear and shared history. The persistence path is `src/state.rs:477-583`. Validation includes the primary settings, the backup, the absence of a serialized generation and the behavior of another window after the clear.


## Large selections and sorting

Wide selections retain the global range and the projected visible range against a buffer ID and revision. A matching queued delete and insert become one document edit. Above 32 MiB Cut is refused and Copy offers file export, excluding open paths. A worker writes 512 KiB chunks into a temporary file in the destination directory, synchronizes and persists it. See `spans.rs:5-67,68-131,132-198`.

Field sorting and large sorts use `lw.exe` beside the editor. The field picker samples up to 64 KiB and estimates the separator from up to 200 nonblank lines. The selected field can extend to end of line. A worker rejects empty ranges, UTF-16, hexadecimal and bare CR end-of-line mode. A whole unchanged UTF-8 file ending in LF with matching size can serve as input. Other ranges export in 4 MiB chunks. The worker drains standard error separately and polls for cancellation every 50 ms. The result is a delete-on-close file held by the document. Application checks revision, save and follow state, then restores tracked positions. The integration test returns early when `lw.exe` is unavailable. See `sort_spec.rs:4-77,80-149`, `sort_lines.rs:11-143,175-233,236-337,344-368`.

## Python package integration

The [package runtime](Editor.md#python-package-runtime) runs in a separate process with the Windows account's permissions. The desktop selects the runtime beside the executable when it contains `sublime/host.py`, falling back to the build source tree. The host receives the profile path and a named wake event. Standard input and output carry newline-delimited JSON. Standard error goes to a process-specific log in the profile. One request is pending at a time. An IPC worker handles nested `view_request` messages and enforces a 56 MiB response allowance. The application measures a 60-second wait for Python, restarting the clock after each nested call. See `sublime.rs:28-99,100-242,293-403,540-605`.

A paged buffer or a resident buffer over 2 MiB uses a storage transaction. Smaller resident requests include UTF-8 text and scope runs. The transaction translates byte offsets to Unicode character positions and translates returned regions back. One read or insertion is limited to 8 MiB. Up to 131,072 lines or matches and 65,536 merged selections are supported. Scope queries use a cached window and a built-in lexer. A custom grammar cannot provide this paged scope path. See `sublime.rs:312-370`, `sublime_paged.rs:18-19,49-142,161-180,235-304,305-439`.

An ordinary command checks the originating stamp including active pane, ID, revision, dirty flag and selections. A post-save event checks for an open buffer with matching revision and no save in progress. It can run for a background view. Explicit cancellation of executing commands, events or timers resets the session. A communication failure clears the host, leaving initialization state in place. Queued events can then be removed without delivery. See `sublime.rs:275-292,427-504,540-591,638-695,753-813`.

## Window placement and tab continuity

On first launch the window centers on the pointer's screen, limited by both 1,600 by 1,100 logical pixels and 80 percent of the work area's width and 85 percent of its height. A saved location fits the nearest screen at its DPI. Normal windows can cascade by 32 logical pixels. An explicit launcher position overrides the calculated coordinates even outside all screens. See `window_place.rs:13-74,80-160,163-253,270-304`.

The frame requests DWM cloaking through initial layout and redraw. Focus can wait until the owning window activates. Layout batches update changed controls and fall back to individual moves on failure. Buffered painting falls back to the target device context. GDI+ draws vector shapes, with Segoe MDL2 Assets as a fallback for glyphs. See `win.rs:137-176,217-287,329-353,414-440`, `surface.rs:9-76,117-198,199-321`.

The per-pane tab view retains the logical top line, wrapped row, horizontal position, anchor and caret ranges and primary index. Resident views also retain serialized selections and closed folds. Edits in the other pane and external reloads discard stale serialized positions and remap ranges. File-wide folds belong to the paged buffer. Tests cover UTF-8 selections, independent resident folds, paged folds, reordered open replies, slow folder responses and history clearing across windows. See `tab_view.rs:5-49,57-119,121-151`, `tab_regressions.rs:7-30,46-131,132-196,197-277`.

## Long runs of zero bytes

A visible run of at least 4,096 zero bytes triggers a worker that measures both ends in 1 MiB chunks and reports progress every 64 chunks. The cache associates completed ranges with a document and revision. Navigation waits for measurement. The forward jump looks for a newline within 4,096 bytes and otherwise lands at the end offset. A run alone cannot distinguish missing content from intentional padding. See `app.rs:959-975`, `zero_runs.rs:8-57,65-109,125-180,196-254,261-293`.

Both panes share one active scan. Starting another scan cancels its predecessor. An error clears only the active scan. A pane retaining an incomplete range can match the same seed on a later bind and return without restarting measurement. In that state the navigation commands remain unavailable. See `zero_runs.rs:27-34,125-160,182-220`.

## Guide corrections

The following corrections apply to the desktop portions of the 1.17.0 guides. Package tests, throughput figures and historical benchmark claims remain unverified. The [verification reference](Verification.md#packaged-editor-acceptance) describes available acceptance fixtures.

### User guide

| USER-GUIDE.md | Corrected behavior | Source |
|---|---|---|
| 7, 17, 21 | Portable field and large sorts also need the adjacent `lw.exe`. Reuse depends on a matching profile and acknowledgement. The wait target is the receiving process. | `sort_lines.rs:175-181`, `launch.rs:228-305` |
| 23, 31, 33 | The formatter materializes even a paged document, then prepares JSON and UTF-16 script data. Local CSS and images each have an 8 MiB limit. Task toggles require a current writable resident source. Smart Markdown shortcuts depend on the editor conditions below. | `preview.rs:235-249,474-536,762-782`, `preview_web.rs:95-101,915-952`, `edit_cues.rs:419-444`, `polish.rs:310-378` |
| 47-50, 58-60 | Enter in the find field steps directly in File scope outside preview. Other scopes run a search. Enter in the replacement field requests review. Captured selection bounds restrict direct operations. File preview can include all matches. Copied commands refer to disk paths and cannot recreate unsaved text. | `actions.rs:122-139`, [Search scope and review](#search-scope-and-review) |
| 56, 62, 64 | Local symbols require a resident buffer up to 4 MiB. Comparison context and numbers depend on page and hunk size. Reload history can reset on large changes. Conflict options depend on target existence and writability. | `project_ui.rs:749-765`, `review.rs:324-363`, [External changes and recovery](#external-changes-and-recovery) |
| 70-73 | **Settings** contains **Import Sublime syntax grammar** and **Manage snippets**. **Edit** contains **Insert snippet**. Log highlighting has its own implementation. | `commands.rs:52,158,192-197,232-243`, [Language selection and styling](Editor.md#language-selection-and-styling) |
| 77, 83, 87 | Explicit targets affect restoration. The profile supports an environment override. Line count reuse depends on metadata and sampled counts. Journaled in-place saving has additional eligibility checks and recovery can leave an unrelated or completed change alone. | [Session and save state](#session-and-save-state), [Settings and local files](#settings-and-local-files), [Persistent counts](Storage.md#persistent-counts), [File publication](Storage.md#file-publication) |
| 85, 89 | A forward jump past zero bytes can land before the next complete line. Preview defaults to 10,000 hits and a 32 MiB allowance for selected result data. The reader can grow past 8 MiB to finish a line. A row over 1,000 bytes displays a window of about 800 bytes. One block's match ranges are collected before the hit allowance is checked. | `zero_runs.rs:233-244`, project root `crates/project/src/search.rs:73-85,156-159,407-411,721-774,841-846,881-910,928-938` |
| 91 | Whole-line sorts delegate above 32 MiB or above a million indexed line breaks. In-memory transforms count CR and LF independently for a second guard. Even 500,001 CRLF endings can exceed it. External sorting has encoding restrictions. A missing final newline combined with mixed endings can leave a trailing CR when the inferred ending is LF and the final sorted record uses CRLF. | `line_tools.rs:136-188,244-253`, `sort_lines.rs:194-215,314-336` |
| 109-183, 204-210 | CLI output and compatibility depend on command and format. Python event transport above 2 MiB uses the paged path. Post-save callbacks use a different validation rule from ordinary commands. | [CLI reference corrections](CLI.md#generated-reference-corrections), [Python package integration](#python-package-integration) |

### Notepad++ plugin guide

| NOTEPAD-PLUGINS.md | Corrected behavior | Source |
|---|---|---|
| 3, 7 | A package directory contains its same-stem DLL and companion files. An active installed folder blocks replacement. The staged package has a disabled marker until successful attachment. Attachment failure normally moves the failed package back into staging and restores a previously disabled package if present. A disabled folder is a possible residual state. | `npp_app.rs:4-24,64-115`, `npp.rs:86-120` |
| 26, 28, 30 | Native editor notifications are forwarded for resident documents. Paged calls use full-document translation. Paged changes are prevalidated before individual document commits. A later commit failure has no cross-document rollback here. | `npp.rs:415-423`, `npp/paged.rs:81-169`, `extension_document.rs:277-298` |
| 32 | Pointer requests through 64 KiB use copied bytes. Larger contiguous file-backed ranges without a terminator requirement can be mapped directly. Other large requests stream to a temporary file for mapping. | `npp/paged_pointer.rs:30-55,74-144` |

### Effects guide

| docs/try-the-effects.md | Corrected behavior | Source |
|---|---|---|
| 3-4, 43-48, 80-82 | The Markdown preview's **Effects** panel controls preview settings. **Settings → Editor effects** controls the six source effects. Reduced motion or disabled Windows animation suppresses both glides. Active line glide also requires current-line highlighting. | `preview.rs:729-733`, `polish.rs:82-87,491-543`, project root `assets/preview-render.js:1315-1367` |
| 8-39 | Ink, paste and deletion cues have nominal lifetimes of 900, 1,200 and 720 ms. Source peek is limited to 4,096 bytes. Task changes require current writable resident text. | project root `assets/preview-render.js:24-27,850-859,910-937,1036-1049,1446-1474`, `edit_cues.rs:419-468` |
| 43-57 | Edit heat and Paragraph focus default to off. **View → Paragraph focus** toggles the same preference as the settings checkbox. Enabling it in Settings and then selecting the View item turns it off. Heat is resident-only. Pair glow checks one Markdown caret on a line up to 4,096 bytes. | `state.rs:125-136`, `polish.rs:26-28,118-161,226-258,472-533` |
| 59-66 | Smart typing requires a focused resident Markdown editor with one selection outside recording and playback. Character wrapping accepts nonempty selections through 1 MiB. List continuation and indentation require an empty selection and eligible line. | `polish.rs:310-438` |

## Other source findings

| Area | Consequence | Source |
|---|---|---|
| Marker allocation | Native plugin allocation begins at marker 4. Edit heat defines markers 1 through 5 and can delete markers 4 and 5 on a newly edited line. Indicator allocation also includes 26 and 27, used for paged selections. The latter overlap is in different document modes and its runtime impact is unverified. | `npp.rs:135-143`, `npp/messages.rs:248-262,480,550`, `polish.rs:12-23,65-71,250-257`, `global_edit.rs:484-498` |
| Column movement | The editor accepts tab widths from one to 16. Paged vertical cursor movement and adding a caret above or below expand tabs at fixed four-column stops. Targets can differ from displayed columns. | `app.rs:818-824`, `global_edit.rs:151-167,253-261,1296-1306` |
| Shortcut display | Menus reflect saved overrides. Start-screen cards and shortcut rows retain default labels after a shortcut changes or is disabled. | `frame.rs:707-744,762-790`, `actions.rs:1241-1276`, `lifecycle.rs:1121-1148` |
| Search navigation | Sorted or collapsed rows keep original hit ranges. A next or previous step can jump out of display order or open a hit without a corresponding visible row. | `project_ui.rs:328-376`, `search_panel.rs:299-333` |
| Numeric ordering | The result comparator takes all leading digits and periods before parsing a floating-point number. A value such as `3.14.1` becomes zero on parse failure. Large integers can lose precision. | `result_order.rs:68-76,150-159` |
| Position mapping | Bulk rewrites retain clamped interior distances. Extensions collapse interior offsets to the replacement start. A shared mapping implementation would need both policies. | `bulk.rs:78-102`, `extension_document.rs:43-74` |
