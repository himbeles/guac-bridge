# Connections

```mermaid
flowchart TD
    SSH["SSH client"] --> Local["Rust client: local TCP listener"]
    HTTP["HTTP, Remote Desktop or other TCP client"] --> Local
    Local --> Guac["Guacamole or FortiGate gateway terminal"]
    Guac --> Agent["Bundled Rust helper in terminal"]
    Agent --> Service["Remote loopback service: TCP, SSH or RDP"]
```

Each bridge process has its own gateway terminal. Within that connection, independent local TCP connections use numbered channels. TCP forwarding carries HTTP bytes without parsing, re-encoding, decompression or buffering a complete response. Authentication headers, binary bodies, keep-alive and server-sent events pass through unchanged.

**Loopback** is a computer’s internal network interface. `127.0.0.1` and `::1` refer to the machine on which a process runs. The client listener defaults to 127.0.0.1. Use `--host` to select another local IPv4 or IPv6 address. The helper connects to the service on the remote machine’s loopback interface. No additional externally accessible server port is needed. The client-to-Guacamole leg uses HTTPS/WSS when the supplied URL is HTTPS; a plain HTTP URL uses HTTP/WS.

## Helper deployment

```mermaid
flowchart TD
    Connect["Authenticated terminal"] --> Check["Check Linux x86-64 and helper checksum"]
    Check -->|"Cached"| Launch["Execute cached helper"]
    Check -->|"Missing or changed"| Upload["Upload bundled bytes; verify SHA-256"]
    Upload --> Install["Set private permissions; atomic rename"]
    Install --> Launch
    Launch --> Forward["Forward TCP streams"]
```

The cache is `$XDG_CACHE_HOME/guac-bridge/helpers`, or `~/.cache/guac-bridge/helpers`. Executables are named by SHA-256, allowing client versions to coexist. The client selects the remote architecture independently of its own platform. Linux and Windows x86-64 SSH servers are supported; Windows deployment is described below. The cache must permit execution. Shell tools required are `uname`, `stty`, `head`, `base64`, `sha256sum`, `cut`, `mktemp`, `chmod`, `mv`, `mkdir` and `rm`.

On Linux, the bootstrap uploads Base64 in 24,576-character blocks (18,432 decoded bytes). It splits each block into Guacamole input blobs of at most 1,024 bytes, then waits for a nonce-scoped `CHUNK:<index>` response from the remote shell **after `head` has consumed and Base64-decoded the entire block**. Guacamole input ACKs alone do not establish that the PTY and shell actually received the bytes. A missing block acknowledgment fails with its index and the attempted byte count instead of incorrectly reporting 100% completion. Windows uses the PowerShell upload bootstrap with final checksum verification.

This block acknowledgment applies **only to first-time Linux helper deployment**. Active data frames continue carrying raw bytes with ESC/GS escaping and Guacamole’s required outer blob encoding; the TCP forwarding, multiplexing, flow-control, wire protocol, and agent implementation are unchanged. The helper is executed in place of the terminal shell. Closing the Guacamole session ends it; no service, cron job, shell profile change, PATH edit or server package manager is involved.

## Authentication and lifetime

Guacamole login and the forwarded SSH/API authentication are separate. Saved Guacamole passwords use Windows Credential Manager, macOS Keychain or Linux Secret Service. Passwords are never stored in bridge state files. Managed startup passes the password to the child through an anonymous pipe.

`tcp`, `ssh` and `rdp` start or reuse a managed background client by default. Startup reports progress in the calling console and waits until the listener and helper are ready. Windows opens no extra console. Background clients keep running after SSH exits. Use `--foreground` for an attached bridge that stops with Ctrl+C.

Reuse requires matching destinations and transport settings, including `--max-connections` and `--connect-timeout`. Explicit defaults match omitted options. You can still list, inspect and stop bridges started by older clients. If their registration lacks these limits, stop and restart them once.

`guac-bridge stop --port PORT` authenticates over a separate loopback control socket, closes active connections and releases the local listening port. You can bind that port again immediately after a successful stop. `--status` queries the same control socket. A stale PID alone cannot authorize a stop.

A connection failure ends the client and its helper session. Cached executables remain for later connections. New client releases carry their own helper; the server does not need a runtime installation, package index, root privileges or internet access.

Run `guac-bridge list` to see registered bridges, usernames and the route from local URL through Guacamole to the remote server’s loopback service. Unresponsive registrations are retained and marked. URL credentials and authentication queries are omitted.

Bootstrap first acknowledges a short raw/no-echo terminal preparation step, then runs the longer script in a noninteractive shell. The CLI reports the bundled helper version alongside upload progress, checksum verification and helper startup. Bootstrap failures, including errors after the upload has begun, are reported immediately. Each wait for input acknowledgements or server readiness is bounded by `--connect-timeout`. The hook relays progress through the calling terminal even if OpenSSH redirects its standard streams. Execution failures include the helper path, exit status and system error. This does not disable shell history or audit logging or clear existing terminal scrollback.

## Windows servers

Add `--server-os windows` when the Guacamole connection opens a Windows SSH terminal. PowerShell 5.1+ uploads the bundled x86-64 executable to `%LOCALAPPDATA%\guac-bridge\helpers`, verifies its SHA-256 hash, and runs it for that session. Later connections reuse the verified file. No service or scheduled task is installed. The same helper forwards SSH, RDP or an HTTP(S) service; the target service must already be running.

Windows console processing changes arbitrary terminal bytes, so this carrier uses Base64 input and short OSC pipe envelopes for output. The shared framing and flow control remain the same, with more carrier overhead than Linux. The gateway must provide an SSH terminal to launch the helper; RDP service traffic then passes through the helper over TCP. Application control or cache execution restrictions produce an error and must be resolved through the server’s normal administration process.

## Port presets and local records

`tcp` is the general forwarding command. If only one of `--port` and
`--remote-port` is set, that value selects both endpoints. The `ssh` and `rdp` presets keep
independent local/remote defaults of 2222/22 and 33899/3389, respectively. All use the same wire framing and TCP engine.

Each background bridge has a local tracking record for its preset, listening
address and port. Multiple SSH bridges, for example, can run on ports 2222 and 2225, connect
to different destinations and be stopped independently with `guac-bridge stop --port PORT`. Use
`guac-bridge stop all` for every registered running bridge. Each opens its own
gateway/helper session. These records hold control metadata, not application
protocol state or forwarded passwords. Records from previous versions remain discoverable so
the manager and update controls can stop bridges created with retired presets.

## Client listener addresses

`--host IP` selects the local interface independently of `--port`. Use a specific
local address for one interface, `0.0.0.0` for all IPv4 interfaces, or an IPv6
address such as `::1`. Applications connect to a reachable address of the client
machine. Binding a LAN address makes the forwarded service reachable from that
network; its application authentication and TLS still pass through unchanged.

`--remote-host` selects the helper-side loopback service (`127.0.0.1`, `localhost`
or `::1`); `--remote-port` selects its port. `--server-host` remains the gateway's
SSH server. The old `--target-host` spelling is accepted for compatibility but
hidden from help.

```shell
guac-bridge tcp CONNECTION_URL --host 192.168.1.10 --port 15432 --remote-port 5432
guac-bridge tcp --status --host 192.168.1.10 --port 15432
guac-bridge stop --host 192.168.1.10 --port 15432
```

Registrations and startup locks distinguish address/port pairs. Separate addresses
can use the same port when the OS permits it; wildcard listeners may overlap
other addresses. Existing loopback registrations retain their filenames. Port-only
stop selects every registered bridge on that port; add `--host` to select one
address. Management and usage queries always use authenticated loopback sockets.


## Reverse forwarding

`tcp --reverse` listens on the helper machine and forwards each connection to a
service on this client. The client still opens the gateway session; no incoming
network connection to the client is required.

```shell
guac-bridge tcp CONNECTION_URL --reverse --port 8000 --remote-port 18000
guac-bridge tcp CONNECTION_URL --reverse --port 8000 --remote-port 18000 --status
guac-bridge stop --reverse --remote-port 18000
```

`--host` and `--port` always identify the client endpoint: in reverse mode that is
the service destination. `--remote-host` and `--remote-port` identify the remote
helper's listener. Both addresses default to `127.0.0.1`. A single supplied port
sets both ends. Reverse forwarding requires positive ports and is available on
`tcp`; presets retain their existing behavior.

The helper binds before startup succeeds. Use `--remote-host 0.0.0.0` to listen on
all remote IPv4 interfaces, or specify a remote IPv6 address. Firewall rules and
port permissions apply on the helper machine. A loopback listener is reachable
by other processes and helpers sharing that machine's network namespace; it is
not private to one gateway session or user. The forwarded service keeps its own
authentication and TLS.

Reverse registrations distinguish gateway/server, listening address, port and
direction. Status requires the original gateway URL and remote endpoint. Starting
the same configuration reuses its bridge; a different client destination requires
stopping the existing bridge first. `stop --reverse --remote-port PORT` stops all
reverse registrations with that remote port across gateways. Add
`--remote-host IP` to restrict the listening address. Normal `stop --port PORT`
selects forward bridges only; `stop all` includes both directions. The Windows
manager can stop an individual reverse registration.

Closing one TCP connection leaves the listener active. Stopping the bridge closes
the remote listener and its channels. Unexpected transport loss closes active
connections; a helper whose terminal remains open expires after 45 seconds
without client traffic, checked every 10 seconds. There is no automatic recovery
or replay of connections in this release. A local service connection refusal
closes just that channel; the listener can accept later connections.
