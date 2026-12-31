# Linework 1.17.0 architecture

[Diagram master](Architecture.drawio) · [Index](index.md)

## Package boundaries

| Owner | Input and responsibility | Output and boundary |
|---|---|---|
| `linework` | Win32 launch, open requests, commands, tab and pane state | Dispatches typed replies to the window thread. The profile determines window reuse. `src/main.rs:50-134`, `src/launch.rs:177-305`, `src/lifecycle.rs:905-1015` |
| `linework-editor` | Scintilla messages, grammar workers, selection display and styling | Native views can represent a whole document or a window into it. Native positions need a view origin before use as file coordinates. `crates/editor/src/lib.rs:81-100`, [Editor](Editor.md) |
| `linework-storage` | Source segments, revisions, encoding, file identity, indexes and journals | Byte-addressed documents with logical line access and guarded publication. `crates/storage/src/lib.rs:317-438,770-852`, [Storage](Storage.md) |
| `linework-search` | Query compilation, inputs, filters, walking and result collection | Byte matches with mode-dependent coordinates. File access and preprocessing vary by caller. `crates/search/src/matcher.rs:140-218`, [Search](Search.md) |
| `linework-project` | Workspaces, buffer overlays, symbols, changes and tools | Bounded reports, replacement candidates, symbol ranges and process diagnostics. `crates/project/src/search.rs:281-301,504-523`, [Workspace services](Projects.md) |
| `linework-cli` | Arguments or standard I/O messages, structured edit and export requests | Terminal output, JSON, MCP responses and independent transaction records. `crates/cli/src/serve.rs:509-611,821-828`, [CLI](CLI.md) |

The root package and editor use Rust 2024. The other four manifests use Rust 2021. The application imports all four libraries. The CLI imports project, search and storage. Project depends directly on storage and search. Each Cargo version constraint belongs to its declaring package. The diagram dependency tabs show the direct requirements, including build and test dependencies where identified. A version constraint does not establish the exact version resolved in another checkout. See `Cargo.toml:1-28` and `crates/{editor,project,storage,search,cli}/Cargo.toml`.

## Document ownership

1. The launch parser resolves literal names before suffixes. Forwarding requires acknowledgement. Otherwise a local window initializes the profile and opens files asynchronously. Request time and an ID preserve tab order when replies arrive out of order. `src/launch.rs:38-81,177-305` and `src/open_order.rs:7-72`.
2. Storage detects the codec. Native UTF-8 up to 24 MiB is resident. Larger native files can use a file-backed source. Transcoded data uses separate temporary storage. The index can complete after first paint. `crates/storage/src/lib.rs:345-438` and `src/lifecycle.rs:1435-1471,1813-1895`.
3. Revision identity distinguishes the text behind a result from the active text. A native view offset, a logical UTF-8 byte position, a Python character position, a browser UTF-16 index and an encoded disk offset can all denote different numbers for one caret. The conversion belongs to the interface receiving the position. See [selection semantics](Desktop.md#position-and-selection-semantics), [package coordinates](Editor.md#protocol-and-coordinates) and [search input](Search.md#input-contract).
4. Save synchronizes the native text, protects the view while a worker runs and applies a matching reply. Failure can cancel queued history operations. A checkpoint is separate from publishing the file. `src/lifecycle.rs:345-424,1897-1997` and `src/checkpoint.rs:5-79,89-175`.

## Search and replacement

The desktop can search a buffer, open documents or a disk workspace. An open document can supersede its disk file. Folder search depends on the Windows walker. The CLI can also feed a decoder, decompressor or preprocessor from disk or standard input. Selection of a byte finder, Rust regular expression or PCRE2 engine precedes the choice of scan implementation. The decisions are separate because a compiled pattern alone does not determine whether a file can be split.

A result can contain useful matches alongside failures or cancellation. The workspace path validates current buffers and disk stamps before applying changes. File-by-file records cannot make several saves indivisible. The CLI structured edit protocol has a different plan and recovery directory. See [Workspace replacement](Projects.md#replacement-and-undo), [CLI recovery](CLI.md#editing-and-recovery) and [query selection](Search.md#query-and-file-selection).

## Preview rendering

The formatter consumes a document snapshot. A pending job can be superseded before execution. The formatter reads the full source, uses a lossy UTF-8 fallback when needed and can return a read error notice. Markdown positions require matching generated markers. CSV and TSV tolerate variable record lengths and use the first row for headers. Raw HTML and SVG take distinct paths. See `src/preview.rs:474-564,734-831`.

The local shell owns the script. A sandboxed document frame permits same-origin access without document scripts. The renderer reconstructs accepted markup, limits attributes and treats SVG as an image. Eligible image and stylesheet requests pass through a local handler. It checks path components, canonical containment, type and an 8 MiB file cap. See `assets/preview.html:3,65-100`, `assets/preview-render.js:79-258` and `src/preview_web.rs:701-952`.

The renderer retains equal leading and trailing blocks, restores an anchor and maps source spans back to rendered text. Selection indications depend on revision agreement. A task or navigation message includes mapped positions. Source peeks are limited to 4,096 bytes. Divider updates can use a read-only shared buffer. See `assets/preview-render.js:270-443,591-691,901-1073,1185-1245,1480-1604` and `src/edit_cues.rs:279-387,419-510`.

A late callback for an obsolete engine is discarded. A newer generation supersedes an earlier page. A render result must indicate success. Three delayed retries at 60 ms precede controller recovery, which hides stale output and schedules up to three restarts at 100, 200 and 300 ms. See `src/preview_web.rs:29-31,455-525,977-1096`.

## Architectural reasons and trade-offs

- **Six separate Cargo manifests (`Cargo.toml` + `crates/*/Cargo.toml`)**: `linework-cli`, `linework-search`, and `linework-storage` declare standalone `[workspace]` blocks so downstream repositories (Searchlight, Layers, Linework-bench) can depend on or build the CLI and leaf crates without pulling in Windows desktop/WebView2 dependencies (`Cargo.toml:9-27`, `crates/cli/Cargo.toml:1-28`).
- **24 MiB resident vs lazy piece-tree split (`crates/storage/src/lib.rs:333`, `src/app.rs:46-47`)**: The automatic native UTF-8 path validates and loads up to 24 MiB in memory. Larger native files use disk-backed pages. Desktop binding independently compares the decoded document length with the threshold and uses a nominal 384 KiB viewport for paged documents (`crates/storage/src/lib.rs:345-438`, `src/app.rs:737-770`).
- **3-tier Windows save pipeline (`crates/storage/src/lib.rs:766-862`)**: Rewriting a multi-gigabyte file for a one-line edit destroys throughput and evicts OS file cache. Instant `.linework-undo-*/revision` rename makes Save-Undo-Save immediate, while `<= 1 MiB` delta saves prefer `LWSAVE01` in-place rewriting over NTFS TxF because committing a TxF transaction causes Windows to discard the file's pages from the OS file cache (`crates/storage/src/delta_save.rs:52-54`, `crates/storage/src/inplace.rs:1-4`); fallback runs full 3-thread BLAKE3 staged `ReplaceFileW`. `save_internal` refuses a retimed file when `self.unprotected` is non-empty because attribute writes can alter mtime without changing text, leaving an unprotected live source unable to authenticate itself (`crates/storage/src/lib.rs:782-792`).
- **Lazy I/O thread scaling in `linework-search` (`crates/search/src/crew.rs:3-7`)**: `crew.rs` spawns file-reading threads lazily one by one (`found_work()`) so cold directory trees can scale to 4x compute threads for disk I/O while small folders pay no upfront thread-spawn overhead.
- **Dedicated DirectComposition edge-drag thread (`src/edge_drag.rs:225-240`)**: Resizing live Scintilla + WebView2 HWNDs synchronously on every mouse move causes repaint lag and flicker; snapshotting visible panes into immutable D3D11 textures lets the `"Edge input"` thread slide visuals at display refresh rate before a 2x `DwmFlush` handoff.
- **In-process Notepad++ DLLs vs out-of-process Sublime Python host (`src/npp/abi.rs:64-142`, `src/sublime.rs:103-233`)**: Existing Notepad++ plugins expect synchronous Win32 `SendMessageW` / `NPPM_*` calls on the UI thread, whereas Sublime packages run cleanly in an embedded Python 3.14 child process over JSON-Lines with a 60 s watchdog and `PagedView` RPCs.

## Downstream dependencies

| Consumer | Dependency and boundary | Evidence (external repositories) |
|---|---|---|
| Searchlight main | The query crate uses the Linework stream interface. A local Cargo path override selects a detached search checkout. | Searchlight repo (query crate contents module and local Cargo override) |
| Layers | Borrows enclosing symbol scopes and reads positional bytes through project and storage. | Layers repo (merge, bundle, and ledger modules importing `linework-project` and `linework-storage`) |
| Linework-bench | Benchmark probes reference `linework-storage`, `linework-search`, and `linework-project` from sibling checkouts. | Linework-bench repo (`probe`, `readprobe`, and `editorprobe` manifests) |
| Holocron index | Uses `fi-core` on the Searchlight `holo-meaning` branch, whose text decoder comes from Linework's `holo-meaning` branch (`8e7b570`, separate from this `b02c6645` baseline). | Holocron index and Searchlight `holo-meaning` branch |

The local override is configuration observed in the consuming checkout. It does not establish the source selected by an independently installed executable.
