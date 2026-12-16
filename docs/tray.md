# Bridge manager

Run `guac-bridge ui` or `guac-bridge tray` to open the desktop manager. A
second launch raises the existing window. On Windows the installer also adds
**Guac Bridge Manager** to the Start menu.

## Tray and window

Starting a bridge from the CLI starts the tray automatically, including
`--foreground` sessions. Reusing an existing background bridge brings the
tray back if it was closed. This leaves the manager window closed until you
ask to see it. A bridge enters the list when its helper is ready.

- **Windows** uses the native notification icon. Click the frog to open the
  manager. The tray host launches the GPUI window in a separate process.
- **macOS** uses a status item in the menu bar.
- **Linux** uses a StatusNotifierItem over session D-Bus. On a desktop
  without an indicator host, open the window with `guac-bridge ui`.
  Headless sessions can run CLI bridges without starting the UI.

Keep `guac-bridge` and `guac-bridge-ui` together. The desktop packages include
both. On Linux and macOS the companion also owns the tray. Closing the window
keeps bridges and the tray running. **Exit tray (keep bridges running)** exits
the desktop interface. Use the CLI or start a bridge to bring the tray back.
Startup diagnostics on Unix are in `manager.log` in the per-user data directory.

## Start a bridge

Choose **New bridge**, then **TCP**, **SSH** or **RDP**. TCP supports both
directions. The listener stays on the left of the arrow and the destination
on the right. Select Guacamole or FortiGate, enter the gateway details and
check the server OS. For FortiGate, supply the server SSH details as well.
See [Connections](connections.md) for authentication and port defaults.

**Start bridge** launches a managed background bridge. Enter a password or
leave the field blank to use a saved password. **Copy command** copies the
corresponding CLI invocation with passwords omitted. The CLI can prompt for
the passwords when you run it.

## Monitor and stop

Filter the list by connection details and select a bridge to see its route,
uptime, connections, recent traffic and totals. The window follows the
system theme. The manager refreshes about every two seconds. Counts reflect
payload bytes at the client, excluding deployment, framing and retries.
Totals last until the bridge process exits. **Open log** is available for
managed bridges and for foreground bridges with a debug log. **Licenses**
opens the [project and third-party notices](licensing.md).

**Stop bridge** and **Stop All** ask for confirmation before disconnecting
active sessions. **Stop All** includes running bridges hidden by the filter
and both TCP directions. The manager skips unresponsive registrations and
keeps the original set of targets while the dialog is open. A replacement
bridge on a reused port has its own token. Cancel with Escape to leave the
bridges running.

## Updating

The Windows installer automatically stops registered bridges and the tray before
replacing files. It uses the new executable extracted into its temporary directory,
before replacing the running executable. Active SSH and Remote Desktop sessions and HTTP requests disconnect. If shutdown fails, the installer aborts
before replacing files. Unresponsive registrations are retained; no PID is killed.

For a uv tool installation, prepare for the external upgrade:

```powershell
guac-bridge prepare-update
uv tool upgrade guac-bridge
```

Run the upgrade only if preparation succeeds. For direct pip commands or manual
portable replacements, also run `guac-bridge prepare-update` first. Do not start
bridges between preparation and replacement. Active sessions disconnect; start
bridges again afterwards. The CLI has no self-update command.

## Tracking and control

The root CLI commands `guac-bridge stop --port PORT` and `guac-bridge stop all`
use the same authenticated bridge controls. Stopping bridges leaves the tray
available; `prepare-update` also exits the tray and manager.

Each bridge registers in the existing per-user application data directory, using
`tcp-PORT.json`, `ssh-PORT.json` or `rdp-PORT.json` for the default
127.0.0.1 listener. Other listening addresses add an address suffix (IPv6 colons
are replaced with underscores for Windows filenames). A registration contains a random instance ID,
PID, executable, version, sanitized gateway URL, username, target and an authenticated loopback control endpoint.
The authentication token stays out of the UI and status responses. Treat the
registration directory as private, as with the existing background controls.

The manager holds a per-user file lock. A second manual launch raises the existing
window; automatic launches reuse the existing tray host. On Windows, Explorer restarts are
handled by recreating the notification icon.

A worker polls the control sockets, keeping socket waits off the UI thread.
`inspect` returns usage; `status` and `stop` commands still return `OK`.
Unresponsive registrations are shown explicitly, retained,
and never used for PID-based termination. Normal bridge shutdown removes only its
own registration, verified using its token.
