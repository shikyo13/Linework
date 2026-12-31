# Linework 1.17.0 operations and maintenance

[Documentation index](index.md) · [Architecture](Architecture.md) · [Distribution](Verification.md)

## Configuration and permissions

The desktop requests the caller's privilege level. MSI integration writes per-user shell settings. The editor and CLI need read access to sources, write access to the profile and temporary storage, and suitable directory and file permissions for publication. An existing read-only file, an open handle, an incompatible volume or a lack of disk space can change the available save path. See `assets/linework.manifest:1-16`, `installer/Linework.wxs:4-97` and [file publication](Storage.md#file-publication).

| Setting or location | Effect |
|---|---|
| `LINEWORK_PROFILE` | Overrides local application data or the temporary fallback. Shared use by the desktop and CLI can affect recovery and caches. See `src/state.rs:269-315` and `crates/cli/src/main.rs:48-54,180-186`. |
| `LINEWORK_RUNTIME` | Fallback for a matched Scintilla and Lexilla pair after executable-relative locations. See `crates/editor/src/lib.rs:83-93`. |
| `settings.json`, `settings.bak` | Session, recent files, encoding, appearance, commands and editor preferences. Load tolerates recoverable fields. A lock serializes writers. See [settings](Desktop.md#settings-and-local-files). |
| Tool definitions | JSON with a `tools` array. Program and arguments are distinct. A filter consumes selection text and can return replacement text. See [external commands](Projects.md#external-commands). |
| `line-index`, `marks` | Derived line counts and named folder baselines respectively. A folder baseline records paths and metadata. It does not contain a restorable file version. See [persistent counts](Storage.md#persistent-counts) and [CLI state](CLI.md#editing-and-recovery). |

Native extensions execute in the editor process. Python packages run in the bundled interpreter with access to the account's files. The compatibility interfaces limit supported operations and payloads. They provide no isolation for untrusted packages. Workspace tools and preprocessors also start external programs. See [native extensions](Desktop.md#native-extensions), [package runtime](Editor.md#python-package-runtime), `crates/project/src/process.rs:129-159,222-239` and `crates/search/src/input.rs:144-157,231-242`.

The MCP server uses standard I/O. A client with write tools can modify files visible to the process. Invalid preview values and file output paths require particular care. Export opens the destination before searching and can truncate a source. Plans, change records, checkpoint data, diagnostic logs and captured output may include document content or paths. They require the same access restrictions as the original files. See [MCP protocol](CLI.md#mcp-protocol-and-execution) and [draft files](Storage.md#draft-files).

## Recovery

| Incident | Relevant state | Expected outcome and residual risk |
|---|---|---|
| Crash during editing | Session manifest, `.lwr` draft and associated `.lwbase` archives | A verified original or archive can recover the last checkpoint. Later typing may be absent. Detached recovery can lose the path. Missing legacy spans are marked. `src/checkpoint.rs:5-79,89-175` and `crates/storage/src/recovery.rs:664-865`. |
| Disk file changed while editing | Saved stamp and current document | Save As preserves both versions. Compare and reload require an existing target. Overwrite requires a writable target. `src/dialogs.rs:30-94`. |
| Interrupted in-place write | `save-records` and original file | Desktop startup, CLI replace and executing undo set the journal and trigger replay. Listing undo records alone bypasses it. See `src/app.rs:363`, `crates/cli/src/main.rs:140-160,284-296,418-420` and `crates/storage/src/save_journal.rs:30-38`. Replay checks identity and patch bytes. A busy target can defer replay. A later edit consisting of a mixture of the old and new bytes can resemble a torn write. `crates/storage/src/save_journal.rs:154-254`. |
| Partial replacement | `changes` and individual file results | `lw undo --list` identifies records. Undo checks each file separately. A refusal or missing marker requires comparison with the originals. `crates/project/src/change.rs:251-289,330-359`. |
| Interrupted structured edit | `transactions/<id>/plan.json` and progress markers | `lw edit --list` identifies pending plans. `lw edit --recover ID` targets interrupted apply or reversal. Conflicting third versions require separate reconciliation. `crates/cli/src/editfile.rs:266-344,349-412`. |
| Broken preview | Current source buffer and controller state | Repeated render failures trigger bounded controller restarts. The preview can remain unavailable with the source still editable. `src/preview_web.rs:977-1096`. |

The complete profile and any external bases referenced by unresolved documents belong together during recovery. Clearing everything except save records would remove pending structured edits. The CLI change log and storage save records have different retention requirements.

## Performance limits

Earlier opening times in the 1.7.0 launch comparison refer to a warm disk cache and a specific last-line criterion. They do not measure 1.17.0. Historical search-eligibility notes are incomplete. Boolean filters and a match limit can reach the document path for named files. Directory planning has separate requirements. Piece splitting uses a 16 MiB threshold with additional gates. The single-thread large-file route has its own 24 MiB threshold. See `crates/cli/src/search.rs:304-325,351-367,392-451,468-470,585-593,615-644` and `crates/search/src/pieces.rs:26-37`, `turns.rs:13`.

An eligible single disk source of at least 128 MiB can use the lead index. A native document above 24 MiB can qualify for bounded delta saving. The patch must be at most 1 MiB per side and cover equal lengths or complete tails, with additional Windows identity and volume checks. These are eligibility conditions. See `crates/storage/src/lib.rs:425-438`, `lead.rs:35-105,204-241`, `delta_save.rs:55-123` and `transactional.rs:158-170`.

## Licenses

The root `LICENSE` and the six package manifests identify the project's GPL-3.0-or-later terms. The release tree also contains the following notices, identified in the checkout under `runtime/licenses`. The Python notice lives at `runtime/python/LICENSE.txt`. The package inventory in [Verification](Verification.md#release-assembly) describes inclusion of the runtime directory. The inventory records filenames without making a license compatibility determination.

| Area | Notices |
|---|---|
| Native editing and syntax | `lexilla.txt`, `scintilla.txt`, `scite.txt`, `Oniguruma.txt`, `Sublime-syntax-definitions.txt` |
| Spelling | `SCOWL-en.txt`, `Spellbook-MPL-2.0.txt` |
| Comparison, preview, storage and other components | `comparison-dependencies.txt`, `preview-dependencies.txt`, `storage-digest-dependencies.txt`, `third-party.txt` |

## Contribution scope

An interface change affects the declaring manifest and its direct callers. A storage change can affect both binaries and the project crate. A CLI schema change also affects the server, generated reference and existing clients. The separate manifests and toolchains are listed in [build targets](Verification.md#build-targets). A regression case belongs at the boundary affected by the change, with an applicable [verification target](Verification.md#verification-scope). For file edits, acceptance includes source identity, unchanged bytes outside the range, final write status and recovery after failure. A packaged application check additionally requires the actual runtime and separate acceptance fixtures.
