# Build and package

Run from the repository root with Rust 1.95 or newer via rustup and native build tools:

```sh
cargo xtask build      # CLI only
cargo xtask desktop    # CLI and manager
cargo xtask check
cargo xtask portable
```

The commands are identical on Linux, macOS and Windows. `cargo xtask --help` is the task
reference. `Cargo.toml` holds the only application version; Python packages and
installer metadata derive theirs from it.

`build` rebuilds the static Linux helper, builds the Windows helper on Windows,
then embeds them in the native client. Its outputs are reported by Cargo.
Linux development can omit Windows server support. To include it, use a Windows
helper built from the same source revision:

```sh
cargo xtask build --windows-agent /path/to/guac-bridge-agent-windows-x86_64.exe
```

`desktop` follows the same helper steps and builds `guac-bridge` and
`guac-bridge-ui` in `target/release`. Launch `target/release/guac-bridge ui`.
The `desktop` feature uses Zed’s `gpui` and `gpui_platform`, plus
`unicode-segmentation` for text editing and `tray-icon` on Linux and macOS.
GPUI renders the bundled frog SVG. Windows retains the Win32 tray host.
CLI-only and helper builds omit the desktop dependencies.

CI prepares matching helpers once and runs subsequent tasks with `--prepared`.
This skips rebuilding helpers; it does not verify their provenance. Do not reuse
staged helpers after changing helper code or the application version.

## Requirements

- Linux x86-64: Rust/rustup, a C compiler and native build tools. The helper uses
  musl and Rust's bundled `rust-lld`. For `desktop`, `check` and desktop
  packages on Debian/Ubuntu install `pkg-config libfontconfig1-dev libfreetype-dev
  libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libwayland-dev`.
  The window needs a graphics driver and Wayland or X11. The tray uses D-Bus.
- macOS (Apple Silicon): Rust/rustup and Xcode Command Line Tools
  (`xcode-select --install`). Saved passwords use macOS Keychain.
- Windows x86-64: Rust MSVC, Visual Studio C++ Build Tools and a Windows SDK.
- Windows installer: Inno Setup 6, optionally selected with `ISCC`.
- Python/uv packages: Python and maturin (`python -m pip install "maturin>=1.16,<2"`, plus `patchelf` on Linux).
- End-to-end tests: Python and aiohttp (`python -m pip install aiohttp`).

Python is optional for native builds. PowerShell remains in Windows test fixtures
and the remote bootstrap; it does not orchestrate builds or packaging.

## Distribution tasks

```sh
cargo xtask portable                         # native ZIP or tar.gz in dist/
cargo xtask installer                        # Windows, CLI and GPUI manager
cargo xtask python                           # Python/uv wheel with both programs
cargo xtask python --sdist                   # Python source distribution
cargo xtask portable --wheel dist/FILE.whl    # extract native programs and libraries
cargo xtask verify-release --tag vVERSION
cargo xtask release-notes                    # checksums and notes; never publish
cargo xtask release-notes --complete         # require the full distribution set
```

The installer stages both executables and licenses and writes
`dist/installer-size.json`. Linux CI builds the wheel in manylinux 2.28 before
extracting the portable archive. It builds a checksum-pinned libxkbcommon
for current X11 Compose tables while keeping the glibc 2.28 target.
A local build may require a newer glibc.
Keep the extracted directory together so the executables can find each other
and their shared libraries.

To try a locally built wheel in an isolated tool environment, run
`uv tool install --from dist/FILE.whl guac-bridge`, then `guac-bridge ui`.
The release profile strips binaries and wheels use maximum deflate compression.
`python scripts/check_license_packages.py dist` checks the programs, notices
and a 100 MB per-file budget for Python distributions. Add `--staged-helpers`
when both matching helper assets are present. CI uses this check to verify
each wheel contains exactly one copy of each helper in its CLI and none in the UI.

Build and packaging tasks read executable paths from Cargo's compiler-artifact
messages. The integration supervisors expect
`target/release`, so use the default target directory and native host target when
running them. `PYTHON` selects their interpreter.

For native installation from this checkout:

```sh
cargo install --locked --path crates/guac-bridge --features desktop --bin guac-bridge --bin guac-bridge-ui
```

GitHub Actions builds and checks each platform on its own native runner. The
macOS Apple Silicon client targets macOS 11 or newer. Every client embeds the
same Linux and Windows helpers.

Push a matching release tag or a main commit beginning with `Release v` to
publish. Running the workflow manually checks the full set of artifacts and
generates checksums without publishing anything.

Beta and stable releases both include the Windows installer, its size report,
three portable archives, three Python wheels, a Python source distribution and
`SHA256SUMS` on GitHub. PyPI receives the same three wheels and source distribution.
Stable versions such as `6.0.0` use the same version on both services. GitHub
marks versions with a prerelease suffix as prereleases. PyPI uses the equivalent
PEP 440 version.

The [website](../site/README.md) is hand-edited HTML/CSS. Its Pages action refreshes
direct download links from the latest stable GitHub release.

See [Licensing](licensing.md) for notice regeneration and package checks.
