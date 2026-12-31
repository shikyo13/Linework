# linework-storage 0.1.0 reference

[Engineering guide](index.md) · [Architecture diagrams](Architecture.drawio) · [Overview](Overview.md)

`linework-storage` provides a Rust document model, positional reads, search, multi-range edits, revision checks, persistence and draft recovery. The crate has its own Rust 2021 workspace and declares GPL-3.0-or-later. Source locations below are relative to `crates/storage/src/` unless otherwise indicated. Version and dependency ranges come from `../Cargo.toml:1-24`.

## Document interface

| Operation | Contract | Source |
|---|---|---|
| File access | `read_bytes_at` fills the exact raw range. Overflow and premature EOF are errors. Windows readers can move the file cursor. `DiskState::of` records presence, file identity, size and modification time without scanning contents. | lib.rs:35-48,88-174 |
| New document | `empty` starts with UTF-8 and the platform newline. `empty_as` initializes a clean document, rejects hexadecimal and enables the selected codec's byte order mark when available. | lib.rs:252-287 |
| Open | `open` detects encoding. `open_as` selects a codec explicitly. `open_deferred` postpones background counts until `start_indexing`. | lib.rs:288-321 |
| Read | Offsets count logical bytes after decoding and BOM removal. `read` clips to EOF. `read_into` requires an exact in-bounds interval. `char_boundary` scans back at most three bytes over UTF-8 continuation bytes. | lib.rs:198-200,548-579 |
| Snapshot | Clone shares the current and saved roots, archive cache and source handles. The clone starts with empty history and no open group. Dirty state compares root identity, codec and BOM. | lib.rs:200-250,451-476 |
| Edit | `replace_many` requires ordered, nonoverlapping ranges against one revision and applies them in reverse before one commit. `replace_from_file` keeps the supplied file open while referenced. The raw byte edit functions do not validate inserted UTF-8. | lib.rs:580-591,634-682 |
| Worker result | `apply_snapshot` requires one undo entry with the same starting root. `adopt_save` transfers the saved checkpoint without replacing current edits or undo history. Save completion ordering belongs to the caller. | lib.rs:683-693,854-865 |
| History | Nesting ends with one undo step if the root changed. Undo and redo protect the base first. `take_over` closes open groups and can retain a readable earlier version. Prior reloads have a 4 GiB retention budget with the latest retained even when larger. | lib.rs:694-712, history.rs:6-28,72-101,154-212 |

### Encoding and line endings

Automatic detection checks a 32 KiB prefix. UTF-32 signatures cause an error in the codec detector. UTF-8 and UTF-16 marks take precedence over zero-byte distribution and UTF-8 validation. A detection error with zero bytes and a file at least four samples long triggers three additional interior probes. All probes must be nonempty, free of zero bytes and contain at most 1% disallowed control bytes. An incomplete UTF-8 scalar at the end of a nonfinal sample is accepted. `set_detection` selects process-wide legacy guessing or a fixed fallback. Guessing uses up to 4 MiB of the supplied bytes. Windows-only code pages use a cached conversion table with the lower byte chosen for duplicate characters. See codec.rs:43-206,220-304 and lib.rs:317-344.

Native UTF-8 input up to and including 24 MiB is read into owned memory and, in automatic mode, validated in full. Invalid text after a UTF-8 BOM fails that check. Larger native input uses an external file source. Opening does not validate its entire UTF-8 stream. Other codecs decode to a temporary source and retain the digest of the original bytes. A failed guessed legacy decode retries Windows-1252 even on an I/O error. Hexadecimal mode formats 16 bytes per row with a space between pairs. Conversion on save checks representability. Hexadecimal output ignores ASCII space, tab, CR and LF and rejects incomplete pairs. See lib.rs:345-390 and codec.rs:324-510.

The first terminator in the sampled logical text sets the preferred newline, falling back to CRLF on Windows and LF elsewhere. A first CR at the final sample byte is interpreted as CR even if the next byte is LF. `set_newline` changes the preference. `convert_eol_observed` converts into temporary storage with CRLF handling across 512 KiB reads and reports each affected input byte and replacement length. Cancellation can occur after callbacks but before commit. `known_encoded_size` can answer from native length plus mark or a clean saved stamp. Otherwise `encoded_size` runs the encoder against a counting sink. See lib.rs:391-398, eol.rs:10-80 and encoded_size.rs:5-38.

### Reload and coordinate mapping

`refresh_from_disk` returns unchanged on an equal stamp without a recount request, and reports a conflict for a changed dirty reader. The tail-only path requires growth of the same file, previous size at most 24 MiB, native encoding, no retained edits and a byte-verified protected prefix. It appends a memory or disk source. Other cases use `reread` and `take_over`. A clean, single-disk-source reload can reuse line counts on fresh bytes. See lib.rs:713-752,880-954.

`ChangeMap` translates successive edit coordinates to disjoint original offset, deleted length and inserted length triples without copying payloads. `FoldMap` merges hidden ranges and uses prefix sums to map visible to physical offsets. Carets and exclusive ends differ at a seam. Structural folding uses braces, indentation, markup or Markdown heuristics. Markup and Markdown interpretation uses a maximum 1,024-byte line prefix. Closing tags pop by position without checking tag names. See change_map.rs:18-125 and folds.rs:6-87,113-159,219-393.

`find_kept` compares a range with 64 bytes of context at the old position or the old distance from EOF. It expects an ordered range. Subtracting a reversed range can overflow. Redo placement expands context up to 256 KiB and checks uniqueness within bounded windows. The range and displacement limits are each 64 MiB. A verified whole-prefix append can preserve an otherwise ambiguous position. Failed placement leaves redo pending. Results returned by `pending_redo` must still match the current, before and after roots at acceptance. See kept.rs:6-104 and history.rs:109-153.

## Source and index architecture

`Root` is an optional shared AVL node. Each leaf references a byte range in a source. Branches retain length, edge bytes and lazily cached counts. Split and join preserve untouched subtrees. CR followed by LF across a seam counts once. Shared-prefix and suffix calculations depend on source identity and aligned offsets. The same bytes copied to another source do not establish sharing. See tree.rs:7-180,243-297,312-357.

| Source or index | Behavior | Source |
|---|---|---|
| Backing | Memory, disk at an origin, random-access recovery archive or a patched view. Large reads bypass the twelve-slot page cache. A thread can reopen a Windows file object with shared read, write and delete access or use the shared handle. | source.rs:18-22,45-103,143-190,795-888 |
| Dense literal replacement | Splicing retains unchanged pieces and one shared replacement. A one-million-match limit or early density forecast switches to a new scan building a virtual patched source with relative hit offsets, optional variable lengths and the old tree. Read operations reconstruct each requested region. | splice.rs:141-224,269-411, patched.rs:8-75,124-183 |
| Native extension | `file_range` yields a handle and offset only for a supported contiguous leaf. Ordinary captured memory can acquire a temporary file. Virtual deltas can decline. `spill_inserted` requires a group and coalesces insertion memory into private file extents. | spill.rs:7-102, source.rs:299-321,605-623 |
| Unicode | First use builds a cancellable sparse index in 256 KiB UTF-8 blocks. `char_len`, `byte_to_char` and `char_to_byte` count Unicode scalar values. A partial scalar at a requested byte boundary is invalid. | unicode.rs:11-97,99-179, source.rs:322-344 |
| Line directory | Cumulative counts per 64 KiB page, read in 2 MiB batches with one-byte lookahead. Memory and at most one-page sources count synchronously. `set_line_indexing` controls automatic background counts. A read-only index can stop when its snapshot disappears. The indexed prefix grows in order. | source.rs:18-38,105-141,191-205,240-298,661-794 |
| Position lookup | `line_of` clamps to the indexed prefix and returns zero if lookup fails. `line_start` falls back to the indexed boundary. A fixed-width estimate needs at least 256 evenly spaced LF terminators in the first MiB and checks bytes around the destination. | lib.rs:477-547, source.rs:889-947 |
| Worker scheduling | Default worker count is three quarters of available logical CPUs clamped to 1 through 12. A scoped ordered queue admits three items per worker ahead of the consumer. Forward scans of a single eligible disk source from 128 MiB can prefetch the first 256 KiB at MiB boundaries up to 32 MiB ahead, using 160 slots. A background pass touches those boundaries after the scan. | parallel.rs:14-76,110-223, lib.rs:425-438, lead.rs:35-106,124-241 |

### Persistent counts

`set_index_cache` selects an optional directory. Production entries start at 1 GiB. A name uses the first 16 bytes of the SHA-256 path digest as hexadecimal plus `.lwlines`. The `LWLINES1` header contains page size, logical length, origin, physical size, file ID, volume and modification time. Each page contributes one little-endian u32 break count. A SHA-256 digest covers the header and counts. Timestamp-based pruning keeps 64 entries. See line_cache.rs:16-32,121-258.

Loading checks metadata and 16 distributed page counts. A same-size rewrite preserving modification time can leave stale counts outside the samples. The entry checksum covers the index itself. Apparent growth uses fresh bytes and a provisional directory with a rotating strip of extra checks and the old final page recounted. `needs_recount` becomes true on a detected stale page or after ten seconds. Editing can force a full recount during copying. See line_cache.rs:34-119,146-193,330-429 and source.rs:569-602,897-907.

### Failure limits

- The index start flag precedes thread creation. If thread creation fails, another start on the same deferred source can return without starting a worker. See source.rs:689-697.
- A worker panic wakes the ordered queue. A panic in the consuming callback can bypass the stop and notification path, leaving workers waiting for space. See parallel.rs:122-134,159-175,195-222.
- If Windows certification and private copying both fail after a direct patch, the fallback retains the file and forgets the section object. An existing section has its own handle, so releasing the retained file alone does not release that section. See source_delta.rs:297-316 and write_lease.rs:87-99.

## Search and replacement

`SearchOptions` defaults to a forward, case-insensitive, wrapping literal search. Whole-word mode wraps the expression in word boundaries. Query length is limited to 1 MiB. The whole-buffer regex size limit and cursor NFA limit are both 16 MiB. `find_in` clamps the starting point to the supplied scope and performs a second pass if wrapping is enabled. See search.rs:17-59,382-450,1201-1241 and search_cursor.rs:12-25.

| Decision | Execution | Source |
|---|---|---|
| Exact literal without word boundaries | Byte substring search. Reverse uses the latest candidate. Case-insensitive plain ASCII can instead anchor on a run of two or more nonletters, with a general regex fallback for ambiguous Unicode folds. | search.rs:101-178,397-450,747-816 |
| Full-scope regex on at most 24 MiB | Read the logical document into one buffer. | search.rs:23,417-433,482-491 |
| Larger or scoped regex | Compile a cursor. A forward pattern unable to match LF can split at line boundaries if the scope ends at EOF or after LF. A final line extending beyond the 4 MiB lookahead switches the piece to the cursor. | search.rs:60-100,417-430,652-710 |
| Cursor | Load 256 KiB pages plus up to three UTF-8 continuation bytes. Page switches propagate read failures and cancellation through a typed unwind. Reverse matching retains the last result. | search_cursor.rs:26-170 |
| Chunked scan | For at least 16 chunks and two workers, scan four 1 MiB chunks directly, then replay worker results in order. A first hit inside a preceding match triggers a rescan from that match's end. | search.rs:492-606 |
| Line results | `find_lines_in` forces forward order. `LineEnds::Editor` counts CR, LF and CRLF. `LineFeed` counts LF and retains CR in text. The first hit on each line yields a zero-based number, start, match, excerpt origin and cut flag. The visitor returns true to stop. | search.rs:179-281,988-1119 |
| Replace one | Regex expansion revalidates the hit and caps the resulting contiguous buffer at 64 MiB. Plain replacement returns the supplied bytes. | search.rs:901-951 |
| Replace all | Literals and nonempty line-local regexes with capture-free replacement use splicing. Other regexes expand templates into a sparse edit list until the next edit would exceed 1,024 matches or 2 MiB of replacement bytes. Overflow switches to a complete temporary source. The original revision and cancellation flag are checked before publication. | search.rs:1269-1316, replace_stream.rs:18-122,168-248 |

`SelectionBuilder` accepts ordered, nonoverlapping ranges and ignores consecutive duplicates. Beyond 4,096 ranges the backing store uses temporary 16-byte records of little-endian start and end offsets. `SelectionSet::visit` reads 64 KiB blocks and stops on false, the opposite of the search visitor. `edit_carets` computes all edits against a single snapshot and commits once. See selection_set.rs:12-138 and search.rs:1318-1377.

### Search limits

- A nonempty `SelectionSet::split_lines` span must end at or before the document length. A read past EOF yields zero bytes and the current loop has no progress check. Cancellation can interrupt it. See selection_set.rs:157-181 and lib.rs:572-578.
- `find_all_bounded` uses an ascending range filter even with backwards enabled. The reverse path can return just the last match. See search.rs:772-815,961-986 and search_cursor.rs:144-159.
- For regexes using the sequential line collector, the excerpt width bounds output only. A first match near EOF can require buffering the entire preceding gap. See search.rs:308-329,355-362,1046-1061.

## File publication

A stamp contains size, last modification time in nanoseconds, file ID and volume. A conflict is reported as `AlreadyExists`. A stamp comparison alone cannot distinguish changes that preserve size and time. `verify_disk_revision` uses a held unchanged source on Windows, compares the disk digest when available or re-encodes the saved root for byte comparison. The Windows guard shares read and delete access and excludes writes. The other platforms use an ordinary read handle. See lib.rs:81-139 and revision.rs:12-85,437-461.

1. `save_internal` canonicalizes the destination, validates an explicit `OverwriteTarget` against its earlier inspection, checks original sources and guards an existing Save As target. A retimed same-file save requires a protected original and unchanged identity and length; `save_internal` refuses a retimed file whenever `self.unprotected` is non-empty because attribute writes can alter mtime without changing text, so an unprotected live source cannot authenticate itself (`lib.rs:782-792`). See lib.rs:176-197,765-804,866-879,956-967.
2. An unchanged Windows destination first permits restoration of a matching disk checkpoint. The original root, codec, BOM, stamp and single-link backup must match. A checked handle rename republishes it. Unsupported operations can fall through to ordinary publication. See lib.rs:805-808 and checkpoint.rs:56-93,257-300.
3. The next Windows option is a bounded physical edit. Eligibility requires the same path, more than 24 MiB, a native unchanged codec and BOM, no accepted appends or previous checkpoint, a matching saved length and one source identity. A length change includes the shifted suffix in the patch. The configured journal selects direct rewriting. Without one, the transaction route is attempted. A declined optimization falls through to staging. See delta_save.rs:47-123.
4. The general path creates a temporary file beside the target, encodes, flushes and syncs it, then checks sources, saved revision and destination again. A vacant name uses no-clobber publication. Existing names use Windows replacement or ordinary persistence on other systems. A retained Windows backup can become an undo checkpoint. Failed restoration never overwrites an occupied name and can leave a reported backup path. See lib.rs:809-852 and checkpoint.rs:34-54,165-255.

Native output from 64 MiB uses four readers and ordered 1 MiB chunks. Staging uses 4 MiB aligned blocks, three hashing threads and one writer that reorders blocks and combines their BLAKE3 results. A known output size of at least 64 MiB permits unbuffered Windows writes, with cached fallback on initial refusal and final truncation to the actual length. Channel depth is two. The writer's separate map of out-of-order blocks has no explicit size bound. See codec.rs:7-13,408-414, parallel.rs:79-108 and revision.rs:87-100,140-244,246-357.

### Windows protection and crash recovery

The first edit protects original external extents. Eligible Windows sources from 1 MiB can hold a read and handle caching oplock on a deny-write handle (`FILE_SHARE_READ | FILE_SHARE_DELETE`). `write_lease.rs` cannot rely on a read-cache oplock alone because an oplock only notifies after external writes may already have modified bytes; deny-write sharing blocks external writers up front while the oplock lets a competing open trigger a private snapshot. When a pre-existing writer already holds the file, Linework falls back to a synchronous copy under `LockFileEx` byte-range locks plus an unmapped `CreateFileMappingW` `Uncut` section because byte-range locks alone cannot prevent another handle from truncating the file (write_lease.rs:1-45,87-99). If disk space prevents the copy the worker can keep denying writes until cancellation. Editable preparation can instead arrange background release after copying. Provisional line counts are rebuilt during the copy. See lib.rs:592-643, source.rs:414-604 and write_lease.rs:1-99,148-284.

The patch bound is 1 MiB per side, on the main stream, with equal lengths or full old and new tails. An original view overlays saved bytes while the physical file changes. Journaled `LWSAVE01` in-place rewriting is preferred over NTFS TxF for small deltas because committing a TxF transaction causes Windows to discard the file's pages from the OS file cache, hurting subsequent reads on multi-gigabyte files (delta_save.rs:52-54, inplace.rs:1-4). When no journal folder is configured, Transactional NTFS uses a separate snapshot transaction and checks the continuously held reader's versions or compares bytes. If `CommitTransaction` returns an error (transactional.rs:50-76), Linework calls `GetTransactionInformation` to test `TransactionOutcomeCommitted`: if committed it succeeds, otherwise it returns `Err` without retrying as a conventional save, while dropping an uncommitted `Transaction` handle calls `RollbackTransaction`. See transactional.rs:18-170,176-227 and source_delta.rs:20-187.

Journaled rewriting requires local NTFS and a single link. The writer checks the saved range, records and syncs the journal, writes and syncs the file, checks identity and size, then retires records. Write failure triggers immediate restoration when possible. Subsequent startup can retry from a retained record. A failure to record before mutation declines this path. See inplace.rs:18-125 and source_delta.rs:190-341.

| Record | Layout and lifecycle | Source |
|---|---|---|
| `.save` | `LWSAVE01`, little-endian volume, file ID, old size, old timestamp, offset, new size, three lengths, UTF-16 target path, before and after bytes, SHA-256 checksum. An exclusive record handle identifies a live save. | save_journal.rs:23-151 |
| Replay | `set_save_journal(Some(folder))` triggers replay. Missing targets, different identities, complete operations and unrelated changes leave the target alone. Inaccessible files can be retried. A plausible torn change is restored with the old length and timestamp. | save_journal.rs:30-38,154-254 |
| Limitation | A later external edit to the same file can resemble a torn change if each replacement byte is either the corresponding old or new byte. A later successful internal rewrite retires earlier records for that identity. | save_journal.rs:160-174,217-243, inplace.rs:238-254 |

### Draft files

The recovery path is separate from the write journal. A draft stores logical text and metadata. It does not serialize the entire undo stack. Names, original content, inserted data and journal bytes can all be present on disk. The formats below contain no encryption layer. See recovery.rs:339-355,574-660,803-865 and save_journal.rs:64-85.

| Structure | Fields and checks | Source |
|---|---|---|
| Header | Four-byte magic, little-endian u64 JSON length, JSON header up to 1 MiB on read. Includes optional base, saved patch or independent saved digest, path, stamp, saved and current encoding, preferred newline, BOM flag and logical length. | recovery.rs:339-360,597-628,869-891 |
| Version | Writer uses `LWR4` for multi-span saved patches, `LWR3` for other saved patches, non-Deflate bases or detached archives and `LWR2` otherwise. Named legacy `LWR1` requires the explicit legacy path. | recovery.rs:597-611,720-742,869-891 |
| Body | Tag 1 copies a base offset and length. Tag 2 carries length and literal bytes. Integers use little-endian u64. Tag 0 ends the stream. Total length, range and EOF checks apply. Literal records above 65,536 bytes remain file-backed. No end-to-end checksum covers the complete sequence of draft edits. | recovery.rs:624-659,803-865 |
| Base | `base-*.lwbase` in the draft directory. Below 1 MiB the base uses Deflate. For larger saved roots a supported Windows volume may clone extents into sparse storage with 64 KiB alignment and a copied tail. The implementation checks the result against the saved text. Other large bases use packed blocks. | recovery.rs:283-336,373-431, recovery_clone.rs:20-143 |
| Packed base | `LWB3`, u64 logical size, then u64 offset and u32 stored length per MiB, little endian. Equal blocks share payloads. Raw storage applies when Deflate does not save space. The decoder checks record bounds and compressed consumption. | recovery_blocks.rs:14-92,100-176 |
| Saved revision | A bounded patch over an existing archive can represent a different saved revision. Limits include 64 KiB of insertions and 1,024 spans. New hashes use BLAKE3. Absent hash kind defaults to SHA-256. For disjoint named drafts above 24 MiB, the archive can represent the draft with a separate saved-text digest. | recovery.rs:15-140,432-470,518-572, hash.rs:92-125 |

Recovery first attempts to attach the original by saved encoding, stamp and logical digest. If unavailable or different, a verified archive can restore the draft without retaining the original path. An independent saved digest still requires the archived draft. Detached sessions can reuse a verified archive by hard link after an identity check. Legacy salvage marks unavailable ranges explicitly and returns an unnamed document. See recovery.rs:472-491,548-555,664-802.

## Dependencies and verification

Version ranges represent manifest requirements. See `../Cargo.toml:9-24`.

| Dependencies | Role | Implementation |
|---|---|---|
| encoding_rs 0.8, chardetng 0.1.17 | Encoding conversion and legacy guesses | codec.rs:192-206,324-510 |
| memchr 2.7, regex 1.11, regex-syntax 0.8, regex-cursor 0.1.5 with perf-inline | Substrings, byte regex, pattern analysis, cursor and expansion | search.rs:1-9,65-113,397-450, search_cursor.rs:1-25, replace_stream.rs:31-67 |
| tempfile 3.20 | Staging, mapping and spill files | lib.rs:809-844, source.rs:299-309, spill.rs:61-82 |
| serde 1 with derive, serde_json 1, flate2 1 | Recovery metadata and compression | recovery.rs:1-59,373-421,612-628, recovery_blocks.rs:58-78 |
| sha2 0.10, blake3 1.8 | Cache, journal, historical and current revision digests | hash.rs:1-62,92-125, line_cache.rs:155-159, save_journal.rs:64-91 |
| windows-sys 0.59 on Windows | File IDs, code pages, locks, transactions, block cloning and publication | lib.rs:106-120, codec.rs:163-186, write_lease.rs:18-32, transactional.rs:18-67, recovery_clone.rs:11-35, checkpoint.rs:34-93 |

### Regression coverage

| Area | Existing checks |
|---|---|
| Edits and offsets | `../tests/engine.rs:8-71,513-545` compares randomized edits with a line oracle and checks line estimates. `../tests/extension_edits.rs:8-81` checks scalar boundaries, mapped ranges and edit coordinates. `../tests/global_offsets.rs:4-65` checks fold projections and spilled multi-caret undo. `../tests/file_replace.rs:4-18` checks a file-backed replacement. |
| Input and encoding | `../tests/raw_ranges.rs:4-27` checks short reads, overflow and Windows hard links. `../tests/encodings.rs:9-114` covers legacy guesses, hex and binary detection. `../tests/disk_state.rs:5-79` covers replacement and encoding transitions. CP437 cases require Windows tables even in tests without a platform guard. |
| Search | `../tests/parallel_search.rs:63-126,189-313` compares literal matches and edits to a memory reference. `search.rs:1384-1596` covers line numbering, anchors, long lines and captures. `../tests/engine.rs:245-357,376-456` covers scoped and large captures. |
| Save and recovery | `../tests/conflict_copy.rs:30-213,231-470` covers concurrent writers, timestamps, private storage failure and Save As. `inplace.rs:160-255` and `transactional.rs:258-335` exercise interrupted writes on supported Windows volumes. `../tests/recovery_space.rs:54-310` covers archive reuse, corruption and older formats. The 8 GiB small-volume, ReFS and NTFS scenarios are ignored by default and require separate fixtures at lines 312-632. |
| Examples | `../examples/dense_replace.rs:29-76` compares hashes after regex replacement, undo and redo. `../examples/large_file.rs:16-98` measures opening through publication and compares the saved result to a source-derived digest. |

Coverage describes assertions in source. Current execution results and installed behavior remain unverified.
