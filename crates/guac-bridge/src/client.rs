//! One client session, from gateway login through authenticated local shutdown.
use crate::options::{BridgeOptions, Gateway};
use crate::{Frame, Kind};
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::{Notify, Semaphore, mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};
use tokio_tungstenite::tungstenite::Message;

mod bootstrap;
mod fortigate;
mod forward;
mod guacamole;
mod input;
mod reader;
mod tls;

struct Channel {
    queue: mpsc::Sender<Frame>,
    credits: Arc<Semaphore>,
}
enum Input {
    Raw(Vec<u8>),
    Upload(Vec<u8>, oneshot::Sender<()>),
    Event(Frame),
    Shutdown(oneshot::Sender<()>),
}

type Incoming = (u32, mpsc::Receiver<Frame>, Arc<Semaphore>);

struct Transport {
    args: BridgeOptions,
    out: mpsc::Sender<Message>,
    input: mpsc::Sender<Input>,
    // Gateway delivery and end-to-end acknowledgements are independent.
    slots: Semaphore,
    pending: Mutex<VecDeque<Instant>>,
    reliable: Mutex<crate::reliable::Sender>,
    changed: Notify,
    channels: Mutex<HashMap<u32, Channel>>,
    nonce: String,
    phase: Mutex<&'static str>,
    synced: Notify,
    ready: Notify,
    started: AtomicBool,
}

impl Transport {
    fn start(
        args: BridgeOptions,
        socket: guacamole::Socket,
        tasks: &mut JoinSet<Result<()>>,
    ) -> (Arc<Self>, mpsc::Receiver<String>, mpsc::Receiver<Incoming>) {
        let (mut sink, stream) = socket.split();
        let (out, mut outbound) = mpsc::channel(128);
        let (input, inputs) = mpsc::channel(64);
        let (incoming, connections) = mpsc::channel(args.max_connections);
        let (bootstrap, replies) = mpsc::channel(8);

        let transport = Arc::new(Self {
            slots: Semaphore::new(args.input_window),
            pending: Mutex::default(),
            reliable: Mutex::new(crate::reliable::Sender::new(
                crate::reliable::MAX_WINDOW,
                Duration::from_secs(args.connect_timeout),
            )),
            changed: Notify::new(),
            channels: Mutex::default(),
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            phase: Mutex::new("preparing terminal"),
            synced: Notify::new(),
            ready: Notify::new(),
            started: AtomicBool::new(false),
            args,
            out,
            input,
        });

        tasks.spawn(async move {
            while let Some(message) = outbound.recv().await {
                sink.send(message)
                    .await
                    .map_err(|_| anyhow!("WebSocket write failed"))?;
            }
            Ok(())
        });
        tasks.spawn(transport.clone().read(stream, incoming, bootstrap));
        tasks.spawn(transport.clone().send_input(inputs));
        (transport, replies, connections)
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.args.connect_timeout)
    }

    fn windows(&self) -> bool {
        self.args.server_os == "windows"
    }

    async fn shutdown(&self) {
        if self.started.load(Ordering::Relaxed) {
            let (done, wait) = oneshot::channel();
            let shutdown = async {
                if self.input.send(Input::Shutdown(done)).await.is_ok() {
                    let _ = wait.await;
                }
            };
            let _ = timeout(Duration::from_secs(3), shutdown).await;
        }
        let _ = timeout(Duration::from_secs(1), self.out.send(Message::Close(None))).await;
    }
}

#[cfg(unix)]
fn usage() -> Result<(f64, i64)> {
    unsafe {
        let mut value: libc::rusage = std::mem::zeroed();
        anyhow::ensure!(
            libc::getrusage(libc::RUSAGE_SELF, &mut value) == 0,
            "CPU counter unavailable"
        );
        let seconds = value.ru_utime.tv_sec as f64
            + value.ru_stime.tv_sec as f64
            + (value.ru_utime.tv_usec + value.ru_stime.tv_usec) as f64 / 1e6;
        Ok((seconds, value.ru_maxrss))
    }
}
#[cfg(not(unix))]
fn usage() -> Result<(f64, i64)> {
    bail!("Benchmark counters require Unix; ordinary bridging is available")
}
async fn benchmark_control(port: u16) -> Result<()> {
    println!("{}", json!({"endpoint":port}));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let (mut cpu, mut wall) = (0.0, Instant::now());
    while let Some(command) = lines.next_line().await? {
        match command.trim() {
            "start" => {
                cpu = usage()?.0;
                wall = Instant::now();
                println!("{{}}");
            }
            "stop" => {
                let (now, rss) = usage()?;
                println!(
                    "{}",
                    json!({"client_cpu_s":now-cpu,"wall_s":wall.elapsed().as_secs_f64(),"client_peak_rss_kib":rss})
                );
            }
            "quit" => return Ok(()),
            _ => bail!("Invalid benchmark command"),
        }
    }
    Ok(())
}

fn destination(args: &BridgeOptions) -> Result<Option<guacamole::Destination>> {
    match args.gateway {
        Gateway::Guacamole => guacamole::Destination::parse(args).map(Some),
        Gateway::Fortigate => {
            fortigate::base(args)?;
            Ok(None)
        }
    }
}

pub(crate) fn validate_gateway(args: &BridgeOptions) -> Result<()> {
    destination(args).map(drop)
}

async fn refresh(
    http: &reqwest::Client,
    destination: Option<&guacamole::Destination>,
    token: &str,
    args: &BridgeOptions,
) -> Result<()> {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        if let Some(destination) = destination {
            guacamole::refresh_once(http, destination.refresh_url()?, token).await?;
        } else {
            fortigate::refresh(http, args).await?;
        }
    }
}

pub(crate) async fn serve(mut args: BridgeOptions) -> Result<()> {
    let startup_guard = crate::maintenance::startup_guard()?;
    if args.gateway == Gateway::Fortigate {
        args.server_user = Some(crate::credentials::server_username(&args)?);
    }
    let destination = destination(&args)?;
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    #[cfg(windows)]
    let mut interrupt = tokio::signal::windows::ctrl_c()?;

    let listener = forward::bind(&args).await?;
    if !args.benchmark_control {
        crate::tray::launch_if_available();
    }
    let guacamole::Session {
        socket,
        http,
        token,
        username,
        server_secret,
    } = if let Some(destination) = &destination {
        destination.connect(&args).await?
    } else {
        fortigate::connect(&args).await?
    };

    let mut tasks = JoinSet::new();
    let (transport, replies, incoming) = Transport::start(args, socket, &mut tasks);
    let args = &transport.args;
    // Keep the gateway tasks alive during graceful shutdown, including after Ctrl+C.
    let result = async {
        let stopped = async {
            tokio::select! {
                _ = interrupt.recv() => Ok(()),
                Some(task) = tasks.join_next() => task.context("Gateway task failed")?,
            }
        };
        tokio::pin!(stopped);
        tokio::select! {
            biased;
            result = &mut stopped => return result,
            result = transport.bootstrap(replies) => result.with_context(|| format!(
                "Helper startup failed while {}; check the remote terminal and cache permissions",
                *transport.phase.lock().unwrap()
            ))?,
        }
        if args.save_server_password
            && let Some((user, password)) = &server_secret
        {
            crate::credentials::save_server(args, user, password)?;
        }

        let port = match &listener {
            Some(listener) => listener.local_addr()?.port(),
            None => args.port(),
        };
        let (stop, mut requested) = mpsc::channel(1);
        let usage = Arc::new(crate::usage::Usage::default());
        let _managed =
            crate::background::control(args, &username, port, stop, usage.clone()).await?;
        drop(startup_guard);
        if !args.benchmark_control {
            let endpoint = match &listener {
                Some(listener) => listener.local_addr()?.to_string(),
                None => format!(
                    "{} → client {}",
                    args.listening_endpoint(),
                    args.listen_addr(port)
                ),
            };
            eprintln!("Bridge ready on {endpoint}; Ctrl+C to stop");
        }

        let control = async {
            tokio::select! {
                result = stopped => result,
                _ = requested.recv(), if !args.benchmark_control => Ok(()),
                result = benchmark_control(port), if args.benchmark_control => result,
                result = refresh(&http, destination.as_ref(), &token, args),
                    if destination.as_ref().is_none_or(|d| d.is_connection()) => result,
            }
        };
        // Forwarding owns the listener. It must release the port before the
        // registration disappears, even when the helper takes seconds to stop.
        transport.forward(listener, incoming, usage, control).await
    }
    .await;
    transport.shutdown().await;
    tasks.shutdown().await;
    result
}
