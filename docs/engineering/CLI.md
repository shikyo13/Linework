# Linework command-line and MCP reference

[Project index](index.md) · [Architecture](Architecture.drawio) · [Windows desktop](Desktop.md)

Source paths are relative to `crates/cli/`. The reference covers the reviewed Windows source. The tests below describe expected results. Installed binaries, performance comparisons and deployment were not verified.

## Build and command routing

The GPL-3.0-or-later package builds `lw` from `crates/cli/src/main.rs` in its own Rust 2021 workspace. The release profile enables thin LTO and strips symbols. The build script reads the repository root package version, which supplies `LINEWORK_VERSION` for the CLI and MCP handshake. The generated man page uses the CLI package version, currently 0.1.0. The two version fields can differ. See `crates/cli/Cargo.toml:1-28`, `crates/cli/build.rs:5-22`, `crates/cli/src/main.rs:160-168`, `crates/cli/src/serve.rs:807-818` and `crates/cli/src/generate.rs:66-69`.

| Dependency | Role | Evidence |
|---|---|---|
| `linework-storage`, sibling path | Document ranges, indexes, search and conflict-aware saves | `crates/cli/Cargo.toml:15`, `crates/cli/src/read.rs:523-636`, `crates/cli/src/search.rs:394-482`, `crates/cli/src/editfile.rs:320-344` |
| `linework-search`, sibling path | Patterns, selection, input transformation, folder walk and partitioned search | `crates/cli/Cargo.toml:16`, `crates/cli/src/search.rs:18-26,147-162,508-593,615-673` |
| `linework-project`, sibling path | Symbol analysis, concurrent planning and replacement records | `crates/cli/Cargo.toml:17`, `crates/cli/src/context.rs:210-300`, `crates/cli/src/main.rs:442-481,560-573` |
| serde 1 with derive, serde_json 1, blake3 1 | Typed requests, JSON records, source revisions and plan IDs | `crates/cli/Cargo.toml:18-20`, `crates/cli/src/agent.rs:73-104`, `crates/cli/src/editfile.rs:14-52,92-98,235-248` |
| tempfile 3, memchr 2, regex 1 | Persistent diagnostic captures, record boundaries and expression matching | `crates/cli/Cargo.toml:21-23`, `crates/cli/src/diagnose.rs:22-30,313-343`, `crates/cli/src/read.rs:389-395` |
| windows-sys 0.59 | Process and filesystem events, profiling and memory estimates | `crates/cli/Cargo.toml:24`, `crates/cli/src/wait.rs:14-49`, `crates/cli/src/sampler.rs:17-31`, `crates/cli/src/sort.rs:282-300` |

`lw serve` selects the persistent server. One-shot execution selects help, a structured command, a file utility, `wait` or the shared search settings parser. Any unrecognized first word becomes a search pattern. `search` aliases `find` and reverses exactly two plain arguments if the first is a directory and the second does not exist. `find` always takes the pattern first. The option terminator is `--`. Search configuration uses `LW_CONFIG_PATH` unless disabled by `--no-config`. The file utilities and `wait` parse independently. See `crates/cli/src/main.rs:16-20,86-188`, `crates/cli/src/help.rs:1134-1142` and `crates/cli/src/gnu_args.rs:39-108`.

## Search and reads

| Operation | Contract | Source |
|---|---|---|
| `find`, `count`, `files` | Named paths run in argument order. With no path, redirected stdin takes precedence over the current directory except for listing. Folder order defaults to path order. Exit 0 indicates a result, 1 no result and 2 an error. A quiet match takes precedence over recorded errors. | `crates/cli/src/search.rs:121-216,509-532,594-612,675-701` |
| `lines`, `info` | Ranges are one-based and inclusive. All requested files open before output. A plain tail reads backwards. Sequential reads bypass the index, short early runs try a prefix and other runs request an index. CR, LF and CRLF delimit lines. The indexed count in `info` can include a final empty line suppressed by `lines`. | `crates/cli/src/read.rs:359-423,470-639`, `crates/cli/src/main.rs:260-279` |
| `--since`, `--until` | Ordered LF-delimited logs support ISO, common web logs and syslog. Detection scans up to 16 MiB and considers the first 200 bytes per line. A time alone inherits the first date. The upper bound includes the precision supplied. Offsets use the local clock fields without timezone conversion. Sparse timestamps and timestamps inside continuation text can defeat the bisection assumptions. | `crates/cli/src/time.rs:23-55,73-124,142-233`, `crates/cli/src/main.rs:219-245` |
| `defs`, `uses`, `outline`, `show` | Syntax and spelling provide candidate locations. Definition lookup tries literal names, qualified owners, then bare names. Plain text can fall back to 20 mentions. JSON omits that fallback. Direct symbol parsing has a 4 MiB limit. Direct `defs` and `uses` allocate the file before checking its size. | `crates/cli/src/main.rs:560-573,607-636`, `crates/cli/src/read.rs:20-95,112-177,207-255,291-357` |
| `changes`, `--changed` | The initial scan saves a baseline. Later scans compare relative path, size and write time, then advance it. Filtered search consumes added and modified paths without advancing the baseline. Equal-size changes preserving the timestamp are invisible. | `crates/cli/src/main.rs:308-353`, `crates/cli/src/marks.rs:16-97`, `crates/cli/src/search.rs:574-590` |
| `open` | Checks for a sibling `Linework.exe`, passes `--reuse-window --` and targets. `--dry-run` prints the invocation. A normal call can display a window. | `crates/cli/src/main.rs:354-373`, `crates/cli/src/serve.rs:250` |

### Input decisions

1. An explicit file needing conversion, preprocessing or unpacking enters the input layer before the time-span branch. That route passes zero starting offsets. Time filtering on transformed input is unverified. A plain named file up to 4 MiB normally takes the whole-buffer path. Multiline and scoped queries can also require large whole buffers. See `crates/cli/src/search.rs:304-349,788-829`.
2. A time span or an eligible large file can use parallel storage search. Eligibility excludes PCRE2, multiline, inversion, context, passthrough, stop-on-nonmatch and NUL-delimited records. Otherwise the fallback streams blocks. Multiple conditions can require a full read even in that path. See `crates/cli/src/search.rs:351-367,394-482,816-865`.
3. The folder walk collects worker results before ordered emission. Independent lines permit a separate large-file pass. Marked or transformed files and failed piece reads return to whole-file handling. Unpacking requests whole container reads during traversal. See `crates/cli/src/search.rs:535-612,615-673` and `crates/cli/src/search/printed_pieces.rs:29-61`.
4. In automatic binary handling a walked file with a NUL in its initial 64 KiB is skipped. A later NUL suppresses count results. Named inputs use conversion mode, which can retain counts and emit a binary notice. The large-file engine checks the header and selected text. See `crates/cli/src/search.rs:39-56,251-260,440-475,703-758,867-917`.

Search JSON uses one-based line and character column, zero-based byte position and half-open byte ranges relative to the displayed text. Partial reads can report a null column or unknown trailing omission. Text columns use byte positions. The summary includes `cut_short` and excludes its own bytes from the result budget. The output budget does not constrain input buffers. Match ranges stop at one million per search block and at 1,000 in the symbol reporter. The latter recomputes textual spans on selected lines, so individual spans can include unrelated occurrences. See `crates/cli/src/printer.rs:495-505,757-768,824-917,1047-1060`, `crates/cli/src/report.rs:22-35,75-103,153-165,185-240` and `crates/cli/src/search.rs:188-201,237-249`.

## Editing and recovery

`LINEWORK_PROFILE` overrides the default `Linework` directory under `LOCALAPPDATA` or the system temporary directory. The index cache uses `line-index`. Storage saves can use `save-records`. Folder baselines use `marks/<folder-hash>-<mark>.tsv` with an absolute root header and sorted path, size and time columns. Punctuation in a mark can collapse to the same underscore and concurrent writes share one temporary name. See `crates/cli/src/main.rs:48-54,180-186,294-296,418-420` and `crates/cli/src/marks.rs:27-73`.

| Operation | Record and transition | Recovery |
|---|---|---|
| `replace` | CLI writes unless `--dry-run` is present. Candidate selection uses the folder query. Replacement maps only part of the matcher settings into storage options. Batches of up to 256 files record planned edits in `changes` before parallel saves. A failure can leave successfully saved files in place. | `undo --list` shows up to 20 records. `undo [CHANGE]` reports restored and refused files separately. Refusals return status 2. See `crates/cli/src/main.rs:71-84,281-305,412-481,525-557`. |
| `edit` preview | JSON `changes` carries path, old and new text, optional one-based line and optional BLAKE3. Each literal must be unique in its search range. Accepted files are regular writable single-link UTF-8, optionally with BOM, up to 4 MiB. Limits are 256 edits and 64 MiB combined source and patch text. | `transactions/<id>/plan.json` retains the full old and new text. Preview excerpts may be clipped. Input or plan mismatch stops execution. See `crates/cli/src/editfile.rs:14-52,57-195,213-264`. |
| `edit --apply ID` | A profile writer lock and plan digest guard execution. All documents are staged before `started`. Each `saving-N` marker precedes a sequential save. Success records `applied`. Other readers can observe intermediate file versions. | Failure attempts reverse-order restoration. Already-original bytes are skipped. Only matching after-images are reversed. Third states remain untouched and are reported. See `crates/cli/src/editfile.rs:266-344,385-412`. |
| `edit --undo ID` and `edit --recover ID` | Undo preflights an applied plan and marks it `reverting`. Recovery accepts only `started` and `reverting`. Successful restoration records `aborted` for interrupted apply or `undone` for an applied plan. | `edit --list` identifies unfinished journals. Their files and storage recovery records must remain available until resolution. A conflict requires reconciliation with the recorded revision before retry. See `crates/cli/src/editfile.rs:197-211,282-318,349-412`. |

## MCP protocol and execution

`lw serve` (`serve.rs` `run`, `TOOLS`) uses line-delimited JSON-RPC 2.0 on standard input and output. Supported protocol dates are 2025-06-18, 2025-03-26 and 2024-11-05. Unsupported version requests receive the first version. The server supports `initialize`, `ping`, `tools/list`, `tools/call` and `notifications/cancelled`. Parse errors use -32700 and unknown methods use -32601. Tool errors use `isError` alongside text content. Each tool in `TOOLS` declares `Field` and `Kind` descriptors (`crates/cli/src/serve.rs:118-127`) that translate JSON object arguments directly into CLI argv flags before dispatch. During `lw serve`, `keep_notes()` captures `note!` stderr warnings into a static `NOTES` buffer (`crates/cli/src/main.rs:25-46`, `crates/cli/src/serve.rs:4-7`) so MCP clients receive diagnostic notices alongside the tool result instead of losing them on stderr. See `crates/cli/src/serve.rs:18-21,675-695,727-834`.

| Interface | Behavior | Source |
|---|---|---|
| `search`, `search_count` | Read-only hints, plain results by default, optional JSON. Their contracts reject `output`. | `crates/cli/src/serve.rs:125-146,430-440,675-688` |
| `find`, `count` | JSON by default. File export removes JSON and budget arguments, writes plain output and returns counts. The destination is truncated before search starts. A destination aliasing an input can destroy that input. | `crates/cli/src/serve.rs:147-163,535-545,585-650` |
| `replace` | Omitted `preview` defaults to true. Explicit false saves. A null value violates the boolean schema but is currently skipped before runtime type checking, which can also select a write. | `crates/cli/src/serve.rs:199-215,372-395,446-479,821-828` |
| `batch`, `show` | Up to 64 independent file requests share a parsed snapshot per path. Results preserve request order. Buffered consecutive simple calls can coalesce without waiting. Another message, including a write, ends the group. | `crates/cli/src/batch.rs:8-89,91-149`, `crates/cli/src/serve.rs:761-773` |
| `context` | A tracked diff against a verified Git commit or a focused file and line includes candidate callers, tests, changes and source hashes. Git output is capped at 8 MiB. Reference collection uses up to 32 names and 256 results per category. | `crates/cli/src/context.rs:35-71,134-153,178-223,302-335,368-429` |
| `diagnose` | MCP replays an existing log. CLI capture starts a child directly, stores combined stdout and stderr in `diagnostics` and returns its exit code. Only new captures look up source snippets under the working directory. The parser checks up to 64 KiB per line and retains up to 256 distinct findings. Raw logs may contain sensitive output. | `crates/cli/src/diagnose.rs:22-69,72-154,164-222,224-344` |

The usual 100,000-byte allowance applies to result content. Notes, metadata and protocol framing can add bytes. Context defaults to 32,768 bytes and diagnostics to 16,384. Structured limits discard entire array rows, report `incomplete` and `truncated`, or reject metadata that cannot fit. File tools use a capped writer and must receive actual filenames. Empty input arrays can otherwise fall through to the server's stdin. See `crates/cli/src/serve.rs:446-474,523-582,652-673`, `crates/cli/src/response_limit.rs:3-28`, `crates/cli/src/context.rs:419-428`, `crates/cli/src/diagnose.rs:266-280`, `crates/cli/src/cut.rs:235,264-265` and `crates/cli/src/sort.rs:197-199`.

### Live replacement

The original process owns the client pipe. Initialization starts a parent-directory watcher. Windows uses change notifications with sharing-violation backoff. The macOS watcher uses a vnode subscription. These platform-specific branches alone do not establish portability of the entire CLI. A failed subscription triggers reconciliation and exponential retry from 250 ms to 32 s. A missing watcher thread selects a two-second fallback. See `crates/cli/src/events.rs:23-132,171-239,312-375` and `crates/cli/src/live.rs:234-298`.

A changed executable identity at the pinned path can start `serve --worker-v1`. Acceptance requires the negotiated protocol, the server name, every prior tool name and input schema, and a second identity check. The handshake times out after three seconds. An unavailable or incompatible image leaves the current server in place. Pending serial calls delay replacement. Older workers can finish waits, and cancellation follows request IDs across generations. Disconnects return an error without automatic replay because an edit may already have completed. See `crates/cli/src/live.rs:17-109,116-231,334-361,386-475`.

Runway session receipts use `sessions/<pid>.json` and are removed on normal connection teardown. The base is an absolute `RUNWAY_HOME` or `.runway` under `LOCALAPPDATA` or `HOME`. Activity records use `activity-v1/lw-<UTC-day>.jsonl`, fixed operation and client labels, elapsed time and status. `ZERO_TOOL_LOG=0` disables activity writes. The daily append check uses 16 MiB and file creation triggers cleanup of matching logs at least seven days old. See `crates/cli/src/live.rs:301-317,363-384` and `crates/cli/src/activity.rs:13-34,85-133,147-198,212-276`.

## File utilities and wait conditions

| Command | Implementation and limits | Source |
|---|---|---|
| `cut` | One-based field or byte ranges, merged and optionally complemented. Character mode also counts bytes. Regular files use ordered 16 MiB pieces. Stdin carries an unfinished record. Direct output creation can truncate existing files. Canonical-path comparison cannot distinguish every hard-link alias. | `crates/cli/src/cut.rs:22-96,114-198,200-243,287-326`, `crates/cli/src/chunks.rs:225-239,254-275` |
| `split` | File modes include lines, bytes, maximum line-preserving size, proportional pieces and round robin. Stdin excludes numbered modes. File copying can leave completed pieces after failure. Streaming suffix exhaustion can occur after earlier writes. Round robin opens all output files. | `crates/cli/src/split.rs:107-219,246-335,352-388,390-478` |
| `sort` | Sample sort partitions entries, spills runs and merges sorted key ranges. `-S` guides part size, with a 32 MiB part minimum. A skewed key range can still require large input and output allocations. Windows spill files use delete-on-close. File output stages a sibling before rename. The plain comparator can ignore a local reverse modifier on a single whole-line key. | `crates/cli/src/sort.rs:218-254,296-300,488-595,697-716,772-870,888-961`, `crates/cli/src/sort_order.rs:23-26,150-218` |
| `look` | Prefix bisection on sorted data uses 64 KiB cached blocks. Multi-key mode switches to a parallel scan when estimated probe bytes exceed file length. It retains matching offsets before writing lines. Reads during a concurrent shrink can leave stale bytes because short reads go unchecked. | `crates/cli/src/look.rs:46-135,152-199,202-259` |
| `wait` | Existing folders use recursive Windows notifications (`ReadDirectoryChangesW` in `wait.rs`, with `poll` and `settle` loops). Process handles signal exit (up to `MOST_HANDLES = 64`). Files and logs are checked every `TICK = 100 ms` using a `BLOCK = 16 MiB` read buffer. Identity, size and a `TAIL = 64`-byte tail detect common log rotations. Partial lines retain up to `LONGEST = 1 MiB` between reads. A final log pass can prioritize a matching line over another event. Exit 1 covers timeout or cancellation. MCP waits run separately and cancelled calls receive no reply. | `crates/cli/src/wait.rs:39-49,205-293,520-610,640-686,699-827,959-1087`, `crates/cli/src/serve.rs:776-805` |

The ordered task runner permits twice the worker count of pending positions. If a later worker fails after an earlier worker reserves an index but before that worker checks the failure flag, the earlier slot can remain empty. The sink has no cancellation condition while waiting for that slot. This is a static failure scenario in `crates/cli/src/chunks.rs:159-214`. Output cleanup also depends on the writer still being present when dropped. A final flush failure after ownership transfer can leave a partial output at `crates/cli/src/chunks.rs:217-260`.

## Verification and documentation status

| Existing evidence | Scope |
|---|---|
| `crates/cli/tests/agent.rs:56-128,130-208,209-382` | Read-only versus export tools, alias order, diagnostics replay, batch barriers, Git context, stale revisions, byte restoration and interrupted writes. |
| `crates/cli/tests/live.rs:10-130` | A copied Cargo binary substitutes for a replacement on a real stdio connection. Cross-version compatibility remains unverified. |
| `crates/cli/tests/cut_short.rs:21-47`, `crates/cli/tests/large_files.rs:39-93`, `crates/cli/tests/wait.rs:32-71` | Odd UTF-16 tails, large-file offsets, late NUL, log growth, PID exit and timeout. |
| `crates/cli/src/sort.rs:924-955,1127-1164` | The randomized comparison fits the minimum part allowance. It does not demonstrate an actual spill. |
| `crates/cli/src/help.rs:525-554,1120-1124,1171-1185,1270-1284` | This reference corrects the streaming, suffix preflight and profile-retention descriptions. Built-in Markdown is generated from the topic table. |
| `crates/cli/src/generate.rs:21-36,208-218`, `crates/cli/src/main.rs:16-20` | The shell command list omits several implemented commands. Its test checks option names. The dispatch table defines available commands. |

### Generated reference corrections

The checkout's `docs/lw.md:1-1613` is generated by `lw help --markdown` from `crates/cli/src/help.rs`. Its command syntax, alias rules, baseline model, structured edit states and diagnostics replay remain useful. This reference corrects the following operational claims. The original generated file is unchanged.

| Guide lines | Corrected scope |
|---|---|
| 89-90, 843-851 | Exit status 0, 1 or 2 describes search. A diagnostic capture returns the child process status (`crates/cli/src/diagnose.rs:313-344`). |
| 167-168, 210-213, 1029-1033, 1330-1334 | Size alone does not guarantee parallel search, a line index or streaming decompression. The search path depends on the requested operations. The timing and compatibility comparisons are historical claims without an independent measurement here. See [Input decisions](#input-decisions) and `crates/cli/src/read.rs:470-639`. |
| 291-303, 313-314, 334-338 | Search candidates and replacement matches can differ. The change record supports file-by-file undo. A refused restoration can leave a partially applied change (`crates/cli/src/main.rs:71-84,281-305,442-481`). |
| 597-603, 607 | The fallback to plain mentions applies to text output. JSON consumers receive definitions (`crates/cli/src/read.rs:207-255,291-357`). |
| 670-672, 709-710, 740-744, 773-775 | Streaming split can run out of suffixes after earlier writes. Failed cut output can survive a final flush error. A sort buffer size does not cap peak allocation. See [File utilities and wait conditions](#file-utilities-and-wait-conditions). |
| 960-968, 1234-1255 | The byte allowance can exclude metadata and framing. File export can truncate its destination before any match. A file-only tool needs a nonempty input list. Partial reads can leave a column or trailing omission unknown. See [MCP protocol and execution](#mcp-protocol-and-execution). |
| 1544 | `--account` collects worker and process timing, but the call passes an empty gathered-result slice and zero write duration. The header's file, byte, line and output totals and per-unit costs are unreliable (`crates/cli/src/main.rs:205-215`, `crates/cli/src/account.rs:21-28,41-48,77-80`). |
| 1596-1612 | The profile also holds diagnostic captures and full edit plans. Deleting `transactions` can remove the only plan available for interrupted apply or undo. Retention includes both `save-records` and unfinished transactions. See [Editing and recovery](#editing-and-recovery). |

## Diagnostic ownership

The static NOTES value in `crates/cli/src/main.rs:25-46` is process-wide. Its mutex protects an optional message vector. The normal path prints to standard error. The server wraps command execution with keep_notes and kept_notes, which install and then take the vector so diagnostics can accompany the response. This is shared state with no per-request or per-thread key (`serve.rs:549-551,609-612`).

A wait request instead registers its request ID and cancellation flag and starts a dedicated thread. The dispatch loop stays available for ordinary calls and cancel notifications. A finished wait removes its entry. Cancellation suppresses its reply. The worker shares the output writer and does not establish an independent NOTES buffer (`serve.rs:777-805`). A diagnostic written through the shared helper during another capture would follow the active process-wide destination.
