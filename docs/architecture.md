# Maintaining Guac Bridge

The workspace has three entry points.

- `guac-bridge`: the installed application. `guac_bridge::run(argv)` is its Rust entry point.
- `guac-bridge-ui` runs the desktop manager. `guac-bridge ui` starts or raises it.
- `cargo xtask`: repository builds, checks, packaging and release preparation.

The standalone `guac-bridge-agent` is an embedded server helper, built explicitly
with `--no-default-features --features agent`. It is not another public client CLI.
Python/uv only distribute and launch the native executables.

## Ownership

| Location | Responsibility |
| --- | --- |
| `src/cli.rs` | Parse application commands and own runtime/exit-code dispatch |
| `src/options.rs` | Bridge options, defaults and validation |
| `src/client.rs` | Session setup, task supervision, registration and shutdown |
| `src/client/bootstrap.rs` | Terminal preparation, cache replies and upload progress |
| `src/client/reader.rs` | Gateway output, helper frames and liveness checks |
| `src/client/input.rs` | Input batching, gateway flow control and reliable delivery |
| `src/client/forward.rs` | Listener lifetime, channel admission and bidirectional TCP forwarding |
| `src/client/guacamole.rs` | Guacamole destination, login and session refresh |
| `src/client/fortigate.rs` | FortiGate portal login, hterm sessions and bounded OSC decoding |
| `src/client/tls.rs` | Shared gateway HTTP/TLS trust configuration |
| `src/background.rs` | Authenticated registrations, inspection and stop controls |
| `src/background/startup.rs` | Child launch, password pipe and startup progress relay |
| `src/deploy.rs`, `windows_bootstrap.ps1` | Remote helper deployment and checksum verification |
| `src/lib.rs`, `reliable.rs`, `terminal_wire.rs` | Shared wire formats and reliable input/output |
| `src/tray.rs`, `src/tray/unix.rs` | Native Windows tray, Unix companion launch and single-instance messaging |
| `src/desktop.rs` | Bridge snapshots, authenticated stop targets and shared launch validation |
| `src/ui/` | GPUI manager, New bridge form, text fields, Linux tray and macOS menu bar |
| `xtask/src/build.rs` | Helper-first build order and test execution |
| `xtask/src/distribution.rs` | Portable archives, including wheel extraction |
| `xtask/src/installer.rs` | Installer input paths, licenses and Inno Setup |
| `xtask/src/release.rs` | Version validation, release notes and checksums |

## Behavior to preserve

A normal TCP, SSH or RDP command starts or reuses a background bridge and returns only
when its helper is ready. `--foreground` stays attached to the current terminal.
Forward listeners bind before remote login so a busy local port fails promptly.
With `tcp --reverse`, the helper binds its listener before Ready, and the client
connects to its local service only after the helper initiates a channel.

Managed startup uses the same resolved transport flags for the child and the
reuse key. Passwords travel through the child's stdin. Forwarding releases the
local listener before the registration disappears and helper shutdown begins.
Control sockets require their random token. Registrations are not PID-kill lists.
Update preparation blocks new forwarding startup and waits for authenticated
bridges, the manager and tray to exit.

The tray starts when the listener opens or a background bridge is reused.
Closing the manager keeps the tray and bridges alive. Polling, startup and
stop requests run off the rendering thread. Stop All freezes its targets before
confirmation, including running bridges hidden by a filter. Each stop uses the
confirmed instance’s authenticated control endpoint.

Client and embedded helper versions must match. Helper upload progress follows
remote acknowledgements and checksum verification. Guacamole input ACKs alone
are not proof of remote shell consumption.

Forwarding is byte-transparent, bounded and half-close aware. Keep HTTP streaming,
channel credits, reliable-input windows, PTY framing and session-refresh behavior
covered when touching the data path. See `transport.md` for the protocol.

## Working on a change

Run `cargo xtask check` on each supported platform. Run
`cargo xtask integration --prepared` on x86-64 Linux or Windows. The Python
supervisors simulate gateways and exercise real client and helper processes.
See [Testing](testing.md) for the desktop checks and local Guacamole lab.

Change `workspace.package.version` only when preparing an actual release. The
Python manifest declares a dynamic version, and the installer receives its version
from xtask. Build tools never publish by themselves.
