# Linework 1.17.0: Five-Minute Orientation

[Documentation index](index.md) · [Architecture diagrams](Architecture.drawio) · [Where to change what](Change-guide.md) · [Architecture](Architecture.md)

Source revision `b02c66450ad679f51068b398f78ea20401ad7aba`. Recent history and backup behavior are described in [Desktop](Desktop.md).

## What Linework is

Linework is a Windows x64 text editor and companion terminal/MCP tool (`lw.exe`) built in Rust for source code, structured documents, and multi-gigabyte log files. It ships **two binaries** backed by **four library crates** (six separate Cargo manifests with zero internal crate cycles):

1. **`Linework.exe`** (`Cargo.toml`, `src/main.rs`): Native Win32 desktop editor hosting Scintilla 5.6.9 / Lexilla editing panes, live WebView2 Markdown/HTML/SVG/CSV preview (and `--page-only` standalone viewer), smooth DirectComposition divider drags, Notepad++ DLL plugins, and an embedded Python Sublime plugin host.
2. **`lw.exe`** (`crates/cli/Cargo.toml`, `crates/cli/src/main.rs`): Fast CLI and stdio JSON-RPC 2.0 MCP server (`lw serve`) exposing 24 commands/tools for search, line ranges, symbol outlines, guarded multi-file edit transactions (`lw edit`), external merge sort (`lw sort`), and log/process waiting (`lw wait`).
3. **Four shared crates**: `linework-storage` (persistent piece tree, codecs, 24 MiB paging boundary, 1 GiB+ line cache, delta/atomic saves, `LWR1..LWR4` recovery), `linework-search` (SIMD literal / Rust regex / PCRE2 JIT, 5-layer ignore, Windows 4 MiB piece-splitting crew), `linework-project` (unsaved buffer precedence, WAL-backed workspace replace/undo, 10 Tree-sitter grammars, Job-Object build runner), and `linework-editor` (Scintilla/Lexilla FFI, async Sublime v1/v2 syntax pool, completion, Hunspell spelling).

## One unit of work end to end

- **Editing & saving a large file (>24 MiB)**: `src/main.rs:50-136` parses CLI targets (literal path beats `file:line:col`) and opens the file via `crates/storage/src/lib.rs:306-353`. On the automatic native UTF-8 path, files up to 24 MiB load into memory. Desktop residency depends separately on decoded Document::len(). Larger native UTF-8 files stay on disk behind a 12-slot 64 KiB page cache (`crates/storage/src/source.rs:18-22`) while desktop projects a 384 KiB Scintilla viewport (`src/app.rs:46-47,737-769`). Windows may acquire an RH oplock or need a worker copy (`crates/storage/src/write_lease.rs:146-248`). After 1.1 s idle the scheduler can request a draft checkpoint, subject to interval and pending-work checks (`src/lifecycle.rs:1524-1526`, `src/checkpoint.rs:14-176`). On Save (`crates/storage/src/lib.rs:766-862`), Linework checks external disk stamps and tries: (1) instant `.linework-undo-*/revision` rename, (2) <=1 MiB delta save (`LWSAVE01` in-place journal or NTFS TxF), or (3) full 3-thread BLAKE3 staged temp file + `ReplaceFileW`.
- **Searching or editing from `lw`**: `crates/cli/src/main.rs:90-170` routes 24 commands across `agent` (`edit`/`context`/`batch`/`diagnose`), GNU `FILE_TOOLS` (`split`/`cut`/`sort`/`look`), `wait`, or `linework_search` settings. Under `lw serve` (`crates/cli/src/serve.rs:124-835`), requests run over stdio NDJSON with 100 KB default output budgeting (`crates/cli/src/response_limit.rs:1-28`), zero-delay `show` coalescing (`crates/cli/src/batch.rs:124-143`), and hot binary reload (`crates/cli/src/live.rs:94-184`).

## Build, run, and test commands

```powershell
# Desktop check & release build (requires Rust 1.94 + runtime/Scintilla.dll & Lexilla.dll)
.\tools\build.ps1 -Check
.\tools\build.ps1 -NoRun

# Companion lw.exe CLI/MCP build (separate manifest; required beside Linework.exe for field/large sort and MSI)
cargo build --manifest-path crates/cli/Cargo.toml --release --locked

# Unit and integration tests per crate
cargo test --manifest-path crates/storage/Cargo.toml --locked
cargo test --manifest-path crates/search/Cargo.toml --locked
cargo test --manifest-path crates/project/Cargo.toml --locked
cargo test --manifest-path crates/editor/Cargo.toml --locked
cargo test --manifest-path crates/cli/Cargo.toml --locked
cargo test --locked

# Per-user Windows x64 MSI assembly and payload verification
python installer/build.py --app <staged_dir> --output Linework-1.17.0-x64.msi
python tools/qa/verify_msi.py <staged_dir> Linework-1.17.0-x64.msi
```

## Reading order

1. **Visual overview & system map**: Open [Architecture.drawio](Architecture.drawio) tab `00 Start Here`, then `01 System Architecture` and [Architecture](Architecture.md).
2. **Desktop lifecycle, UI & preview**: Read [Desktop](Desktop.md) with tabs `02 Startup & Reuse` and `08 Preview & Drag`.
3. **Storage, recovery & reload**: Read [Storage](Storage.md) with tabs `03 Document & Save` and `04 Recovery & Redo`.
4. **Search, workspace & CLI/MCP**: Read [Search](Search.md), [Workspace services](Projects.md), and [CLI](CLI.md) with tabs `05 Search & Replace` and `06 CLI & MCP (lw)`.
5. **Editor & extension runtimes**: Read [Editor](Editor.md) with tab `07 Editor & Plugins`.
6. **Concurrency, trust, changes & build**: Read [Where to change what](Change-guide.md), [Operations](Operations.md), and [Verification](Verification.md) with tabs `09 Threads & Trust` and `10 Deps & Packaging`.
