# Linework 1.17.0 documentation index

## Source versions

The [desktop entry point](../../src/main.rs) and [CLI](../../crates/cli/src/main.rs) in revision `104f031` predate the changes below. The [CLI reference](../lw.md) describes the commands in that revision. The engineering chapters and diagram tabs describe `b02c6645`, with the differences and shared code below.

| Area | Comparison with `b02c6645` |
|---|---|
| Window state | `src/recent.rs` preserves recent files from other windows when automatic pruning empties one window. |
| Preview and editing | `src/preview_page.rs` implements the standalone page. `src/redo.rs` tracks restoration of edits after partial rewrites. |
| Search | Both revisions use the same [piece partitioning](../../crates/search/src/pieces.rs) and [streaming search](../../crates/search/src/stream.rs) implementations. |

Source revision `b02c66450ad679f51068b398f78ea20401ad7aba` includes the recent-history update. Paths are relative to the repository root.

Newcomers start with [Five-minute orientation](Getting-started.md) and [Architecture diagrams](Architecture.drawio) tab `00 Start Here`.

## Documents

| Document | Status and scope |
|---|---|
| [README](Overview.md) | Product summary, entry points, desktop use, and licensing. |
| [Five-minute orientation](Getting-started.md) | Two binaries, four shared crates, one unit of work end to end, build/test commands, and full reading order. |
| [Where to change what](Change-guide.md) | Change table with coupled files and verification commands, plus recent-history persistence, thread boundaries and validation. |
| [Architecture](Architecture.md) | Six packages, document ownership, search/replace, preview rendering, architectural reasons, and downstream consumers. |
| [Desktop](Desktop.md) | Window lifecycle, user settings, interaction, selections, extensions, and guide corrections. |
| [Editor](Editor.md) | Native Scintilla interface, language support, Sublime v1/v2 syntax, Python protocol, and compatibility. |
| [CLI](CLI.md) | Command behavior, data formats, edit transactions, MCP server, and generated help corrections. |
| [Search](Search.md) | Input contracts, query dispatch, execution paths, and incomplete results. |
| [Workspace services](Projects.md) | Buffer precedence, replacements, symbols, builds, and external tools. |
| [Storage](Storage.md) | Document and cache formats, encoding, indexing, publication, recovery, and regression coverage. |
| [Operations](Operations.md) | Configuration, permissions, recovery, performance limits, licenses, and contributions. |
| [Verification](Verification.md) | Build setup, checks, distribution, WiX 5 MSI assembly, and acceptance limits. |
| [Source history](CHANGELOG.md) | Dated changes from Git. |
| [Architecture diagrams](Architecture.drawio) | Eleven editable diagrams with source references and navigation links. |

## Architecture diagrams (`Docs/Architecture.drawio`): kind selection and justification

Each tab uses a diagram kind fitted to its subject rather than repeating a template, and every detail tab links back to `00 Start Here`:

| Tab | Diagram kind | Engineering question it answers |
|---|---|---|
| `00 Start Here` | Calm newcomer overview (7 boxes + nav + legend) | What does a user or AI agent do, how do `Linework.exe` and `lw.exe` share engines, and where do files end up? |
| `01 System Architecture` | Left-rail 4-tier boundary & storage map | Which binaries, crates, external runtimes (Scintilla, WebView2, Python, N++), and profile folders own each concern? |
| `02 Startup & Reuse` | Chronological startup, IPC & shutdown flow | In what exact order do DPI, `--page-only`, `--reuse-window` (`WM_COPYDATA`), cloaked first paint, and safe exit run? |
| `03 Document & Save` | Encoding pipeline + 3-tier save decision tree | How are encodings detected, when does 24 MiB paging activate, and how do undo rename, delta save, and `ReplaceFileW` decide? |
| `04 Recovery & Redo` | Failure, crash-replay & disk-reload flow | What survives a crash (`LWR1..4`, `LWB3`, `LWSAVE01`), what is lost, and how do external reloads preserve Redo? |
| `05 Search & Replace` | Query decision tree + parallel crew & WAL map | How are literal/regex/PCRE2 chosen, how do 5 ignore layers and 4 MiB pieces run, and how do workspace replace and undo work? |
| `06 CLI & MCP (lw)` | Command routing & hot-handoff architecture | How do 24 `lw` commands route, how do `lw edit`/`lw sort`/`lw wait` work, and how does `lw serve` hot-reload workers? |
| `07 Editor & Plugins` | 3-runtime integration topology | How do Scintilla/Lexilla + Sublime v2 syntax, in-process Notepad++ DLLs, and the child Python Sublime host interact with paged docs? |
| `08 Preview & Drag` | Interactive rendering & security pipeline | How does WebView2 sandbox Markdown/HTML/SVG/CSV with 3x restart recovery, and how does DirectComposition slide drags? |
| `09 Threads & Trust` | Concurrency, lock & 4-zone trust map | Which threads, mutexes, oplocks, and Job Objects exist, and what is unsandboxed vs CSP-sandboxed vs path-guarded? |
| `10 Deps & Packaging` | 6-package acyclic DAG + WiX 5 MSI pipeline | How do the 6 Cargo manifests and external crates depend on each other, and how are `Linework.exe`, `lw.exe`, and the MSI built and verified? |

Omitted diagram kinds and why:
- **Network / cluster / database ER schema**: Linework is a local Windows desktop application and local stdio CLI with zero network listeners and no relational database; file, cache, and journal formats are covered directly on tabs `01`, `03`, `04`, and `06`.
- **Separate UI screen map**: Linework is a single-window Win32 editor with panes, preview, and dialogs rather than a multi-page SPA; its pane, chrome, and preview architecture is covered on tabs `02` and `08` plus [Desktop](Desktop.md).

## Existing repository documents

| Original | Disposition | Current reference |
|---|---|---|
| `README.md` | Replaced. Absolute recovery claims exceed checkpoint guarantees. The launch comparison measures 1.7.0. | [Overview](Overview.md), [Recovery](Operations.md#recovery) |
| `USER-GUIDE.md` | Corrected. Preview scope, disk commands, page limits and editor settings differ in the source. | [User guide corrections](Desktop.md#user-guide) |
| `NOTEPAD-PLUGINS.md` | Corrected. Package discovery, activation recovery, notifications and message payloads have narrower conditions. | [Plugin corrections](Desktop.md#notepad-plugin-guide) |
| `docs/try-the-effects.md` | Corrected. Menu locations, toggle state, motion and smart typing affect observable results. | [Effects corrections](Desktop.md#effects-guide) |
| `docs/lw.md` | Corrected. The generated reference needs exceptions for errors, output limits, profile retention, edit scope and accounting. | [Generated help corrections](CLI.md#generated-reference-corrections) |
| `docs/performance.md` | Corrected. Historical results retained as historical. Single-file and folder planner conditions differ. | [Performance limits](Operations.md#performance-limits) |
| `crates/project/TOOLS.md` | Corrected. Tool schema and substitutions remain valid. Process lifetime, cancellation and output limits are qualified. | [Tool configuration](Projects.md#external-commands) |
| `CONTRIBUTING.md` | Corrected. The three-crate list omits CLI and search. The build helper reuses a profile. | [Build and verification](Verification.md) |
