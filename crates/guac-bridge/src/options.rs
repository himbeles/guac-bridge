//! Bridge configuration shared by CLI parsing, credentials, deployment and management.
//! Validation resolves the default background lifecycle before any process is started.
use crate::{FRAME, WINDOW};
use anyhow::{Result, ensure};
use clap::{Args as ClapArgs, ValueEnum};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub(crate) fn default_host() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

pub(crate) fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Gateway {
    #[default]
    Guacamole,
    Fortigate,
}
impl Gateway {
    pub fn name(self) -> &'static str {
        match self {
            Self::Guacamole => "Guacamole",
            Self::Fortigate => "FortiGate",
        }
    }
    pub fn argument(self) -> &'static str {
        match self {
            Self::Guacamole => "guacamole",
            Self::Fortigate => "fortigate",
        }
    }
}

#[derive(ClapArgs, Clone)]
pub(crate) struct BridgeOptions {
    /// Gateway URL (Guacamole connection URL or FortiGate portal origin). Required when starting a bridge.
    #[arg(value_name = "URL", required_unless_present = "status")]
    pub url: Option<String>,
    /// Gateway login username (prompted when omitted).
    #[arg(long = "user", help_heading = "Connection")]
    pub username: Option<String>,
    /// Gateway type. Existing commands default to Guacamole.
    #[arg(
        long,
        value_enum,
        default_value = "guacamole",
        help_heading = "Gateway"
    )]
    pub gateway: Gateway,
    /// SSH server opened by FortiGate, distinct from the helper's loopback target.
    #[arg(long, help_heading = "Server")]
    pub server_host: Option<String>,
    /// SSH port opened by FortiGate; independent of --remote-port.
    #[arg(long, default_value_t = 22, value_parser = clap::value_parser!(u16).range(1..), help_heading = "Server")]
    pub server_port: u16,
    /// FortiGate server SSH username (prompted when omitted).
    #[arg(long, help_heading = "Server")]
    pub server_user: Option<String>,
    /// Save the FortiGate server SSH password after successful authentication.
    #[arg(long, conflicts_with_all=["forget_server_password", "no_keyring"], help_heading = "Server")]
    pub save_server_password: bool,
    /// Remove the saved FortiGate server SSH password and exit.
    #[arg(long, conflicts_with_all=["forget_password", "no_keyring"], help_heading = "Server")]
    pub forget_server_password: bool,
    #[arg(skip)]
    pub resolved_server_password: Option<String>,
    /// Guacamole connection ID; overrides the connection decoded from the URL.
    #[arg(long, help_heading = "Gateway")]
    pub connection_id: Option<String>,
    /// Guacamole authentication data source; overrides the value decoded from the URL.
    #[arg(long, help_heading = "Gateway")]
    pub data_source: Option<String>,
    /// Client IP: listener normally, service destination with --reverse. Use 0.0.0.0 to listen on all IPv4 interfaces.
    #[arg(long, default_value = "127.0.0.1", help_heading = "Endpoints")]
    pub host: IpAddr,
    /// Listen on the remote helper and forward connections to a service on this client (tcp only).
    #[arg(long, help_heading = "Endpoints")]
    pub reverse: bool,
    /// Client TCP port: listener normally, service destination with --reverse. For tcp, a single supplied port sets both ends. Preset defaults: SSH 2222 and RDP 33899.
    #[arg(long = "port", help_heading = "Endpoints")]
    pub port: Option<u16>,
    /// Helper TCP port: service normally, listener with --reverse. For tcp, a single supplied port sets both ends. Preset defaults: SSH 22 and RDP 3389.
    #[arg(long = "remote-port", help_heading = "Endpoints")]
    pub remote_port: Option<u16>,
    /// Helper-side address: loopback service normally, listening IP with --reverse.
    #[arg(
        long,
        alias = "target-host",
        default_value = "127.0.0.1",
        help_heading = "Endpoints"
    )]
    pub remote_host: String,
    /// Connection, startup and reliable-delivery timeout in seconds (greater than zero).
    #[arg(long, default_value_t = 30, help_heading = "Transport")]
    pub connect_timeout: u64,
    /// Seconds to wait after terminal synchronization before starting the helper.
    #[arg(long, default_value_t = 1.0, help_heading = "Transport")]
    pub startup_delay: f64,
    /// Maximum simultaneous TCP connections through this bridge (1-16).
    #[arg(long, default_value_t = 8, help_heading = "Transport")]
    pub max_connections: usize,
    /// TCP frames in flight per connection; independent of --input-window.
    #[arg(long, default_value_t=WINDOW, help_heading = "Transport")]
    pub window: usize,
    /// Maximum bytes per frame. Larger frames reduce overhead; small writes still send immediately.
    #[arg(long, default_value_t=FRAME as u32, value_parser=clap::value_parser!(u32).range(4096..=65536), help_heading = "Transport")]
    pub frame_size: u32,
    /// PEM CA certificate bundle to add to system trust for the gateway.
    #[arg(long, help_heading = "TLS")]
    pub ca_file: Option<String>,
    /// Disable certificate verification. Prefer --ca-file for a private CA.
    #[arg(long, help_heading = "TLS")]
    pub insecure: bool,
    /// Save the password to the native system credential store after successful login.
    #[arg(long, conflicts_with_all=["forget_password","no_keyring"], help_heading = "Credentials")]
    pub save_password: bool,
    /// Remove the saved gateway password and exit.
    #[arg(long, conflicts_with = "no_keyring", help_heading = "Credentials")]
    pub forget_password: bool,
    /// Skip the native credential store for this connection.
    #[arg(long, help_heading = "Credentials")]
    pub no_keyring: bool,
    /// Resolved by validation; background operation is the default.
    #[arg(skip)]
    pub background: bool,
    /// Run in this terminal until Ctrl+C instead of starting a background bridge.
    #[arg(long, conflicts_with = "status", help_heading = "Lifecycle")]
    pub foreground: bool,
    /// Show managed status; reverse lookup uses the gateway URL and remote listening endpoint.
    #[arg(long, help_heading = "Lifecycle")]
    pub status: bool,
    /// Use a manually installed matching helper executable instead of deploying the bundled agent.
    #[arg(long, help_heading = "Server")]
    pub server_command: Option<String>,
    /// Local metadata-only transport log (rotates at 2 MiB, plus one backup).
    #[arg(long, help_heading = "Diagnostics")]
    pub debug_log: Option<String>,
    /// Remote helper metadata log; use an absolute path in a private directory.
    #[arg(long, help_heading = "Diagnostics")]
    pub server_debug_log: Option<String>,
    /// Remote server OS. Windows requires an SSH terminal and PowerShell 5.1+.
    #[arg(long, default_value = "linux", value_parser = ["linux", "windows"], help_heading = "Server")]
    pub server_os: String,
    /// Linux helper-upload bytes between remote acknowledgements; live forwarding is unaffected.
    #[arg(long,default_value_t=crate::deploy::UPLOAD_CHUNK as u32,value_parser=clap::value_parser!(u32).range(3072..=49152), help_heading = "Transport")]
    pub upload_batch_size: u32,
    #[arg(long, hide = true)]
    pub benchmark_control: bool,
    #[arg(long, hide = true)]
    pub managed_child: bool,
    #[arg(skip)]
    pub mode: String,
    /// Guacamole input blobs awaiting gateway ACKs (1-128); independent of TCP credits.
    #[arg(long, default_value_t = 8, help_heading = "Transport")]
    pub input_window: usize,
    #[arg(skip)]
    pub input_chunk: usize,
    #[arg(skip)]
    pub resolved_password: Option<String>,
    /// Desktop callers must never fall back to a prompt on the launching terminal.
    #[arg(skip)]
    pub non_interactive: bool,
}
impl BridgeOptions {
    pub fn listening_endpoint(&self) -> String {
        if self.reverse {
            endpoint(&self.remote_host, self.remote_port())
        } else {
            self.listen_addr(self.port()).to_string()
        }
    }
    pub fn listen_addr(&self, port: u16) -> SocketAddr {
        SocketAddr::new(self.host, port)
    }
    fn ports(&self) -> (u16, u16) {
        if self.mode == "tcp" {
            match (self.port, self.remote_port) {
                (Some(port), None) | (None, Some(port)) => return (port, port),
                _ => (),
            }
        }
        let defaults = match self.mode.as_str() {
            "ssh" => (2222, 22),
            "rdp" => (33899, 3389),
            _ => (0, 0),
        };
        (
            self.port.unwrap_or(defaults.0),
            self.remote_port.unwrap_or(defaults.1),
        )
    }
    pub fn port(&self) -> u16 {
        self.ports().0
    }
    pub fn remote_port(&self) -> u16 {
        self.ports().1
    }
    pub(crate) fn validate(&mut self) -> Result<()> {
        if self.reverse {
            ensure!(
                self.mode == "tcp",
                "--reverse is supported by tcp; choose explicit client and remote ports"
            );
            ensure!(
                self.port() > 0 && self.remote_port() > 0,
                "Reverse forwarding requires positive client and remote ports"
            );
            ensure!(
                !self.host.is_unspecified(),
                "--host must identify a client service, not an unspecified address"
            );
            ensure!(
                !self.benchmark_control,
                "Reverse forwarding does not support benchmark control"
            );
            ensure!(
                self.url.is_some(),
                "Reverse status requires the gateway URL to identify the remote server"
            );
        }
        if self.mode == "tcp" && !self.forget_password && !self.forget_server_password {
            ensure!(
                self.port.is_some() || self.remote_port.is_some(),
                "TCP bridges require --port or --remote-port"
            );
        }
        if !self.foreground
            && !self.managed_child
            && !self.benchmark_control
            && !self.forget_password
            && !self.forget_server_password
            && !self.status
        {
            self.background = true;
        }
        ensure!(
            self.upload_batch_size.is_multiple_of(4),
            "--upload-batch-size must be a multiple of 4"
        );
        ensure!(
            (1..=64).contains(&self.window),
            "--window must be between 1 and 64"
        );
        ensure!(
            [4096, 8192, 16384, 32768, 65536].contains(&self.frame_size),
            "--frame-size must be 4096, 8192, 16384, 32768 or 65536"
        );
        ensure!(
            (1..=16).contains(&self.max_connections) && self.connect_timeout > 0,
            "Invalid connection limit or timeout"
        );
        ensure!(
            self.startup_delay.is_finite() && self.startup_delay >= 0.0,
            "Invalid startup delay"
        );
        ensure!(
            if self.reverse {
                self.remote_host == "localhost" || self.remote_host.parse::<IpAddr>().is_ok()
            } else {
                ["127.0.0.1", "localhost", "::1"].contains(&self.remote_host.as_str())
            },
            "Remote target must be loopback"
        );
        ensure!(
            self.forget_password || self.forget_server_password || self.remote_port() > 0,
            "Target port must be positive; use --remote-port with --port 0"
        );
        ensure!(
            !(self.background || self.status) || self.port() > 0,
            "Managed bridges require a fixed --port greater than zero"
        );
        ensure!(
            (1..=128).contains(&self.input_window),
            "--input-window must be between 1 and 128"
        );
        if self.gateway == Gateway::Fortigate {
            ensure!(
                self.connection_id.is_none() && self.data_source.is_none(),
                "--connection-id and --data-source apply only to Guacamole"
            );
            if !self.status && !self.forget_password {
                ensure!(
                    self.server_host.as_ref().is_some_and(|h| !h.is_empty()
                        && !h.chars().any(|c| c.is_control() || c.is_whitespace())),
                    "FortiGate requires --server-host HOST"
                );
                ensure!(
                    self.forget_password
                        || self.forget_server_password
                        || self.server_os == "windows",
                    "The initial FortiGate adapter requires --server-os windows; Linux carrier support has not been validated"
                );
            }
        } else {
            ensure!(
                self.server_host.is_none()
                    && self.server_user.is_none()
                    && self.server_port == 22
                    && !self.save_server_password
                    && !self.forget_server_password,
                "--server-host, --server-port, --server-user and server password options require --gateway fortigate"
            );
        }
        self.input_chunk = 6048;
        Ok(())
    }
}
