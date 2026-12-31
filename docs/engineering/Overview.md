# Linework 1.17.0

Linework is a Windows x64 text editor for source, structured documents and large files. The desktop application combines a Scintilla editing surface with a paged document model, workspace search, comparison, recovery and a WebView2 preview. The companion `lw` program provides terminal search, range reads, structured edits and a standard I/O MCP server.

[Documentation index](index.md) · [Five-minute orientation](Getting-started.md) · [Where to change what](Change-guide.md) · [Architecture](Architecture.md) · [Editable diagrams](Architecture.drawio) · [Build and distribution](Verification.md)

## Installation and entry points

The per-user MSI installs under `%LOCALAPPDATA%/Programs/Linework` by default. It registers Open With, an Explorer edit action, a Start menu entry and the installation directory on the user PATH. Windows retains control of default associations. A staged desktop distribution includes the paired Scintilla and Lexilla libraries and the extension runtime. WebView2 provides preview rendering. See [Windows integration](Verification.md#per-user-windows-integration) and [native initialization](Editor.md#initialization-and-message-dispatch).

| Example | Effect |
|---|---|
| `Linework.exe --reuse-window -- example.rs:120:8` | Requests a matching window for the current profile. An existing literal path takes precedence over position syntax. |
| `Linework.exe --page-only example.md` | Opens the separate read-only page viewer. |
| `lw -n -F "struct" src` | Searches saved files under a directory for literal text with line numbers. |
| `lw lines -n src/main.rs 50-90` | Prints a numbered line interval from disk. |
| `lw help --markdown` | Emits the command reference for the installed binary. |

Entry point contracts appear in `src/main.rs:50-134`, `src/launch.rs:38-175` and [CLI routing](CLI.md#build-and-command-routing). A copied search command reads disk files. Unsaved editor contents and selection limits can change the result.

## Desktop use

The command palette combines built-in commands and supported extensions. Keyboard bindings are configurable. Document views support splitting, selections, bookmarks, spelling and syntax grammars. A large document can remain on disk while a moving text window is displayed. Some operations, including preview formatting, still require the entire document. See [Desktop](Desktop.md), [Editor](Editor.md) and [Preview](Architecture.md#preview-rendering).

Automatic encoding detection samples the input. An explicit codec can override a guess. Hexadecimal mode maps pairs of digits back to bytes. Checkpoints record individual revisions and depend on surviving profile files. An incomplete checkpoint, changed base or failed save requires separate handling. See [Storage](Storage.md) and [Recovery](Operations.md#recovery).

## Development and licensing

The application, CLI and four library crates have separate manifests. [Build and distribution](Verification.md) covers compiler targets, dependencies, fixtures and MSI assembly. [Change history](CHANGELOG.md) distinguishes source history from distribution versions.

The package manifests specify GPL-3.0-or-later. Bundled components retain separate license notices. [License inventory](Operations.md#licenses) identifies their locations.
