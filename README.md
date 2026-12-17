# 🐸 Guac Bridge

Access remote TCP services through a Guacamole or FortiGate gateway using your local
applications, including SSH, web clients and Remote Desktop.

## Install

The [latest release](https://github.com/himbeles/guac-bridge/releases/latest) includes the CLI and the desktop manager.

- **Windows x86-64** — Run the installer or extract the portable ZIP.
- **macOS (Apple Silicon) and Linux x86-64** — Extract the full native archive and put its directory on your `PATH`.
- **Python** — Install [Guac Bridge from PyPI](https://pypi.org/project/guac-bridge/) with uv.

```shell
uv tool install guac-bridge
uv tool update-shell
```

Run `guac-bridge ui` to open the desktop manager or use the CLI directly.
Guac Bridge deploys the remote helper automatically. See [Connections](docs/connections.md)
for server requirements.

To try Guac Bridge without an existing gateway, start a
[local Guacamole test server](docs/testing.md#test-against-a-local-apache-guacamole-server)
with Apple Container on macOS or Docker on Linux.

## Usage

```shell
guac-bridge tcp CONNECTION_URL --port 5432
```

Connect your application to `127.0.0.1:5432` to reach port 5432 on the remote
server. Add `--remote-port` if the remote service uses a different port.
Use `--host YOUR_LOCAL_IP` to listen on a LAN interface.

For **Apache Guacamole** (the default), use the SSH terminal's full browser URL as
`CONNECTION_URL`. For **FortiGate**, use the SSL-VPN portal origin, select
`--gateway fortigate` and supply the server SSH settings. See
[Connections](docs/connections.md) and the [FortiGate setup guide](docs/fortinet-integration.md).

The bridge starts in the background and returns when ready. Connect your local
application to start using it.

To expose a service on this client through a remote listening port:

```shell
guac-bridge tcp CONNECTION_URL --reverse --port 8000 --remote-port 18000
```

Applications on the remote server can then connect to `127.0.0.1:18000`.
See [reverse forwarding](docs/connections.md#reverse-forwarding) for lifecycle and management.

### Port presets

Or use a preset with default ports:

| Preset | Local port | Remote port | Application connection |
| --- | ---: | ---: | --- |
| `ssh` | 2222 | 22 | `ssh -p 2222 USER@127.0.0.1` |
| `rdp` | 33899 | 3389 | `mstsc /v:127.0.0.1:33899` |

```shell
guac-bridge ssh CONNECTION_URL
guac-bridge rdp CONNECTION_URL
```

Override the local port with `--port` or the service port with `--remote-port`.
Multiple bridges can run on different local ports.

### Manage bridges

```shell
guac-bridge ui
guac-bridge list
guac-bridge stop --port 5432
guac-bridge stop all
```

`list` shows active bridges. Stop one by its local port, or stop them all.

With the desktop package on Windows, macOS or Linux, starting or reusing a
bridge also starts the tray. Open `guac-bridge ui` to see live traffic, start
a bridge, or select **Stop All**. Closing the window leaves bridges running.
See [Bridge manager](docs/tray.md).

## Update

The Windows installer stops bridges before updating. For a portable installation,
run `guac-bridge prepare-update` before replacing the extracted directory.
For a uv installation, use these commands to switch to the latest stable release,
even if you originally installed a specific version.

```shell
guac-bridge prepare-update
uv tool install --upgrade guac-bridge
```

Preparation closes active connections and the manager. Upgrade after it succeeds,
then restart your bridges.

## Reference

For all commands and arguments, run `guac-bridge --help` or
`guac-bridge COMMAND --help`.

| Guide | Contents |
| --- | --- |
| [Connections](docs/connections.md) | Server requirements, authentication and helper deployment |
| [SSH config integration](docs/ssh-config.md) | Start bridges automatically from SSH aliases |
| [Bridge manager](docs/tray.md) | Tray controls and desktop manager |
| [Architecture](docs/architecture.md) | Components and data flow |
| [Transport](docs/transport.md) | Framing and reliable delivery |
| [Transport debugging](docs/transport-debugging.md) | Logs and troubleshooting |
| [Benchmarking](docs/benchmarking.md) | Measuring throughput |

## Development

Run these commands from the repository root:

```shell
cargo xtask desktop
cargo xtask check
```

The application and helper live in [crates/guac-bridge](crates/guac-bridge).
See [Building](docs/building.md) and [Testing](docs/testing.md) for requirements
and validation workflows.

## License

© 2026 Luis Riegger. [MIT](https://github.com/himbeles/guac-bridge/blob/main/LICENSE). See [Licensing](https://github.com/himbeles/guac-bridge/blob/main/docs/licensing.md) for third-party notices and distribution details.
