//! Shared native desktop operations. Run network and filesystem work off the UI thread.
//! The registration token stays private to the client library.
use crate::{background, options::BridgeOptions};
use anyhow::{Result, ensure};
use std::path::PathBuf;

pub use crate::{
    background::{Bridge, bridges},
    tray::{bytes, rates},
    usage::Snapshot,
};

pub const TITLE: &str = "Guac Bridge — running bridges";

pub(crate) fn window_name(name: &str) -> String {
    #[cfg(windows)]
    if let Some(profile) = background::test_profile()
        && let Some(id) = profile.file_name()
    {
        return format!("{name} [{}]", id.to_string_lossy());
    }
    name.to_owned()
}

pub fn title() -> String {
    window_name(TITLE)
}

#[cfg(unix)]
pub use crate::tray::unix::{ManagerHost, ManagerRequest};

/// Only use the sibling shipped alongside the running executable. In particular
/// a bridge launched from the UI must spawn the CLI, never another copy of the UI.
pub(crate) fn sibling(name: &str) -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}

pub fn data_directory() -> Result<PathBuf> {
    background::directory()
}

/// Send stop to the instances that were confirmed, even if the list has changed.
/// Never rediscover by port, signal a PID, or shut down the tray on this path.
pub fn stop_bridges(confirmed: &[Bridge]) -> Result<()> {
    let errors: Vec<_> = confirmed
        .iter()
        .filter(|b| b.online)
        .filter_map(|bridge| {
            bridge
                .stop()
                .err()
                .map(|error| format!("{}: {error:#}", bridge.label))
        })
        .collect();
    ensure!(errors.is_empty(), "Could not stop {}", errors.join("\n"));
    Ok(())
}

/// A validated managed launch. Passwords never enter the argument list.
pub struct Launch(BridgeOptions);

impl Launch {
    pub fn parse(arguments: &[String]) -> Result<Self> {
        let mut args = crate::cli::desktop_options(arguments)?;
        args.validate()?;
        ensure!(
            args.background,
            "The manager starts background bridges only"
        );
        ensure!(
            args.username.as_ref().is_some_and(|s| !s.trim().is_empty()),
            "Enter your gateway username."
        );
        if args.gateway == crate::options::Gateway::Fortigate {
            ensure!(
                args.server_user
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty()),
                "Enter the server SSH username."
            );
        }
        let url = url::Url::parse(args.url.as_deref().unwrap_or_default())
            .map_err(|_| anyhow::anyhow!("Enter the full gateway URL."))?;
        ensure!(
            url.query().is_none() && !url.fragment().is_some_and(|s| s.contains('?')),
            "Remove query parameters and authentication tokens from the gateway URL."
        );
        crate::client::validate_gateway(&args)?;
        args.non_interactive = true;
        Ok(Self(args))
    }

    /// Missing passwords may be resolved by the existing system credential store.
    pub fn start(
        mut self,
        gateway_password: Option<String>,
        server_password: Option<String>,
    ) -> Result<()> {
        self.0.resolved_password = gateway_password;
        self.0.resolved_server_password = server_password;
        let cli = sibling("guac-bridge")?;
        ensure!(
            cli.is_file(),
            "Cannot find the guac-bridge CLI alongside the manager."
        );
        background::handle(self.0, &cli)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const URL: &str = "https://gateway.example/guacamole/#/client/MQBjAG15c3Fs";

    fn launch(args: &[&str]) -> Result<Launch> {
        Launch::parse(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn manager_uses_cli_presets_and_validates_reversed_ports() {
        for (command, local, remote) in [("ssh", 2222, 22), ("rdp", 33899, 3389)] {
            let Launch(args) = launch(&[command, URL, "--user", "alex"]).unwrap();
            assert!(args.non_interactive && args.background);
            assert_eq!((args.port(), args.remote_port()), (local, remote));
        }
        let Launch(reverse) = launch(&[
            "tcp",
            "https://gateway.example/",
            "--user",
            "alex",
            "--gateway",
            "fortigate",
            "--server-os",
            "windows",
            "--server-host",
            "workstation.local",
            "--server-user",
            "server",
            "--reverse",
            "--port",
            "8000",
            "--remote-port",
            "18000",
        ])
        .unwrap();
        assert_eq!(reverse.listening_endpoint(), "127.0.0.1:18000");
        assert!(launch(&["ssh", URL, "--user", "alex", "--reverse"]).is_err());
        assert!(launch(&["tcp", URL, "--user", "alex", "--port", "0"]).is_err());
    }

    #[test]
    fn manager_rejects_credential_urls_and_interactive_launches() {
        for url in [
            "https://alex:secret@gateway.example/#/client/MQBjAG15c3Fs",
            "https://gateway.example/?token=hidden#/client/MQBjAG15c3Fs",
            "https://gateway.example/#/client/MQBjAG15c3Fs?token=hidden",
            "https://gateway.example/",
        ] {
            assert!(launch(&["ssh", url, "--user", "alex"]).is_err());
        }
        for args in [
            vec!["ssh", URL],
            vec!["ssh", URL, "--user", " "],
            vec!["ssh", URL, "--user", "alex", "--foreground"],
            vec!["ui"],
            vec!["stop", "all"],
        ] {
            assert!(launch(&args).is_err());
        }
        let Launch(args) = launch(&["ssh", URL, "--user", "alex", "--no-keyring"]).unwrap();
        let error = crate::credentials::password(&args, "alex").unwrap_err();
        assert!(error.to_string().contains("Enter it in New bridge"));
    }
}
