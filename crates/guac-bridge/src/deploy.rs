use crate::{options::BridgeOptions, shell_quote};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
// Bound terminal input between remote shell acknowledgements. Base64 boundaries must be multiples of four.
pub(crate) const UPLOAD_CHUNK: usize = 24576;
// Keep each Guacamole input blob below typical PTY input-buffer capacity.
pub(crate) const UPLOAD_INPUT_CHUNK: usize = 1024;
// Store each executable once, even when the lookup is inlined in another crate.
static AGENT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agent"));
static WINDOWS_AGENT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agent-windows"));

fn digest() -> String {
    format!("{:x}", Sha256::digest(AGENT))
}
pub(crate) fn agent(args: &BridgeOptions) -> Result<&'static [u8]> {
    if args.server_os == "windows" {
        ensure!(
            !WINDOWS_AGENT.is_empty(),
            "This source build has no bundled Windows helper. Use a release build or set GUAC_BRIDGE_WINDOWS_AGENT when compiling."
        );
        Ok(WINDOWS_AGENT)
    } else {
        Ok(AGENT)
    }
}
pub(crate) fn encoded_len(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(3) * 4
}

// Each full block must end on a Base64 boundary. Only the final block can
// contain padding, so the Windows console also receives one continuous stream.
pub(crate) fn upload_blocks(bytes: &[u8], block: usize) -> impl Iterator<Item = Vec<u8>> {
    debug_assert!(block.is_multiple_of(4));
    bytes
        .chunks(block / 4 * 3)
        .map(|part| STANDARD.encode(part).into_bytes())
}

/// Wait for raw/no-echo mode before sending a long command or upload.
/// Replace the interactive shell so readline cannot re-enable echo for the script.
pub(crate) fn prepare(args: &BridgeOptions, nonce: &str) -> Result<Vec<u8>> {
    if args.server_os == "windows" {
        let bytes = if args.server_command.is_some() {
            &[][..]
        } else {
            agent(args)?
        };
        return powershell_command(&windows_script(args, nonce, bytes));
    }
    Ok(format!(r"stty raw -echo || exit; printf '\033]482202;2;BOOT\007{nonce}:PREPARED\n\033]482203;\007'; exec /bin/sh -s
").into_bytes())
}

fn helper_options(args: &BridgeOptions, quote: fn(&str) -> String) -> String {
    let mut options = format!(
        "--remote-host {} --remote-port {} --connect-timeout {} --max-connections {} --window {} --frame-size {}",
        quote(&args.remote_host),
        args.remote_port(),
        args.connect_timeout,
        args.max_connections,
        args.window,
        args.frame_size
    );
    if args.reverse {
        options.push_str(" --reverse");
    }
    if args.benchmark_control {
        options.push_str(" --benchmark-control");
    }
    if args.server_os == "windows" && args.gateway == crate::options::Gateway::Fortigate {
        options.push_str(" --reliable-output");
    }
    if let Some(path) = &args.server_debug_log {
        options.push_str(&format!(" --debug-log {}", quote(path)));
    }
    options
}

pub(crate) fn linux_command(args: &BridgeOptions, nonce: &str) -> Result<Vec<u8>> {
    let options = format!("--stdio {}", helper_options(args, shell_quote));
    let command = if let Some(path) = &args.server_command {
        let path = if let Some(tail) = path.strip_prefix("~/") {
            format!("\"$HOME\"/{}", shell_quote(tail))
        } else {
            shell_quote(path)
        };
        format!("exec {path} {options}; exit\n")
    } else {
        let hash = digest();
        let n = encoded_len(AGENT);
        let chunk = args.upload_batch_size;
        // One shell command. All incoming payload bytes are consumed by head before exec.
        // A failure exits the login shell, so later upload bytes cannot become shell commands.
        format!(
            r#"umask 077; stty raw -echo || exit; printf '\033]482202;2;BOOT\007'; fail() {{ printf '{nonce}:ERROR:%s\n' "$1"; printf '\033]482203;\007'; exit 1; }}; [ "$(uname -s):$(uname -m)" = Linux:x86_64 ] || fail 'Requires Linux x86-64'; for cmd in head base64 sha256sum cut mktemp chmod mv mkdir rm; do command -v "$cmd" >/dev/null 2>&1 || fail "Missing $cmd"; done; cache="${{XDG_CACHE_HOME:-$HOME/.cache}}/guac-bridge/helpers"; mkdir -p "$cache" || fail 'Cannot create helper cache'; chmod 700 "$cache" || fail 'Cannot protect cache'; agent="$cache/{hash}"; if [ -f "$agent" ] && [ -x "$agent" ] && [ "$(sha256sum "$agent" | cut -d ' ' -f1)" = {hash} ]; then printf '{nonce}:CACHED\n'; else tmp=$(mktemp "$cache/.upload.XXXXXX") || fail 'Cannot create temporary helper'; trap 'rm -f "$tmp"' EXIT HUP INT TERM; printf '{nonce}:UPLOAD\n'; remaining={n}; index=0; while [ "$remaining" -gt 0 ]; do count={chunk}; if [ "$remaining" -lt "$count" ]; then count="$remaining"; fi; reason=$( {{ head -c "$count" | base64 -d >> "$tmp"; }} 2>&1) || fail "Upload block $((index+1)) decode failed: $reason"; remaining=$((remaining-count)); index=$((index+1)); printf '{nonce}:CHUNK:%s\n' "$index"; done; printf '{nonce}:VERIFY\n'; [ "$(sha256sum "$tmp" | cut -d ' ' -f1)" = {hash} ] || fail 'Helper checksum mismatch'; chmod 700 "$tmp" && mv -f "$tmp" "$agent" || fail 'Cannot install helper'; trap - EXIT HUP INT TERM; fi; printf '{nonce}:STARTING\n'; reason=$("$agent" --version 2>&1) || fail "Helper cannot execute $agent (exit $?): $reason"; printf '\033]482203;\007'; exec "$agent" {options}; exit
"#
        )
    };
    ensure!(
        command.len() < 3900,
        "Bootstrap command exceeds terminal line limit"
    );
    Ok(command.into_bytes())
}

fn powershell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}
fn windows_script(args: &BridgeOptions, nonce: &str, bytes: &[u8]) -> String {
    let hash = format!("{:x}", Sha256::digest(bytes));
    let options = helper_options(args, powershell_quote);
    include_str!("windows_bootstrap.ps1")
        .replace("@NONCE@", nonce)
        .replace("@HASH@", &hash)
        .replace("@COUNT@", &encoded_len(bytes).to_string())
        .replace(
            "@MANUAL@",
            &args
                .server_command
                .as_deref()
                .map(powershell_quote)
                .unwrap_or_else(|| "$null".into()),
        )
        .replace("@OPTIONS@", &options)
}

fn powershell_command(script: &str) -> Result<Vec<u8>> {
    let script: String = script.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    // -EncodedCommand requires UTF-16LE, doubling an almost entirely ASCII
    // bootstrap before Base64. A UTF-8 payload leaves room for paths and options
    // under cmd.exe's line limit. The loader has no dollar signs, backticks or
    // embedded double quotes, so both cmd.exe and PowerShell pass it literally.
    let command = format!(
        "powershell.exe -NoLogo -NoProfile -NonInteractive -Command \"& ([scriptblock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}'))))\"\r",
        STANDARD.encode(script.as_bytes())
    );
    ensure!(
        command.len() < 8000,
        "Windows bootstrap command is {} bytes, exceeding the safe 8000-byte line limit; shorten --server-debug-log or --server-command paths",
        command.len()
    );
    Ok(command.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn windows_args() -> BridgeOptions {
        crate::cli::desktop_options(&[
            "ssh".into(),
            "https://example.invalid/#/client/test".into(),
            "--server-os".into(),
            "windows".into(),
        ])
        .unwrap()
    }

    #[test]
    fn windows_bootstrap_is_encoded_and_bounded() {
        let script = windows_script(&windows_args(), &"a".repeat(32), AGENT);
        assert!(script.contains("--remote-port 22"));
        assert!(!script.contains("--reliable-output"));
        let lf = script.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        let command = powershell_command(&lf).unwrap();
        assert!(command.len() < 5000);
        assert_eq!(command, powershell_command(&crlf).unwrap());
    }
    #[test]
    fn windows_bootstrap_preserves_long_unicode_paths_without_shell_interpolation() {
        let mut args = windows_args();
        args.gateway = crate::options::Gateway::Fortigate;
        args.server_debug_log = Some(format!(
            "C:\\Users\\测试\\{}\\server's $log`😀.log",
            "logs".repeat(60)
        ));
        let script = windows_script(&args, &"a".repeat(32), b"helper");
        let command = String::from_utf8(powershell_command(&script).unwrap()).unwrap();
        assert!(command.is_ascii());
        assert!(command.len() < 6000);
        let payload = command
            .split("FromBase64String('")
            .nth(1)
            .unwrap()
            .split("')")
            .next()
            .unwrap();
        let decoded = String::from_utf8(STANDARD.decode(payload).unwrap()).unwrap();
        assert!(decoded.contains("--reliable-output --debug-log 'C:"));
        assert!(decoded.contains("server''s $log`😀.log'"));
        assert!(command.ends_with("\"\r"));
        assert!(!command.contains("$log"));
        assert!(powershell_command(&"x".repeat(6000)).is_err());
    }
    #[test]
    fn chunked_upload_can_decode_each_block_independently() {
        for block in [3072, UPLOAD_CHUNK, 6048 * 8] {
            let raw = block / 4 * 3;
            for size in [0, 1, 2, 3, raw - 1, raw, raw + 1, raw * 2 + 9] {
                let bytes: Vec<u8> = (0..size).map(|i| i as u8).collect();
                let parts: Vec<_> = upload_blocks(&bytes, block).collect();
                assert_eq!(parts.len(), encoded_len(&bytes).div_ceil(block));
                assert_eq!(parts.concat(), STANDARD.encode(&bytes).as_bytes());
                for (part, input) in parts.iter().zip(bytes.chunks(raw)) {
                    assert!(part.len() <= block);
                    assert_eq!(STANDARD.decode(part).unwrap(), input);
                }
            }
        }
    }
    #[test]
    fn bundled_agent_is_linux_x64() {
        assert_eq!(&AGENT[..4], b"\x7fELF");
        assert_eq!(&AGENT[18..20], &[62, 0]);
        assert_eq!(digest().len(), 64);
    }
}
