# Linework 1.17.0 workspace services

[Engineering guide](index.md) · [Architecture diagrams](Architecture.drawio) · [Overview](Overview.md)

## Folder search

The editor translates panel fields to an argument vector. Defaults include literal matching, case-insensitive text, case-insensitive globs and support for Git ignore files outside a repository. An explicit `-e` protects a leading dash. List fields split at commas, semicolons and spaces. That split can break brace alternatives or paths containing spaces. The formatted display string is unsuitable as a general shell escape function. See crates/project/src/ask.rs:32-122 and search.rs:50-91.

Sources in this reference are relative to `crates/project/src/` unless qualified.

| Step | Contract | Source |
|---|---|---|
| Request | Reject an entirely empty pattern set and require a directory except in buffer-only mode. Compile a [search plan](Search.md). A literal replacement bypasses capture expansion. | search.rs:281-301 |
| Open text | Search revisioned strings and streams first. Exclude their paths from the subsequent disk walk. A separate buffer identifier distinguishes untitled documents. Clean disk-backed tabs can supply revisions. | search.rs:25-39,176-191,316-365 |
| Disk | Explicit files go directly to the scanner. The Windows traversal excludes .git, .hg, .svn, node_modules and .venv. A failed directory visit can add an error. Other platforms return an unavailable-walker error for directories. | search.rs:404-411,483-525 |
| Large files | Independent lines in unmarked UTF-8 permit a piece search above 16 MiB. Unusable pieces fall back to an ordinary scan. A contiguous partial result can resume at its final position. | search.rs:510-548,575-610,777-804, search/large.rs:16-22,37-79 |
| Other input | The project reader samples up to 8192 bytes. It rejects UTF-32, detects UTF-16 with a mark or zero-position heuristic, and can classify binary data. Invalid unmarked UTF-8 can restart as Windows-1252. Transcoding errors fail the read. | text.rs:14-74,81-108, search.rs:585-610 |
| Collection | Open groups precede disk groups. Disk order compares uppercase path components. Results carry hit indices, omissions, byte lengths, preview strings and optional enclosing scopes. | search.rs:93-159,366-402,551-557,928-992 |
| Bounds | The default is 10,000 hits. The 32 MiB result allowance covers selected payloads. Workers charge after scanning. A whole-file query or a very long line can require substantially more memory. | search.rs:73-85,404-411,458-482,725-774,841-873,907-910,945-949 |

Lines and columns start at one. Lines count CR, LF and CRLF. Columns count Unicode scalar values. Offsets and lengths address logical UTF-8 bytes. Display previews may be clipped. A truncated result can report more matched lines than retained hits. The large-file test deliberately expects four selected lines and three hits. See search.rs:810-837,928-959 and tests.rs:347-361.

## Replacement and undo

Selection is by hit index. The request groups unique indices by file or buffer identity. Already open sources produce descending edit lists. Validation compares the revision and original matched spans before applying any edit. A source whose open state changed can be refused. See search.rs:1078-1114,1130-1195.

For a disk candidate the apply path compares metadata and BLAKE3, opens a storage document, rejects overlapping ranges, checks the original text and creates shifted reverse edits. If a changes directory was supplied, the edits are synchronized before the save. An error can affect one file while others succeed. The path hash and document open are separate operations. No common atomic commit spans the files. See search.rs:1169-1202,1216-1255.

| Profile data | Contents and recovery | Source |
|---|---|---|
| `changes/*.jsonl` | A millisecond identifier, time and original command precede per-file rows. Each contains an absolute path, resulting length and triples of new offset, new bytes and old bytes. Byte strings use hexadecimal. Save, finished and undone markers follow. | change.rs:119-180,292-297 |
| Change undo | The most recent eligible record or a named record is traversed in reverse file order. Workers compare resulting length and the bytes at edited positions. Unsaved open files can be refused. A record without a saved marker can suppress an error, even when restoration is uncertain. | change.rs:251-289,299-359 |
| `transactions/` | The separate coordinated edit operation identifies a plan by its content hash and requires the writer lock. Interrupted started or reverting states are eligible for recovery. | crates/cli/src/editfile.rs:385-412 |

Change records retain command arguments and both versions of edited text. Profile data requires the same access controls as the files under edit. The change history, transaction plans and storage save records serve different recovery paths.

## Definitions and references

An index (`Index::definitions`, `references`, `complete`, `vocabulary` in symbols.rs) includes paths, definitions, identifier occurrences, completion frequencies, skipped files, issues, cancellation and a limit indicator. The Windows workspace index favors open buffers. Each source is limited to 4 MiB and the use counter is checked at one million. Completion vocabulary takes up to 8,000 entries. A single-source API can return an empty result for an oversized or unsupported file. See symbols.rs:16-101,108-215,690-726.

Tree-sitter supplies Rust, Python, JavaScript, TypeScript, TSX, Go, C, C++, C# and Java. A lazy cache stores tag queries. C and C++ function declarators can expand to include bodies. PowerShell, shell, Ruby, Lua, Markdown and SQL use line patterns that produce definitions only. A heading extends to the next recognized heading. See symbols.rs:423-563.

References match identifier spelling. They do not resolve a declaration by type or binding. The workspace index filters definition names over 256 bytes and identifier names over 128 bytes. Scope chains include nodes starting later on the same line, which supports exported declarations and can overstate containment for several declarations on a line. `FileDefinitions` borrows a single snapshot for repeated lookups. See symbols.rs:236-301,357-421,651-726.

## External commands

A missing tool configuration means an empty list. A malformed configuration is an error. The starter formatter requires Python. The JSON root contains a `tools` array with required `name` and `program`, optional `args`, optional `shortcut`, and a lowercase `mode` of `output` or `filter`. The program and individual arguments expand `{folder}`, `{file}` and `{filename}`. Selected text goes to standard input. See process.rs:28-83,129-159.

The suggested build command checks Cargo, an already configured CMake build directory, an npm build script, Go and Python in that order. Build commands use the Windows command interpreter or a POSIX shell. User tools use a program and separate arguments. Both execute in the workspace with the caller's privileges. See process.rs:86-159,222-239.

On Windows the child starts without a console. Job attachment is attempted after launch and failure is tolerated. Two output readers send 8 KiB blocks through a bounded channel. A filter separates diagnostics from output. Retention is capped at 16 MiB per destination. Cancellation attempts to stop the attached family and direct child. The loop can finish two seconds after child exit even with open pipes. A successful filter requires a successful exit, no cancellation, no observed overflow and valid UTF-8. A pipe read error ends its pump, so complete output is not guaranteed. See process.rs:161-205,208-332.

Diagnostic recognition covers colon positions, parenthesized locations and Python tracebacks, with ANSI removal and relative path resolution. Existing tests cover process output, a JSON filter, elapsed-time rejection, references, names, mixed line endings, changed files, cancellation and shared search limits. See process.rs:334-391 and tests.rs:10-247,249-418. The sorted comparison examples are in crates/project/examples/folder_search.rs:9-39 and name_index.rs:7-24.

## Open files and batch boundaries

An open-buffer snapshot shadows the normalized disk path. A dirty tab omitted from the supplied snapshots enters the skip set. A large clean open file can supply its bytes from disk while retaining open-buffer identity, so replacement remains an editor operation. The distinction is between the source of bytes and the owner allowed to apply edits (`crates/project/src/search.rs:182-190,316-366,469,618-620,1130-1164`).

The desktop groups selected hits by source in a BTreeMap and walks the groups in order. The CLI replace command handles batches of up to 256 files with parallel planning and saves. Both paths can report partial progress. Neither operation provides a single atomic commit across all files (`crates/project/src/search.rs:1130-1224`, `crates/project/src/change.rs:140-208`, `crates/cli/src/main.rs:443-479`).
