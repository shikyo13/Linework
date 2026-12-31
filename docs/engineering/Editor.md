# Linework native editor and package runtime

[Project index](index.md) · [Architecture](Architecture.drawio) · [Desktop](Desktop.md) · [Storage](Storage.md)

The Windows editor hosts Scintilla views. Lexilla supplies native lexers. The Rust editor crate also implements log styling, local syntax grammars, completion, spelling and view state. The desktop application owns document storage, paging, extension transactions and the Python host. The two extension interfaces have different position and lifetime rules.

## Native editor

Source references in this section are relative to `crates/editor/`. The GPL-3.0-or-later crate `linework-editor` 1.0.0 uses Rust 2024. Its manifest has no direct storage dependency.

| Dependency | Function | Source |
|---|---|---|
| windows-sys 0.59 | Win32 child windows, messages, library loading, graphics, input and dialogs | `crates/editor/Cargo.toml:15-18`, `crates/editor/src/lib.rs:77-101,137-235` |
| serde 1 with derive and serde_json 1 | Language catalog, appearance and snippet records | `crates/editor/Cargo.toml:8-9`, `crates/editor/src/language.rs:5-20`, `crates/editor/src/style.rs:6-159`, `crates/editor/src/user_snippet.rs:4-10` |
| spellbook 0.4.2 | Bundled English and external UTF-8 Hunspell pairs | `crates/editor/Cargo.toml:10`, `crates/editor/src/spelling.rs:8-21,76-106` |
| memchr 2 | Byte pattern iterator exported as `literal_matches` | `crates/editor/Cargo.toml:11`, `crates/editor/src/lib.rs:19` |
| syntect 5.3, yaml-rust 0.4, onig 6.5 | YAML loading, syntax sets, regular expressions, grammar compilation and parsing | `crates/editor/Cargo.toml:12-14`, `crates/editor/src/grammar.rs:16-28,125-235`, `crates/editor/src/sublime_v2.rs:260-376,502-518` |

The checkout contains five compile-time resources under `assets/`. They are `languages.json`, `styles.json`, `sublime-syntaxes.json`, `en_US.aff` and `en_US.dic`. Resource consumers appear in `crates/editor/src/language.rs:14-20`, `crates/editor/src/style.rs:114-159`, `crates/editor/src/sublime_v2.rs:59-196` and `crates/editor/src/spelling.rs:8-21`. The third-party notices are in the repository's `runtime/licenses/` and `runtime/python/LICENSE.txt`. The source review establishes how the resources are loaded. It does not certify the contents of the distributed binaries or dictionaries.

### Initialization and message dispatch

1. Initialization selects the first directory containing **both** `Scintilla.dll` and `Lexilla.dll`. Search order is the executable's `runtime` directory, its own directory and then `LINEWORK_RUNTIME`. The loader restricts dependency lookup to the DLL directory and System32. It requires the Lexilla export `CreateLexer`. A load or symbol failure in the selected directory ends initialization. Both success and failure are cached for the process lifetime. A replacement runtime takes effect in a fresh process. See `crates/editor/src/lib.rs:77-101`.
2. Each editor wraps a child window and remains on its creating thread. Defaults include UTF-8 code page 65001, four-space indentation, multiple selections, automatic folding, dark colors and Plain Text. The public scalar interface returns zero for unknown or pointer-bearing input messages. The unsafe interface calls `SendMessageW` synchronously and requires valid arguments for the full call. The message constants target the Scintilla 5.6.9 interface. See `crates/editor/src/lib.rs:110-235` and `crates/editor/src/sci.rs:1,1234-1961`.
3. The parent passes notifications for the matching window through `on_notify`. The text pointer is borrowed for the notification. Retained data requires a copy during dispatch. Character entry can start indentation or completion. UI updates refresh decorations. Modification notifications invalidate affected state and shift snippet positions. A completed list entry can expand a snippet. See `crates/editor/src/lib.rs:39-75,513-628`.

### Document and view state

| Boundary | Contract | Source |
|---|---|---|
| Text | Scintilla offsets count bytes. Raw reads preserve arbitrary bytes and NUL. String reads can substitute invalid UTF-8. Styled reads pair a style with each byte. Target replacement passes an explicit length. | `crates/editor/src/lib.rs:293-364` |
| Selection | The native interface returns anchor and caret, including direction. A saved offset can be moved back across at most three UTF-8 continuation bytes. | `crates/editor/src/lib.rs:255-292` |
| Load and invalidation | Loading bytes disables undo collection while replacing text, clears history and establishes a save point. An external document change advances the epoch and invalidates snippet, spelling, occurrence, mark and grammar state from the earliest affected offset. | `crates/editor/src/lib.rs:245-254,293-313` |
| Folds | Collapsed header positions belong to a view. Restoring them requires coloring first so that the fold headers exist. | `crates/editor/src/folds.rs:1-30` |
| Redo | An edit record includes byte position, text, deletion state and the continuation bit. Export begins at the current undo position. Restoration requires an empty redo tail, appends the actions and resets the current position. | `crates/editor/src/history.rs:4-59`, `crates/editor/src/sci.rs:161-177` |

### Language selection and styling

Detection samples at most 8,192 UTF-8 bytes at a character boundary and removes a leading byte-order mark. The first successful rule wins. See `crates/editor/src/language.rs:30-179` and `crates/editor/src/grammar.rs:72-124`.

1. A recognized Vim or Emacs modeline within the first four lines overrides a recognized first-line interpreter directive.
2. A local grammar suffix match takes precedence over a bundled exact filename, a Dockerfile variant and a non-plain bundled extension.
3. A local first-line expression precedes log detection. The log classifier examines up to twenty nonempty lines and requires at least three, a timestamp on at least three quarters and evidence of a severity level.
4. Content heuristics check HTML, XML, PHP, JSON, diff, Rust, Go, Python, C++, Dockerfile and Markdown in order. The fallback is Plain Text.

Bundled names and aliases resolve before custom grammar names. Native lexer reuse depends on the document pointer and language. A new lexer receives folding properties, language settings and keyword lists. Log mode clears the native lexer and styles requested text directly. The high-level `detect` method returns a language name even when `set_language` returns false. Native lexer precoloring has a 128 KiB bound. See `crates/editor/src/lib.rs:376-469,483-512` and `crates/editor/src/log.rs:168-275`.

The palette supplies dark and light colors, fold margins, a caret-line background below selections and a per-lexer prose mask. Indicator 8 marks spelling, 9 highlights occurrences, and 10 through 14 mark up to five phrases. Phrase and occurrence searches use bounded windows and stop at 4,096 hits. Package scope names represent a reduced set of categories derived from native styles. See `crates/editor/src/style.rs:114-251,253-385,386-544` and `crates/editor/src/lib.rs:629-699`.

**Log highlighting failure.** The style loop limits its working range to 16 KiB, but the numeric scanner receives the entire line. A digit run extending beyond that limit can produce `end > n`. The slice `line[end..n]` then panics. The view supplies whole line bodies to the scanner. This is a source-level failure path in `crates/editor/src/log.rs:29,73-91,95-101,129-142,258-274`. The reviewed tests do not demonstrate handling of that boundary.

### Local syntax grammars

The loader looks in the grammar folder and its sibling `Packages` tree. A source is limited to 2 MiB and the local collection to 256 grammars. Import validates the candidate in the combined registry, writes and syncs a sibling temporary file, renames it and then replaces the active registry. A failed rename removes the temporary file. Earlier write or sync errors can leave it behind. See `crates/editor/src/grammar.rs:38-41,125-181,237-413`.

| Stage | Behavior | Source |
|---|---|---|
| Compilation | Ordinary definitions use syntect. Version 2, inheritance and branch constructs can select the custom compiler. User definitions take precedence over bundled package definitions. Inheritance resolves variables and context append or prepend rules. Cycles and mixed incompatible versions fail. | `crates/editor/src/grammar.rs:182-235`, `crates/editor/src/sublime_v2.rs:28-258` |
| Parsing | A dedicated compiler thread with a 12 MiB stack is joined before use. The matcher handles captures, prototypes, embedded contexts and escape priority. Oniguruma matching uses retry and stack limits. Failed speculative branches can replay up to 128 lines. | `crates/editor/src/sublime_v2.rs:197-258,260-518,576-819,904-1018` |
| Scheduling | A thread-local registry shares sessions for the same document, syntax set and grammar. Two persistent workers take jobs. New queued work replaces pending queued work for the same window. The UI stages up to 128 lines and 64 KiB of text per batch. | `crates/editor/src/grammar.rs:29-70,493-602,641-704` |
| Publication | Workers return patches and parser state and post a timer message to the parent. The UI applies only the current generation and keeps up to 256 checkpoints. Version 2 extends the visible target by 128 lines. | `crates/editor/src/grammar.rs:604-658,702-737` |

The custom highlighter skips records longer than 16 KiB and clears only the first 16 KiB of native styles. It also skips invalid UTF-8. Stale styles can remain and a missing context transition can affect later lines. See `crates/editor/src/grammar.rs:668-718`.

### Completion, snippets and spelling

Completion ranks eligible snippets, nearby words, workspace terms and lexer keywords. It considers up to 10,000 workspace terms and displays up to 64 candidates. Automatic completion in Markdown prose offers only user snippets. Markdown code and explicit completion use the full candidate list. Plain Text suppresses automatic completion. The threshold is adjustable from 1 to 16 bytes. See `crates/editor/src/completion.rs:5-112,153-247` and `crates/editor/src/lib.rs:513-571`.

A user snippet has `name`, `trigger`, `language` and `body`. A single-word trigger and name form a label of at most 96 bytes. The language can be `*`. The normalized body accepts up to 64 KiB, 512 numbered placeholders and stop numbers from 0 through 65,535. Repeated fields share the first default. Stop zero is added when absent and visited last. Formatting computes byte ranges using the destination indentation and line endings. Nonoverlapping replacements run in reverse order as one undo action. Notifications keep subsequent stops aligned. See `crates/editor/src/user_snippet.rs:4-132` and `crates/editor/src/completion.rs:122-151,248-470`.

The bundled dictionary is initialized once. A custom dictionary replaces the current choice only after both the UTF-8 word list and its matching affix file parse. Spelling uses a bounded 32 KiB visible range and prose styles. Suggestions stop at eight. Ignored words belong to the view. Learned words persist in `words.txt` under the first available location among `LINEWORK_PROFILE`, `LINEWORK_STATE_DIRECTORY` and `LOCALAPPDATA/Linework`. See `crates/editor/src/spelling.rs:8-54,76-106,127-270`.

## Python package runtime

All paths below are relative to the repository root. The Python modules implement a subset of the Sublime Text API. The host runs under the Windows account's ordinary file and program permissions. The install dialog discloses that access. A separate interpreter process isolates execution from the UI process but provides no account-level sandbox. See `src/sublime.rs:100-146,505-533`.

### Deployment and package lifecycle

The runtime locator checks for `runtime/sublime/host.py` beside the executable, then falls back to the manifest directory's `runtime`. The host starts `runtime/python/python.exe` with `-I -B -X utf8 -u`, the script, profile directory and a named wake event. This lookup is independent of the DLL lookup. The child has piped stdin and stdout. Ordinary Python prints and tracebacks go to `sublime-host-<pid>.log` in the profile. A new start from the same editor process recreates the log. See `src/sublime.rs:100-154` and `runtime/sublime/host.py:360-375,388-409`.

| Transition | Result | Source |
|---|---|---|
| Install | An unpacked folder, ZIP or Sublime package stages beside `Packages`. Existing destinations and reserved names fail. Folder imports reject linked members. Archive imports reject invalid paths and symbolic links and allow up to 20,000 files and 256 MiB unpacked. A single directory inside a ZIP can become the root. A rename publishes the package. | `runtime/sublime/host.py:26-88` |
| Discover | Sorted package folders supply top-level Python modules and nested command manifests. The host records commands, global listeners and per-view listener classes. Module initialization calls `plugin_loaded`. Import failures accumulate in the reply. Discovery runs once per host. | `runtime/sublime/host.py:91-142,315-332` |
| Run | Command names derive from class names. Text commands receive a view and an Edit marker. Window and application commands receive their corresponding context. Command execution checks `is_enabled`. | `runtime/sublime/sublime_plugin.py:6-48`, `runtime/sublime/host.py:145-185` |
| Close view | Close listeners can receive read-only context. A finally block deletes cached view listeners, settings and regions and restores a different active view when applicable. | `src/sublime.rs:460-486`, `runtime/sublime/host.py:267-296` |
| Remove | A direct child other than User moves to `Removed Packages` with a unique suffix. Removal preserves package-local changes. Successful installation or removal resets the host session and reloads grammars. | `runtime/sublime/host.py:297-309`, `src/sublime.rs:684-695,705-731` |

Resources resolve under `Packages`. Settings merge matching package files in sorted order with User last. Saving writes the merged settings as UTF-8 JSON under `Packages/User`. The decoder accepts comments and trailing commas. Package code can access the Windows clipboard. See `runtime/sublime/sublime.py:640-651,684-746,785-869`.

### Protocol and coordinates

Newline-delimited JSON runs over the child pipes. A Rust worker initializes a COM single-threaded apartment and handles one exchange at a time. The UI stores one pending request and a queue for save and close events. The response reader allows a 56 MiB payload plus newline. A missing newline or invalid reply closes the connection. See `src/sublime.rs:28-99,149-256,293-301`.

1. The desktop drains edits and captures the buffer ID, revision, dirty flag, selection pairs and pane. A large buffer or an ordinary buffer larger than 2 MiB selects the paged protocol. Otherwise the desktop sends a valid UTF-8 string and native scope runs. Active saves and follow mode set the read-only flag. See `src/sublime.rs:275-369`.
2. A flat request carries native byte offsets. Binding converts selections, visible range and style starts to Unicode code points. A selection splitting a UTF-8 character fails. The flat view maintains original and inserted pieces while rebuilding the current string on each replacement. Replies express edits in **original bytes** and selected regions and reveal positions in **result bytes**. See `runtime/sublime/host.py:188-264` and `runtime/sublime/sublime.py:177-279`.
3. A paged request uses a cloned storage document and a change map in one undo group. Rust converts visible and selected offsets to Unicode points. The current Python view can issue nested `view_request` calls on the main Python thread while a paged request is active. The worker returns a result or error for each call before waiting for the final reply. See `src/sublime.rs:165-218,371-396`, `src/sublime_paged.rs:35-93` and `runtime/sublime/host.py:376-407`.
4. The worker merges duplicate and overlapping returned regions, enforces the paged 65,536-region limit, converts positions back to bytes and closes the undo group. An internal write error invalidates the result. Ordinary command replies require the original stamp to match. Flat edits must be ordered and in bounds. Post-save listeners instead check the original buffer's ID, revision and saving state. See `src/sublime_paged.rs:94-142` and `src/sublime.rs:654-683,753-813,853-860`.
5. For an ordinary buffer using paged transport, the host converts changed spans to text edits. For a large buffer it checks eligibility, maps both pane positions, bookmarks and surviving folds, applies the snapshot, increments the revision and rebinds the views. Intersected folds are discarded. See `src/sublime.rs:404-426` and `src/extension_document.rs:16-75,255-328`.

### Paged operations and limits

| Operation | Transfer or computation | Source |
|---|---|---|
| `read`, `replace` | One string can contain up to 8 MiB of UTF-8. The Python character cache holds 4,096 code points. Replacement clears the cache and shifts selections. Rust spills inserted text after at least 8 MiB accumulates and invalidates cached scopes. | `runtime/sublime/sublime.py:450-504`, `src/sublime_paged.rs:161-180,305-340` |
| `rowcol`, `point`, `line`, `lines`, `word` | Line requests can wait for the entire line index. A lines request allows 131,072 regions. Word expansion uses windows of up to 64 KiB. | `src/sublime_paged.rs:62-73,181-234,341-400` |
| `scope` | A worker-local editor lexes a bounded window with a built-in lexer. Earlier multiline state may be unavailable. Imported grammars are rejected on this path. | `src/sublime_paged.rs:235-304` |
| `find`, `find_all` | Flat views use Python regular expressions. Paged views use storage search and request up to 131,072 matches. Paged formatted extractions re-match each returned substring and can fail when surrounding context is required. | `runtime/sublime/sublime.py:375-393,534-547`, `src/sublime_paged.rs:401-436` |

### Events, cancellation and compatibility limits

The desktop checks queued events, the timer wake signal and due callbacks before detecting load, activation, revision and selection events. The host dispatches synchronous and asynchronous listener names serially. Both timer APIs use the same monotonic queue and process up to 64 due callbacks per request. A successful reply schedules the next delay between 1 ms and one day. See `src/sublime.rs:577-651`, `runtime/sublime/host.py:333-357` and `runtime/sublime/sublime.py:654-681`.

The 60-second response timeout measures a wait for Python. Each nested operation pauses that measurement during Rust processing and starts it again for the next response. Cancellation of a run, event, post-save event or timer resets the session. Dropping the host sets its cancellation flag and terminates the child. A stale ordinary command result is discarded. None of these paths reverses external file or clipboard changes made by package code. See `src/sublime.rs:92-99,178-225,487-504,540-574,753-762`.

| Limitation | Consequence | Source |
|---|---|---|
| Timer with no current document | The callback can run before response construction dereferences a missing view. The operation then reports an error despite the callback having run. | `src/sublime.rs:596-603`, `runtime/sublime/host.py:188-198,312-315,335-357,395-397` |
| Primary selection | Native extension selections can place the primary range first. Python sorts regions, and the paged finish step sorts again. Original primary order can change on a round trip. | `src/extension_document.rs:78-155,198-225`, `runtime/sublime/sublime.py:101-124,184-185`, `src/sublime_paged.rs:98-126` |
| Command palette | The API declares `is_visible` but listing does not evaluate it. A package's hidden command can appear. | `runtime/sublime/sublime_plugin.py:14-21`, `runtime/sublime/host.py:155-185` |
| Windows and panels | The shim exposes one active view and a single dialog payload. A later dialog can replace an earlier payload while retaining its callback. The input panel ignores the change callback. The platform, architecture and API version responses are fixed compatibility values. | `runtime/sublime/sublime.py:550-637`, `runtime/sublime/host.py:339-340` |

## Verification and documentation status

The native workflow fixture creates a private Windows desktop, constructs the real control and exercises lexer selection, colors, marks, folds, Unicode selections, byte-preserving moves and undo, completion, snippets, spelling, dictionary replacement and binary round trips. Grammar coverage includes nested comments, invalid reimport and inherited JSON syntax. The full upstream grammar corpus test is ignored. See `crates/editor/tests/native_workflows.rs:11-103,107-289,291-375` and `crates/editor/src/sublime_v2.rs:1021-1148`. These are source observations. No native fixture, package or interpreter was run for this review.

The checkout's `USER-GUIDE.md:70-74,204-210` describes grammar import, dictionary requirements and the separate Python process. The corrections here distinguish the custom log highlighter from native lexers, the paged transport threshold from an event cutoff, and post-save validation from ordinary command validation. Package compatibility claims and historical runtime tests remain unverified.
