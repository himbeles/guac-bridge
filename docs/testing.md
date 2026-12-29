# Testing

```mermaid
flowchart TD
    Tests["Python test supervisor"] --> Client["Real Rust client process"]
    Client --> Gateway["Simulated Guacamole WebSocket gateway"]
    Gateway --> PTY["Bash PTY or Windows ConPTY"]
    PTY --> Helper["Uploaded native helper"]
    Helper --> Target["Local TCP or HTTP test service"]
```

```shell
cargo xtask check
python -m pip install aiohttp
cargo xtask integration --prepared
```

Install the [desktop build dependencies](building.md#requirements) before
running `check`. It runs formatting, Clippy and Rust tests for the client,
desktop manager, standalone helper and build tools. A helper test uses a real
reverse listener and a paused Tokio clock to verify that a heartbeat extends
its lifetime and silence releases the port.

Run `integration` on x86-64 Linux or Windows. The Linux fixtures execute the
bundled x86-64 Linux helper in a PTY. The desktop tests cover launch validation,
shell quoting, masked Unicode input and authenticated stops. A Linux integration test checks
tray startup on foreground and background launch and on reuse. For manual
verification, start two local test bridges, open `guac-bridge ui`, filter down
to one, and choose **Stop All**. Check the full count, cancel with Escape, and
verify both survive. Confirm the second time and check `guac-bridge list`.

Linux packaging CI also runs the desktop from the installed wheel. A private
D-Bus session stands in for the desktop panel and Xvfb hosts the actual GPUI
window. The check covers automatic tray registration, menu actions, reuse
after tray exit, Stop All confirmation and update shutdown. To run it on
Debian or Ubuntu with the test dependencies from the Linux distribution job,
use the system Python and point it at the installed CLI.

```shell
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/linux/tray.py "$(command -v guac-bridge)"
```

Rust tests cover binary framing, arbitrary bytes and chunk boundaries, malformed inputs, Unicode Guacamole instructions, bundled executable identity and proxy exclusions. Windows CI also checks the native credential store with a disposable synthetic credential.

Integration tests launch actual compiled clients through a real PTY. The remote PATH contains only bootstrap shell utilities, with neither Python nor uv. They verify upload, private permissions, cache reuse and repair, post-upload failures, bounded startup waits, quiet bootstrap, upload progress, binary transfer, concurrent connections, both TCP half-closes, HTTP headers and streamed responses, verified HTTPS passthrough, RDP negotiation and binary TCP services, early listener errors, tunnel failure, and managed bridge startup/reuse/status/stop, and an actual OpenSSH Match hook with redirected standard streams and a controlling terminal. Linux CI runs these against the static bundled helper. Windows CI builds native executables, tests local management, installs via uv, and builds and silently exercises the installer’s PATH options.

The gateway is simulated; these tests do not measure a deployed guacd, real SSH authentication or corporate login infrastructure. Use the benchmark against a real deployment to measure that path.

Windows console tests run on Windows Server 2022 and the latest Windows runner.
To build the console examples and run just this suite on Windows, use

```shell
cargo xtask integration --suite console
```

The [native workflow](../.github/workflows/publish.yaml) reuses both prepared
helpers. ConPTY tests exercise PowerShell and `cmd.exe`, helper cache repair,
binary transfers, half-close and streamed HTTP. The [console probe](benchmarking.md)
verifies both output handles with deterministic binary data.

Each Windows management or bootstrap test creates a temporary profile for its
registrations, logs, tray window, manager and helper cache. The test verifies
that the CLI recognizes the profile before allowing `prepare-update`.
The manager test filters the list before confirming **Stop All** and replaces
one registration to verify that only the originally confirmed instances stop.

## Test against a local Apache Guacamole server

The [standalone script](../scripts/guacamole-lab.sh) uses Bash, `jq`, `curl` and
OpenSSL. On an Apple silicon Mac with macOS 26 or later, install
[Apple Container](https://github.com/apple/container/releases/latest) and make sure
Rosetta is available for the x86-64 Linux SSH server. From the repository root, run

```sh
container system start
bash scripts/guacamole-lab.sh
```

On Linux with Docker, run only the second command.
The script starts Apache Guacamole 1.6.0, `guacd` and OpenSSH on a private network
and publishes the web app at `http://127.0.0.1:18080/guacamole/`.

1. Leave the script running. Copy the full URL including `#/client/…` and
   the temporary password it prints.
2. In **New bridge**, choose **Guacamole** and **SSH**. Use the URL, username
   `lab` and temporary password. Set both local and server ports to `2222`.
   You can also run the printed `guac-bridge ssh` command in another terminal.
3. Run the printed `ssh` command with the same temporary password. A successful
   connection prints `x86_64`. The command uses a temporary host key file.
4. Stop the test bridge and press Return in the script's terminal to remove
   the containers, network and temporary file. The images stay cached.
