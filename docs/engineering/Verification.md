# Linework 1.17.0 build, verification and distribution

[Engineering guide](index.md) · [Architecture diagrams](Architecture.drawio) · [Overview](Overview.md)

The Windows desktop editor and command-line program build from separate manifests. The MSI builder consumes a staged release tree. A successful editor build alone does not produce the installer. The root package version is 1.17.0 in `Cargo.toml:1-6` and `Cargo.lock:479-480`. The CLI build script reads that version into `LINEWORK_VERSION` even though its own crate version is 0.1.0 (`crates/cli/Cargo.toml:1-12`, `crates/cli/build.rs:1-23`).

## Build environment

| Component | Requirement and use | Source |
|---|---|---|
| Desktop | Windows 10 or 11 x64, MSVC C++ Build Tools, Windows SDK, WebView2 runtime for previews | CONTRIBUTING.md:3-16, Cargo.toml:17-28 |
| Rust | The contributor guide specifies 1.94 or later with `x86_64-pc-windows-msvc`. The helper invokes the 1.94 toolchain explicitly and requires locally cached dependencies. The target configuration enables the static C runtime. | CONTRIBUTING.md:9-12, tools/build.ps1:13-21, .cargo/config.toml:1-2 |
| Resources | `winresource` compiles the icon and application manifest on Windows. The manifest requests the caller's privilege level and common controls 6. Its assembly identity version is 1.3.1.0, separate from the Cargo package version. | build.rs:1-12, assets/linework.manifest:1-16 |
| Scripted checks | Python 3.11 or later, pywin32, Pillow, psutil and websockets. Packaging uses Python's TOML reader. The packaged Python runtime has its own required files. | CONTRIBUTING.md:13-16, installer/build.py:1-12,59-70 |
| MSI | WiX Toolset 5 on PATH and the WiX UI extension. The contributor guide names extension 5.0.2. The builder checks the major version of the CLI and accepts an extension name or DLL path. | CONTRIBUTING.md:15-16, installer/build.py:114-140 |

### Build targets

Commands below use the repository root as the working directory. `CARGO_TARGET_DIR` selects a shared destination when set. The PowerShell helper sets it to the repository's `target` directory when absent. The helper sets its own working directory and exports environment variables in the invoking session. See `tools/build.ps1:11-34` and `CONTRIBUTING.md:18-33,73-81`.

| Purpose | PowerShell command | Output |
|---|---|---|
| Desktop type check | `./tools/build.ps1 -Check` | Locked, offline check of the `linework` binary |
| Desktop release build | `./tools/build.ps1 -NoRun` | Release `linework.exe` and SHA-256 output |
| CLI release build | `cargo build --release --locked --manifest-path crates/cli/Cargo.toml` | Release `lw.exe` in the CLI target directory or the configured shared target |
| CLI reference | `lw.exe help --markdown` using the new release binary | Markdown source for `docs/lw.md` |

Both release profiles specify thin LTO and stripped symbols (`Cargo.toml:29-31`, `crates/cli/Cargo.toml:26-28`). Running the build helper without either check or build-only mode launches the editor. It reuses `.scratch/profile` and overwrites a scratch copy of `docs/try-the-effects.md` unless `-Open` names a file directly. There is no per-run profile reset in the helper (`tools/build.ps1:25-34`).

Native editor loading checks `runtime` beside the executable, the executable directory itself and then `LINEWORK_RUNTIME`. Both Scintilla and Lexilla must be present in the selected directory. `LINEWORK_PROFILE` overrides the normal profile under local application data. Without that variable or local application data the profile falls back to a Linework directory in temporary storage. See `crates/editor/src/lib.rs:83-93` and `src/state.rs:269-288`.

## Verification scope

The root application depends on storage, editor, project and search. The separate CLI uses storage, search and project. These paths account for five crate manifests in addition to the application. The contributor guide's three-crate list and sample commands omit separate search and CLI checks (`CONTRIBUTING.md:35-60`, `Cargo.toml:8-12`, `crates/cli/Cargo.toml:8-17`, `crates/project/Cargo.toml:7-9`).

| Target | Cargo test selection |
|---|---|
| Application | `cargo test --locked` |
| Storage | `cargo test --locked --manifest-path crates/storage/Cargo.toml` |
| Editor | `cargo test --locked --manifest-path crates/editor/Cargo.toml` |
| Project | `cargo test --locked --manifest-path crates/project/Cargo.toml` |
| Search | `cargo test --locked --manifest-path crates/search/Cargo.toml` |
| CLI | `cargo test --locked --manifest-path crates/cli/Cargo.toml` |

Each command identifies one test target. A test name filter narrows the selection. Desktop creation requires a compatible Windows session. The editor native workflow creates its own desktop and sets a runtime path if absent (`crates/editor/tests/native_workflows.rs:74-82`). [Storage regression coverage](Storage.md#regression-coverage) identifies separate low-space, ReFS and NTFS fixtures. The commands and acceptance criteria describe the source. No current build, test execution, installer run or release artifact has been verified here.

### Packaged editor acceptance

The shared helper `tests/acceptance/linework_desktop_check.py:47-163` creates a private desktop, attaches the calling thread, provides a test profile, starts the packaged editor on that desktop and identifies its windows by process and class. It sends messages to the fixture controls, closes the fixture process by its handle and returns the thread to its original desktop. It is a helper module. The executable scenarios below run on a worker thread.

All locations in the next table are relative to `tests/acceptance/`. The extension checks depend on the native status text and title assembled in `src/lifecycle.rs:674-776`. Their package inputs must be supplied separately.

| Scenario | Arguments and inputs | Acceptance evidence |
|---|---|---|
| `immediate_undo.py:17-91` | Positional executable and JSON receipt paths. Ordinary and paged fixtures with remapped function keys. | Save immediately followed by Undo changes the editor while the first disk save retains the edit. Subsequent saves, redo and queued resave across a new tab compare full SHA-256 values. The receipt also identifies the executable by digest. |
| `recovery_long_path.py:18-123` | Positional executable and receipt paths, optional `--scratch`. Profile exceeds 280 UTF-16 units and includes spaces and Unicode. | Two distinct recovery references appear in `recovery.json`. Forced fixture termination and a new session restore the second edit while the source hash stays unchanged. `--expect-path-error` is a negative control that expects checkpoint failure. Its successful exit does not indicate restoration. |
| `linework12_extension_acceptance.py:29-169,295-503,506-684` | `--exe`, `--scratch`, `--output`, plus packages selected by `--commands`. Defaults cover `--mime`, `--converter` and `--stringencode`. The default prefix is 4,098 MiB. The free-space check covers three full file versions plus 300 MiB. | A fully written UTF-8 fixture contains a selection extending past the visible page. Palette commands perform Base64 or hexadecimal transformations. Full saved and single-undo hashes, suffix bytes, package identity and process metrics go into the JSON result. The Python case checks the bundled helper path. |
| `sublime_multi_selection.py:9-132,135-201,259-397` | `--exe`, `--scratch`, `--stringencode` and `--caseconversion` ZIP inputs. Default size is 3 GiB plus 1 MiB. `--small` selects 31 MiB. | Three separated ranges cover a viewport boundary and a distant edit. Checks include scalar positions, exception rollback, excessive regions, whole-buffer refusal, concurrent edits, two package transformations and single-undo hashes. Results print to standard output. |

The extension acceptance monitor samples the editor and descendants by process ID, recording sampled peaks and largest sample gap. For fixtures larger than 4 GiB it also fails when summed process lifetime peak commit reaches fixture size. Those peaks can occur at different times. The multi-selection sampler instead labels all immediate children as Python and ignores process sampling errors. Its output cannot establish a process-tree peak. See `linework12_extension_acceptance.py:172-273,598-621` and `sublime_multi_selection.py:180-204,367-377` in the acceptance directory.

### Editor and preview effects

`python tools/qa/polish_check.py [editor-executable]` targets an ordinary visible Windows desktop. The default executable is `target/release/linework.exe`. The script clears the fixed `.scratch/qa` directory before use. It attaches the input queues, sets focus and keyboard state, and exercises paste through the system clipboard. Its clipboard restoration covers Unicode text only. Additional clipboard formats can be lost. See `tools/qa/polish_check.py:23-29,131-161,234-254,518-548,602-618,645-667,768-771`.

Source checks cover Markdown editing, undo, completion, selection contrast, paired delimiters, paragraph focus and caret movement. Preview checks cover edits, selections, deletion, paste, tasks, navigation, link previews and scrolling. Additional passes check reduced motion and typing in a paged document. The script saves selected PNG captures and reports failed checks through its exit status. The preview connection takes the first page from the local WebView2 debugging endpoint on port 9333 without checking ownership by the fixture process. A concurrent endpoint can invalidate the result. See `tools/qa/polish_check.py:181-231,257-321,324-509,552-599,616-641,669-792`.

## Release assembly

The staged tree contains `Linework.exe`, `lw.exe`, `USER-GUIDE.md`, `NOTEPAD-PLUGINS.md`, `LICENSE` and the `runtime/` subtree. The payload selector excludes `__pycache__` and `.pyc` files. Required runtime entries include `Scintilla.dll`, `Lexilla.dll`, `python/python.exe`, `python/python314.zip` and `sublime/host.py`. Bundled license notices accompany the runtime. See `installer/build.py:18-20,59-70`, `CONTRIBUTING.md:73-85` and `README.md:111-128`.

| Stage | Interface and result | Source |
|---|---|---|
| Component generation | Path-based identifiers and UUIDs produce file and registration components. Extensions combine editor language metadata and an extra list. `SHELL_ACTION_TYPES` (`bat`, `cmd`, `reg`, `sln`, `slnx`, `vbs`, `vhd`) are excluded from double-click file associations because double-clicking them runs scripts, imports registry keys, opens Visual Studio solutions, or mounts disks, so Linework leaves double-click untouched and exposes Explorer's "Edit with Linework" (`installer/build.py:34-36`). | installer/build.py:21-56,73-111 |
| Package | `python installer/build.py --app <release-tree> --output <msi>` invokes WiX 5 with the UI extension, x64, en-US, a version-derived product code, `Linework.wxs` and the generated component fragment. A compiled package is copied to a temporary sibling and replaces the requested output. | installer/build.py:114-149 |
| Payload check | `python tools/qa/verify_msi.py <release-tree> <msi>` requests administrative extraction with `msiexec.exe /a` to a temporary directory. It requires one editor executable and compares SHA-256 for each selected relative path. | tools/qa/verify_msi.py:14-38 |
| Verification boundary | The comparison iterates expected files only. Unexpected extra files other than another editor executable can go undetected. This check does not exercise installation, upgrades, shell behavior or removal. | tools/qa/verify_msi.py:24-34 |

### Per-user Windows integration

The WiX definition sets a per-user scope, embedded cabinet, major upgrade handling and a downgrade error. The default location is `%LOCALAPPDATA%/Programs/Linework`. The installation directory is appended to the user's PATH. Start menu entries point to the editor and Windows Default Apps. See `installer/Linework.wxs:4-46`.

The shell component registers the application and document class under HKCU and adds the Explorer edit action. Open commands use `--reuse-window --` followed by the quoted file path. File-type components register capabilities, Open With and supported types. The optional finish action opens Windows Default Apps for a new installation. It does not assign default applications directly. See `installer/Linework.wxs:48-97` and `installer/build.py:100-109`.

The root README at source revision b02c6645 also describes a portable ZIP and standalone CLI. The reviewed installer scripts generate and inspect the MSI. They do not demonstrate ZIP assembly, signing or publication. See `README.md:111-115`, `installer/build.py:114-153` and `tools/qa/verify_msi.py:24-38`.
