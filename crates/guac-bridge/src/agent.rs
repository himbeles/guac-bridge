//! Independent loopback TCP helper using ESC-safe binary frames.
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use guac_bridge::diagnostics;
use guac_bridge::{FRAME, Frame, Kind, WINDOW};
use std::{collections::HashMap, io::Write, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
};

#[derive(Parser)]
#[command(
    version,
    about = "Guac Bridge session helper for TCP services, including SSH, RDP and HTTP"
)]
struct Args {
    #[arg(long)]
    stdio: bool,
    #[arg(long)]
    reverse: bool,
    #[arg(long)]
    debug_log: Option<String>,
    #[arg(long, hide = true)]
    benchmark_control: bool,
    /// Use the printable Windows console carrier.
    #[arg(long)]
    windows_console: bool,
    #[arg(long, hide = true, requires = "windows_console")]
    reliable_output: bool,
    #[arg(long, alias = "target-host", default_value = "127.0.0.1")]
    remote_host: String,
    #[arg(long, alias = "target-port", default_value_t = 22)]
    remote_port: u16,
    #[arg(long, default_value_t = 30)]
    connect_timeout: u64,
    #[arg(long, default_value_t = 8)]
    max_connections: usize,
    #[arg(long, default_value_t=WINDOW)]
    window: usize,
    #[arg(long, default_value_t=FRAME)]
    frame_size: usize,
}
struct Channel {
    input: mpsc::Sender<Option<Vec<u8>>>,
    credits: Arc<Semaphore>,
    task: JoinHandle<()>,
    eof: bool,
    opened: Option<oneshot::Sender<()>>,
}
async fn connection(
    id: u32,
    stream: Option<TcpStream>,
    opened: oneshot::Receiver<()>,
    args: Arc<Args>,
    mut input: mpsc::Receiver<Option<Vec<u8>>>,
    credits: Arc<Semaphore>,
    output: mpsc::Sender<Frame>,
) -> Result<()> {
    let stream = if let Some(stream) = stream {
        tokio::time::timeout(Duration::from_secs(args.connect_timeout), opened).await??;
        stream
    } else {
        tokio::time::timeout(
            Duration::from_secs(args.connect_timeout),
            TcpStream::connect((args.remote_host.as_str(), args.remote_port)),
        )
        .await
        .context("Target TCP connect timed out")?
        .context("Target TCP connect failed")?
    };
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = stream.into_split();
    if !args.reverse {
        output.send(Frame::control(Kind::Opened, id)).await?;
    }
    let download = async {
        let mut buffer = vec![0; args.frame_size];
        loop {
            credits.clone().acquire_owned().await?.forget();
            let n = reader
                .read(&mut buffer)
                .await
                .context("Target TCP read failed")?;
            if n == 0 {
                credits.add_permits(1);
                output.send(Frame::control(Kind::Eof, id)).await?;
                return Ok::<(), anyhow::Error>(());
            }
            output
                .send(Frame::payload(Kind::Data, id, buffer[..n].to_vec()))
                .await?;
        }
    };
    let upload = async {
        while let Some(data) = input.recv().await {
            match data {
                Some(data) => {
                    writer
                        .write_all(&data)
                        .await
                        .context("Target TCP write failed")?;
                    output.send(Frame::control(Kind::Credit, id)).await?;
                }
                None => {
                    writer.shutdown().await?;
                    return Ok::<(), anyhow::Error>(());
                }
            }
        }
        bail!("Input channel closed before EOF")
    };
    tokio::try_join!(upload, download)?;
    Ok(())
}
fn start_channel(
    id: u32,
    stream: Option<TcpStream>,
    args: Arc<Args>,
    output: mpsc::Sender<Frame>,
    channels: &mut HashMap<u32, Channel>,
) {
    let (tx, rx) = mpsc::channel(args.window + 1);
    let credits = Arc::new(Semaphore::new(args.window));
    let (opened_tx, opened_rx) = oneshot::channel();
    let owned_credits = credits.clone();
    let reverse = args.reverse;
    let task = tokio::spawn(async move {
        let result = connection(
            id,
            stream,
            opened_rx,
            args,
            rx,
            owned_credits,
            output.clone(),
        )
        .await;
        if let Err(error) = &result {
            diagnostics::event(&format!("TCP channel={id}: {error:#}"));
        }
        let event = match result {
            Ok(()) => Frame::control(Kind::Closed, id),
            Err(error) => Frame::payload(
                Kind::Error,
                id,
                format!("TCP connection failed: {error:#}").into_bytes(),
            ),
        };
        let _ = output.send(event).await;
    });
    channels.insert(
        id,
        Channel {
            input: tx,
            credits,
            task,
            eof: false,
            opened: reverse.then_some(opened_tx),
        },
    );
}
async fn read_input(
    mut stdin: impl AsyncRead + Unpin,
    sender: mpsc::Sender<Frame>,
    output: watch::Sender<Option<Frame>>,
    windows: bool,
) -> Result<()> {
    #[cfg(windows)]
    if windows {
        // Console handles are character devices, not ordinary files. Read input
        // records directly so ConPTY keyboard events cannot remain in a cooked
        // or redirected stream reader. Keep blocking console I/O off Tokio.
        return tokio::task::spawn_blocking(move || read_console_input(sender, output)).await?;
    }
    let mut decoder = guac_bridge::terminal_wire::InputDecoder::default();
    let mut chunk = [0; 16384];
    loop {
        let n = stdin.read(&mut chunk).await?;
        if n == 0 {
            ensure!(
                decoder.complete(),
                "Truncated binary frame: {}",
                decoder.status()
            );
            sender.send(Frame::control(Kind::Shutdown, 0)).await?;
            return Ok(());
        }
        let frames = decoder
            .feed(&chunk[..n], windows)
            .with_context(|| format!("Remote console decode failed: {}", decoder.status()))?;
        if let Some(ack) = decoder.take_ack() {
            output.send_replace(Some(ack));
        }
        for frame in frames {
            diagnostics::frame("rx", &frame);
            let stop = frame.kind == Kind::Shutdown;
            sender.send(frame).await?;
            if stop {
                return Ok(());
            }
        }
    }
}
#[cfg(windows)]
fn read_console_input(
    sender: mpsc::Sender<Frame>,
    output: watch::Sender<Option<Frame>>,
) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{INPUT_RECORD, KEY_EVENT, ReadConsoleInputW};
    let input = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")?;
    let mut records = [INPUT_RECORD::default(); 256];
    let mut decoder = guac_bridge::terminal_wire::InputDecoder::default();
    loop {
        let mut count = 0;
        let success = unsafe {
            ReadConsoleInputW(
                input.as_raw_handle(),
                records.as_mut_ptr(),
                records.len() as u32,
                &mut count,
            )
        };
        if success == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        for record in &records[..count as usize] {
            if record.EventType != KEY_EVENT as u16 {
                continue;
            }
            let key = unsafe { record.Event.KeyEvent };
            if key.bKeyDown == 0 {
                continue;
            }
            let character = unsafe { key.uChar.UnicodeChar };
            if character == 0 {
                continue;
            }
            ensure!(character <= 127, "Non-ASCII Windows transport input");
            for _ in 0..key.wRepeatCount {
                let frames = decoder.feed(&[character as u8], true).with_context(|| {
                    format!("Remote console decode failed: {}", decoder.status())
                })?;
                if let Some(ack) = decoder.take_ack() {
                    output.send_replace(Some(ack));
                }
                for frame in frames {
                    diagnostics::frame("rx", &frame);
                    let stop = frame.kind == Kind::Shutdown;
                    sender.blocking_send(frame)?;
                    if stop {
                        return Ok(());
                    }
                }
            }
        }
    }
}

async fn termination() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).unwrap();
        let mut hup = signal(SignalKind::hangup()).unwrap();
        tokio::select! {_=term.recv()=>(),_=hup.recv()=>(),_=tokio::signal::ctrl_c()=>()}
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
fn write_frame(
    stdout: &mut impl Write,
    reliable: &mut Option<guac_bridge::terminal_wire::ReliableOutput>,
    frame: &Frame,
    windows: bool,
) -> Result<()> {
    let bytes = if let Some(output) = reliable {
        output.send(frame, std::time::Instant::now())?
    } else {
        guac_bridge::terminal_wire::output(frame, windows)?
    };
    guac_bridge::terminal_wire::write_output(stdout, &bytes, windows)
}

async fn serve(args: Arc<Args>, stdout: &mut impl Write) -> Result<()> {
    #[cfg(unix)]
    let _terminal = guac_bridge::RawTerminal::enter()?;
    if !args.windows_console {
        write!(
            stdout,
            "\x1b]482202;2;{}\x07",
            guac_bridge::terminal_wire::OUTPUT_STREAM
        )?;
    }
    let listener = if args.reverse {
        Some(
            TcpListener::bind((args.remote_host.as_str(), args.remote_port))
                .await
                .context("Cannot bind remote listener")?,
        )
    } else {
        None
    };
    relay(args, listener, tokio::io::stdin(), stdout).await
}

async fn relay(
    args: Arc<Args>,
    listener: Option<TcpListener>,
    stdin: impl AsyncRead + Unpin + Send + 'static,
    stdout: &mut impl Write,
) -> Result<()> {
    let mut reliable_output = args.reliable_output.then(|| {
        guac_bridge::terminal_wire::ReliableOutput::new(Duration::from_secs(args.connect_timeout))
    });
    let ready = serde_json::to_vec(
        &serde_json::json!({"package_version":env!("CARGO_PKG_VERSION"),"version":5,"protocol":"tcp","reverse":args.reverse,"listen":if args.reverse {Some(format!("{}:{}",if args.remote_host.contains(':') {format!("[{}]",args.remote_host)} else {args.remote_host.clone()},args.remote_port))} else {None},"window":args.window,"frame_size":args.frame_size,"input_protocol":"reliable-v1","output_protocol":if args.reliable_output {"reliable-v1"} else {"plain"}}),
    )?;
    write_frame(
        stdout,
        &mut reliable_output,
        &Frame::payload(Kind::Ready, 0, ready),
        args.windows_console,
    )?;
    stdout.flush()?;
    let (input_tx, mut input_rx) = mpsc::channel(64);
    let (output_tx, mut output_rx) = mpsc::channel::<Frame>(64);
    // Reader sends a fatal error via a separate channel rather than losing queued frames.
    let (error_tx, mut error_rx) = mpsc::channel(1);
    let windows = args.windows_console;
    let (input_output, mut input_acks) = watch::channel(None);
    let stdin_task = tokio::spawn(async move {
        if let Err(error) = read_input(stdin, input_tx, input_output, windows).await {
            let _ = error_tx.send(error).await;
        }
    });
    let mut channels: HashMap<u32, Channel> = HashMap::new();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    heartbeat.tick().await;
    let mut input_acks_open = true;
    let mut next_id = 1u32;
    let mut last_input = tokio::time::Instant::now();
    let mut output_tick = tokio::time::interval(Duration::from_millis(25));
    let stop = termination();
    tokio::pin!(stop);
    let result:Result<()>=async {
        loop {
            let output_available=reliable_output.as_ref().is_none_or(|o|o.has_capacity());
            tokio::select!{
                _=&mut stop=>break,
                _=output_tick.tick(),if reliable_output.is_some()=>{
                    let bytes = reliable_output.as_mut().unwrap().retry(std::time::Instant::now()).context("Reliable helper output delivery stalled")?;
                    guac_bridge::terminal_wire::write_output(stdout, &bytes, args.windows_console)?;
                },
                changed=input_acks.changed(),if input_acks_open=>{
                    if changed.is_ok() {
                        let ack=input_acks.borrow_and_update().clone();
                        if let Some(ack)=ack {write_frame(stdout,&mut reliable_output,&ack,args.windows_console)?;}
                    } else {input_acks_open=false;}
                },
                Some(error)=error_rx.recv()=>return Err(error),
                _=heartbeat.tick(),if output_available=>{ensure!(!args.reverse || last_input.elapsed()<Duration::from_secs(45),"Client heartbeat lost; closing reverse listener");write_frame(stdout,&mut reliable_output,&Frame::control(Kind::Heartbeat,0),args.windows_console)?;},
                Some(frame)=output_rx.recv(),if output_available=>{
                    if matches!(frame.kind,Kind::Closed|Kind::Error){channels.remove(&frame.id);}
                    write_frame(stdout,&mut reliable_output,&frame,args.windows_console)?;
                },
                accepted=async {listener.as_ref().unwrap().accept().await},if listener.is_some() && output_available=>{
                    let (stream,_)=accepted?;
                    if channels.len()>=args.max_connections {drop(stream);continue;}
                    let id=next_id;next_id=next_id.checked_add(1).context("Channel ID space exhausted")?;
                    start_channel(id,Some(stream),args.clone(),output_tx.clone(),&mut channels);
                    write_frame(stdout,&mut reliable_output,&Frame::control(Kind::Open,id),args.windows_console)?;
                },
                frame=input_rx.recv()=>{
                    let Some(frame)=frame else {
                        // The reader may drop input_tx before publishing its fatal error.
                        // Drain its result instead of racing EOF against error_rx.
                        if let Some(error)=error_rx.recv().await {return Err(error);}
                        break;
                    };
                    last_input=tokio::time::Instant::now();
                    let id=frame.id;
                    match frame.kind {
                        Kind::OutputAck=>{
                            ensure!(args.reliable_output,"Unexpected output acknowledgement");
                            reliable_output.as_mut().unwrap().ack(&frame.data,std::time::Instant::now())?;
                        },
                        Kind::Shutdown=>break,
                        Kind::Heartbeat=>{ensure!(args.reverse,"Unexpected client heartbeat");},
                        Kind::Open=>{
                            ensure!(!args.reverse,"Client cannot open channels in reverse mode");
                            ensure!(id>0&&!channels.contains_key(&id),"Invalid or duplicate channel ID");
                            if channels.len()>=args.max_connections {
                                write_frame(stdout,&mut reliable_output,&Frame::payload(Kind::Error,id,b"Connection limit reached".to_vec()),args.windows_console)?;
                                stdout.flush()?;continue;
                            }
                            start_channel(id,None,args.clone(),output_tx.clone(),&mut channels);
                        },
                        Kind::Opened=>{
                            ensure!(args.reverse,"Unexpected channel open confirmation");
                            if let Some(channel)=channels.get_mut(&id) {
                                let opened=channel.opened.take().context("Duplicate channel open confirmation")?;
                                let _=opened.send(());
                            }
                        },
                        Kind::Error=>{
                            ensure!(args.reverse,"Unexpected client channel error");
                            if let Some(channel)=channels.remove(&id) {channel.task.abort();let _=channel.task.await;}
                        },
                        Kind::Close=>{
                            if let Some(channel)=channels.remove(&id){channel.task.abort();let _=channel.task.await;}
                            write_frame(stdout,&mut reliable_output,&Frame::control(Kind::Closed,id),args.windows_console)?;
                        },
                        _=>if let Some(channel)=channels.get_mut(&id){match frame.kind {
                            Kind::Data=>{
                                ensure!(!channel.eof&&frame.data.len()<=args.frame_size,"Invalid TCP frame: channel={id} eof={} bytes={} limit={}",channel.eof,frame.data.len(),args.frame_size);
                                channel.input.try_send(Some(frame.data)).map_err(|error| anyhow::anyhow!("Remote upload queue rejected data: channel={id} capacity={} error={error}", channel.input.capacity()))?;
                            },
                            Kind::Credit=>{
                                ensure!(channel.credits.available_permits()<args.window,"Excess channel credits: channel={id} available={} window={}",channel.credits.available_permits(),args.window);
                                channel.credits.add_permits(1);
                            },
                            Kind::Eof=>{
                                ensure!(!channel.eof,"Duplicate EOF: channel={id}");channel.eof=true;channel.input.try_send(None).map_err(|error| anyhow::anyhow!("Remote upload queue rejected EOF: channel={id} error={error}"))?;
                            },
                            _=>bail!("Unexpected channel event"),
                        }}
                    }
                }
            }
        }
        Ok(())
    }.await;
    stdin_task.abort();
    for channel in channels.values() {
        channel.task.abort();
    }
    for (_, channel) in channels {
        let _ = channel.task.await;
    }
    if !args.windows_console {
        stdout.write_all(b"\x1b]482203;\x07")?;
    }
    diagnostics::event("helper stopped");
    stdout.flush()?;
    result
}
fn report_fatal(error: &anyhow::Error, stdout: &mut impl Write) -> Result<()> {
    diagnostics::event(&format!("fatal: {error:#}"));
    let report = format!(
        "{error:#}\nRecent remote events:\n{}",
        diagnostics::recent()
    );
    let mut end = report.len().min(6000);
    while !report.is_char_boundary(end) {
        end -= 1;
    }
    // Also handles failures before the ordinary output pipe was opened.
    stdout.write_all(b"\x1b]482203;\x07")?;
    guac_bridge::terminal_wire::write_output(
        stdout,
        &guac_bridge::terminal_wire::osc_bytes(
            guac_bridge::terminal_wire::ERROR_PREFIX,
            &report.as_bytes()[..end],
        ),
        true,
    )?;
    stdout.write_all(b"\x1b]482202;2;GBERR:END\x07\x1b]482203;\x07")?;
    stdout.flush()?;
    Ok(())
}

// Windows console output is ASCII OSC/Base64. WriteFile on CONOUT$ avoids the
// stdout text writer's UTF-16 conversion and buffering on every short envelope.
enum Output {
    Stdout(std::io::StdoutLock<'static>),
    #[cfg(windows)]
    Console(std::fs::File),
}
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Stdout(writer) => writer.write(bytes),
            #[cfg(windows)]
            Self::Console(writer) => writer.write(bytes),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Stdout(writer) => writer.flush(),
            #[cfg(windows)]
            Self::Console(writer) => writer.flush(),
        }
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        args.stdio,
        "Started automatically by native client; --stdio is required"
    );
    ensure!(
        if args.reverse {
            args.remote_host == "localhost" || args.remote_host.parse::<std::net::IpAddr>().is_ok()
        } else {
            ["127.0.0.1", "localhost", "::1"].contains(&args.remote_host.as_str())
        },
        "Target must be loopback"
    );
    ensure!(
        args.remote_port > 0
            && (1..=16).contains(&args.max_connections)
            && args.connect_timeout > 0,
        "Invalid port, limit or timeout"
    );
    ensure!(
        (1..=64).contains(&args.window)
            && [4096, 8192, 16384, 32768, 65536].contains(&args.frame_size),
        "Invalid transport sizes"
    );
    #[cfg(unix)]
    let cpu_start = if args.benchmark_control {
        Some(cpu_seconds())
    } else {
        None
    };
    let cpu_path = if args.benchmark_control {
        std::env::var_os("GUAC_BRIDGE_BENCH_CPU_FILE")
    } else {
        None
    };
    // Keep redirected console handles alive until fatal reporting is complete.
    // serve() returning must not close the process's current standard handles.
    #[cfg(windows)]
    let mut windows_terminal = None;
    let mut output = Output::Stdout(std::io::stdout().lock());
    let result = (|| -> Result<()> {
        #[cfg(windows)]
        if args.windows_console {
            windows_terminal = Some(WindowsTerminal::enter()?);
            output = Output::Console(windows_terminal.as_ref().unwrap().output.try_clone()?);
        }
        diagnostics::init(args.debug_log.as_deref())
            .context("Cannot initialize remote debug log")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(serve(Arc::new(args), &mut output));
        runtime.shutdown_timeout(Duration::from_millis(100));
        result
    })();
    if let Err(error) = &result {
        let _ = report_fatal(error, &mut output);
    }
    diagnostics::shutdown();
    drop(output);
    #[cfg(windows)]
    drop(windows_terminal);
    #[cfg(unix)]
    if let (Some(start), Some(path)) = (cpu_start, cpu_path) {
        let _ = std::fs::write(path, format!("{}", cpu_seconds() - start));
    }
    #[cfg(not(unix))]
    let _ = cpu_path;
    result
}

#[cfg(unix)]
fn cpu_seconds() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return 0.0;
    }
    let usage = unsafe { usage.assume_init() };
    usage.ru_utime.tv_sec as f64
        + usage.ru_utime.tv_usec as f64 / 1e6
        + usage.ru_stime.tv_sec as f64
        + usage.ru_stime.tv_usec as f64 / 1e6
}

#[cfg(windows)]
struct WindowsTerminal {
    input: std::fs::File,
    output: std::fs::File,
    input_mode: u32,
    output_mode: u32,
    standard_input: windows_sys::Win32::Foundation::HANDLE,
    standard_output: windows_sys::Win32::Foundation::HANDLE,
}
#[cfg(windows)]
impl WindowsTerminal {
    fn enter() -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Console::*;
        let input = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONIN$")?;
        let output = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONOUT$")?;
        let (mut input_mode, mut output_mode) = (0, 0);
        let (standard_input, standard_output);
        unsafe {
            standard_input = GetStdHandle(STD_INPUT_HANDLE);
            standard_output = GetStdHandle(STD_OUTPUT_HANDLE);
            ensure!(
                GetConsoleMode(input.as_raw_handle(), &mut input_mode) != 0
                    && GetConsoleMode(output.as_raw_handle(), &mut output_mode) != 0,
                "Cannot read Windows console modes"
            );
            ensure!(
                SetConsoleMode(input.as_raw_handle(), ENABLE_EXTENDED_FLAGS) != 0
                    && SetConsoleMode(
                        output.as_raw_handle(),
                        output_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                    ) != 0,
                "Cannot configure Windows console"
            );
            SetStdHandle(STD_INPUT_HANDLE, input.as_raw_handle());
            SetStdHandle(STD_OUTPUT_HANDLE, output.as_raw_handle());
        }
        Ok(Self {
            input,
            output,
            input_mode,
            output_mode,
            standard_input,
            standard_output,
        })
    }
}
#[cfg(windows)]
impl Drop for WindowsTerminal {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Console::{
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode, SetStdHandle,
        };
        unsafe {
            SetConsoleMode(self.input.as_raw_handle(), self.input_mode);
            SetConsoleMode(self.output.as_raw_handle(), self.output_mode);
            SetStdHandle(STD_INPUT_HANDLE, self.standard_input);
            SetStdHandle(STD_OUTPUT_HANDLE, self.standard_output);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn reverse_listener_stays_open_until_client_heartbeat_expires() -> Result<()> {
    use tokio::time::{sleep, timeout};

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let mut args = Args::parse_from(["agent", "--stdio", "--reverse"]);
    args.remote_port = addr.port();
    let (mut client, stdin) = tokio::io::duplex(1024);
    let agent = tokio::spawn(async move {
        relay(Arc::new(args), Some(listener), stdin, &mut std::io::sink()).await
    });

    // A real framed heartbeat at 36s must keep the listener alive through
    // the 80s check, beyond the original 45s deadline. Keep stdin open.
    sleep(Duration::from_secs(36)).await;
    let frame = guac_bridge::encode_plain(&Frame::control(Kind::Heartbeat, 0))?;
    client
        .write_all(&guac_bridge::reliable::record(1, &frame)?)
        .await?;
    sleep(Duration::from_secs(45)).await;
    assert!(!agent.is_finished());
    assert_eq!(
        std::net::TcpListener::bind(addr).unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse
    );

    let error = timeout(Duration::from_secs(10), agent).await??.unwrap_err();
    assert!(error.to_string().contains("Client heartbeat lost"));
    let _rebound = TcpListener::bind(addr).await?;
    Ok(())
}
