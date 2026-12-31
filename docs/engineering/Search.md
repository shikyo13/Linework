# Linework 1.17.0 search

[Engineering guide](index.md) · [Architecture diagrams](Architecture.drawio) · [Overview](Overview.md)

The editor and the command line share query construction and selection. The Windows reader has separate entry points for walking a directory, consuming an existing file list and searching independent line ranges. These choices determine which failures are visible and how much data stays in memory.

## Input contract

| Entry | Behavior | Source |
|---|---|---|
| Command line | The file named by `LW_CONFIG_PATH` supplies one trimmed argument per line. Empty lines and comments are ignored. A read error produces a warning. Command arguments follow the file. A literal `--no-config` anywhere in the raw argument vector suppresses loading. | crates/search/src/options.rs:439-446, settings.rs:218-229,499 |
| Editor arguments | `Settings::from_words` parses only supplied words. Pattern files still use file or standard input. | settings.rs:231-259 |
| Pattern sources | Explicit `-e` and `-f` leave positional arguments as paths. Otherwise the first word supplies the pattern except in file-list mode. Pattern arguments split at LF outside multiline mode. Pattern files are read by line. | settings.rs:246-259,512-523,624-641 |
| Input transforms | The later of `--pre` and `-z` clears the other. Preprocessor globs select files using slash-normalized paths. A selected executable receives the path argument and the open file as standard input. Its standard output supplies the search bytes. | settings.rs:391-397,649-656, input.rs:127-159 |
| Compression | Extension precedes signature detection. gzip, bzip2, xz, zstd, LZ4 and Unix compress have signature tests. LZMA and Brotli depend on the name. Standard input goes directly to decoding. | input.rs:40-99,159-194,430-594 |
| Text | Raw mode preserves every byte. Otherwise a byte-order mark takes precedence over a named encoding. Automatic mode without a mark preserves bytes. UTF-8 with a mark loses the mark in automatic mode. Small destination buffers retain incomplete output in a spill buffer. | input.rs:247-269,307-428 |
| Offsets | A decoded UTF-16 file returns offsets in its UTF-8 representation. A range over the original bytes requires a separate offset mapping. | read.rs:20-42, sweep.rs:175-191 |

Source paths without a prefix in this reference are relative to `crates/search/src/`.

## Query and file selection

`Plan::new` compiles the primary query, optional file selection, all required and excluded file predicates, proximity predicates and context settings; `needs_whole_text` and `lines_stand_alone` (including `stop_on_nonmatch`) decide whether a file can split into parallel pieces (plan.rs:73-86). Conditions inherit case and word rules, with automatic pattern syntax even when the primary syntax is fixed. Proximity is inclusive on both sides. The current line qualifies for before and after. Each proximity condition must pass. See plan.rs:27-86,88-115,168-176.

| Decision | Result | Source |
|---|---|---|
| Empty pattern vector | Never matches. A single empty pattern has different behavior. | matcher.rs:174-178 |
| One nonempty plain pattern without word or line restrictions | A forbidden line terminator is rejected. Case-sensitive text uses a byte finder. Case-insensitive text uses Rust regex. This branch precedes engine choice. | matcher.rs:140-190 |
| Other patterns | Default uses Rust regex. Explicit PCRE2 uses its own compiler. Automatic selection tries PCRE2 if the Rust compiler fails and PCRE2 accepts the expression. | matcher.rs:191-201,488-537 |
| Editor handoff | Plain text retains a separate case setting. A transferable regular expression embeds the options. The PCRE2 and empty-set variants have no transferable pattern. | matcher.rs:174-175,197-218 |
| Match errors | PCRE2 matching stores the first error in the query. A missing match alone cannot distinguish this case. Capture expansion omits absent groups. | matcher.rs:244-282,311-349,652-726 |

For directory searches, a fixed folder exclusion takes priority. A positive glob bypasses ignored, type and hidden tests. A negative glob excludes the entry. Without a glob decision, the nearest matching ignore layer wins (`Rules::parse_from`, `verdict`, and `decide` in ignore.rs:91-118,254-282). A type exclusion still rejects an included file. An explicit keep or matching type can admit a hidden file. Link following, depth, volume and size restrictions still apply. Reparse points receive a separate target and type check. See walk.rs:238-279,341-397,581-745, pick.rs:162-246 and ignore.rs:91-118,254-282.

Within a layer the order is `.rgignore`, `.ignore`, `.gitignore` and the repository exclusion file where applicable. The last matching line in a file wins. Parent layers precede global rules and explicit ignore files. A single question mark matches one byte. Case-insensitive rules lowercase valid UTF-8 and use ASCII lowercasing for other bytes. This differs from Unicode simple case folding.

## Execution and resource use

| API | Ownership and completion | Limits |
|---|---|---|
| `stream::stream` | A caller supplies absolute UTF-16 paths by index and size hints. Worker callbacks receive complete bytes, an incomplete binary head, a large-file handoff or a Windows error. Progress includes failed visits. A callback may still begin after a stop request. | Completion order varies. A callback holding a large buffer must finish independently. Waiting for another callback can exhaust permits. stream.rs:15-121 |
| `sweep::files` | Each worker gathers output ranges, counts and timestamps. Sorting by path, raw components or timestamp happens separately. A large-file variant returns paths, metadata and mark detection to the caller. | Ordinary open failures are omitted. A caller-supplied listing is treated as fresh. A stale size can truncate a growing file or make a shorter text file appear incomplete. sweep.rs:24-73,215-311,325-352, read.rs:138-193 |
| `pieces::search` | Each worker reopens the original file object, assigns lines by their starting position, joins prefix summaries and returns results in piece order. Failure can return no result for a file. Metadata records the opened object and the later state of its path separately. | Nominal ranges are 4 MiB. A final line can extend to EOF. The initial overread is 64 KiB and grows as needed. pieces.rs:26-93,122-199,219-269,279-382 |
| `Searcher::piece` | Each piece ends at a record boundary or EOF. The caller retains the context suffix indicated by `keep_from`. A sink receives matches, context and breaks, and can stop delivery. | Multiline, file conditions or proximity require whole text in the plan. CLI scope also selects whole text. Context, passthrough, limits, PCRE2 and non-LF records preclude independent ranges. searcher.rs:14-46,118-182, plan.rs:73-86, crates/cli/src/search.rs:816-824 |

Default compute workers use three quarters of logical parallelism, clamped to 1 through 12. The read default is four times that count. `crew.rs` spawns file-reading threads lazily one by one (`found_work()`, crew.rs:3-7) so cold directory trees can scale up to 4x compute threads for I/O while small folders pay no upfront thread-spawn overhead. For files over 16 MiB, the default number of large buffers follows compute parallelism. An explicit thread count changes this permit count. Memory is limited by concurrent buffers, with no aggregate byte ceiling. See crew.rs:3-54,68-112, turns.rs:12-78 and read.rs:125-206.

## Failure behavior and compatibility cases

The normal command path consumes preprocessor output before collecting diagnostics. A full diagnostic pipe can stall completion. An early stream error can also bypass the final wait. Both named files and folder visits use this sequence. See input.rs:144-157,231-242 and crates/cli/src/search.rs:312-320,544-560,789-809.

An unreadable ignore file can be indistinguishable from an empty one. A failed continuation of directory enumeration is treated as the end of a listing. Absence of results does not establish a complete scan. See walk.rs:226-228,355-360,539-569.

| Existing source tests | Coverage |
|---|---|
| input.rs:607-679 | Compressed streams, character boundaries, terminal reads after truncation |
| matcher.rs:747-790, plan.rs:183-204 | Engine selection, anchors, replacement groups, proximity and file predicates |
| pick.rs:260-301, ignore.rs:292-326, walk.rs:793-801 | Inclusion order, type snapshots, directory visits and panic propagation |
| pieces.rs:418-443, stream.rs:169-281 | Rename, growth, shrinkage, missing files, binary input, stop and panic |
| searcher.rs:421-502 | Whole input and line-by-line context, match limits, inversion and multiline blocks |

Additional compatibility cases include passthrough with no matches or a matchless first piece, stop-on-nonmatch with trailing context, invalid UTF-8 after an empty match, stale positive sizes and truncated UTF-16 across the two readers. The listed tests do not establish these combinations.

## Input selection

The compatibility options `--mmap` and `--no-mmap` do not select an execution path (`crates/search/src/options.rs:154-155`). The matcher receives bytes from readers or document pieces. Storage may back the original document separately. An offset mapping in a paged document does not imply a forced memory-mapped CLI search. The named-file sweep and input transformation paths are described above (`crates/search/src/sweep.rs:232-329`, `input.rs:4-20`).
