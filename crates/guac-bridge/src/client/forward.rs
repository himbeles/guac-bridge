//! Local TCP listener and the lifetime of each multiplexed connection.
use super::{BridgeOptions, Channel, Frame, Incoming, Input, Kind, Transport};
use crate::usage::Usage;
use anyhow::{Result, anyhow, bail, ensure};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};

pub(super) async fn bind(args: &BridgeOptions) -> Result<Option<TcpListener>> {
    if args.reverse {
        return Ok(None);
    }
    let listen_addr = args.listen_addr(args.port());
    let listener = TcpListener::bind(listen_addr).await.map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::AddrInUse {
            "the port is already in use or reserved; choose another --port or stop the process using it"
        } else {
            "check that --host is a local address and the port is available"
        };
        anyhow::Error::new(error).context(format!("Cannot listen on {listen_addr}: {hint}"))
    })?;
    Ok(Some(listener))
}

impl Transport {
    pub(super) fn register_channel(&self, id: u32) -> Result<Option<Incoming>> {
        let mut channels = self.channels.lock().unwrap();
        ensure!(!channels.contains_key(&id), "Duplicate reverse channel ID");
        if channels.len() >= self.args.max_connections {
            return Ok(None);
        }
        let (queue, rx) = mpsc::channel(self.args.window + 4);
        let credits = Arc::new(Semaphore::new(self.args.window));
        channels.insert(
            id,
            Channel {
                queue,
                credits: credits.clone(),
            },
        );
        Ok(Some((id, rx, credits)))
    }

    pub(super) async fn forward(
        self: &Arc<Self>,
        listener: Option<TcpListener>,
        mut incoming: mpsc::Receiver<Incoming>,
        usage: Arc<Usage>,
        control: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        tokio::pin!(control);
        let mut connections = JoinSet::new();
        let mut next_id = 0u32;
        let mut liveness = tokio::time::interval(Duration::from_secs(10));
        let result = loop {
            let (channel, stream) = tokio::select! {
                result = &mut control => break result,
                _ = liveness.tick(), if self.args.reverse => {
                    self.input.send(Input::Event(Frame::control(Kind::Heartbeat, 0))).await?;
                    continue;
                }
                Some(channel) = incoming.recv(), if self.args.reverse => (channel, None),
                accepted = async { listener.as_ref().unwrap().accept().await }, if listener.is_some() => {
                    let (stream, _) = accepted?;
                    let id = next_id.checked_add(1).ok_or_else(|| anyhow!("Channel ID space exhausted; restart bridge"))?;
                    let Some(channel) = self.register_channel(id)? else { continue };
                    next_id = id;
                    (channel, Some(stream))
                }
                Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            };
            let transport = self.clone();
            let usage = usage.clone();
            connections.spawn(async move {
                let id = channel.0;
                let result = transport.channel(stream, channel, usage).await;
                transport.channels.lock().unwrap().remove(&id);
                if let Err(error) = result {
                    let message = format!("TCP channel {id}: {error:#}");
                    if transport.args.reverse {
                        crate::diagnostics::event(&format!("Reverse {message}"));
                    } else {
                        crate::diagnostics::event(&message);
                        eprintln!("{message}");
                    }
                }
            });
        };
        drop(listener);
        connections.shutdown().await;
        result
    }

    async fn channel(
        &self,
        stream: Option<TcpStream>,
        (id, mut queue, credits): Incoming,
        usage: Arc<Usage>,
    ) -> Result<()> {
        let args = &self.args;
        let input = &self.input;
        let stream = match stream {
            Some(stream) => stream,
            None => {
                let target = args.listen_addr(args.port());
                match timeout(self.timeout(), TcpStream::connect(target)).await {
                    Ok(Ok(stream)) => stream,
                    error => {
                        let message = format!("Client service connection failed: {error:?}");
                        input
                            .send(Input::Event(Frame::payload(
                                Kind::Error,
                                id,
                                message.into_bytes(),
                            )))
                            .await?;
                        return Ok(());
                    }
                }
            }
        };
        stream.set_nodelay(true)?;
        if args.reverse {
            input
                .send(Input::Event(Frame::control(Kind::Opened, id)))
                .await?;
        }
        let _connection = usage.connection();
        let (mut reader, mut writer) = stream.into_split();
        let mut remote_closed = false;
        let result: Result<()> = async {
            if !args.reverse {
                input
                    .send(Input::Event(Frame::control(Kind::Open, id)))
                    .await?;
                let opened = timeout(self.timeout(), queue.recv())
                    .await?
                    .ok_or_else(|| anyhow!("Channel ended before open"))?;
                ensure!(
                    opened.kind == Kind::Opened,
                    "Remote target refused the TCP connection: {}",
                    String::from_utf8_lossy(&opened.data[..opened.data.len().min(1024)])
                        .escape_debug()
                );
            }
            let upload = async {
                let mut buffer = vec![0; args.frame_size as usize];
                loop {
                    let permit = credits.acquire().await?;
                    let n = reader.read(&mut buffer).await?;
                    if n == 0 {
                        drop(permit);
                        input
                            .send(Input::Event(Frame::control(Kind::Eof, id)))
                            .await?;
                        return Ok::<(), anyhow::Error>(());
                    }
                    permit.forget();
                    usage.transferred(true, n);
                    input
                        .send(Input::Event(Frame::payload(
                            Kind::Data,
                            id,
                            buffer[..n].to_vec(),
                        )))
                        .await?;
                }
            };
            let download = async {
                while let Some(frame) = queue.recv().await {
                    match frame.kind {
                        Kind::Data => {
                            writer.write_all(&frame.data).await?;
                            usage.transferred(false, frame.data.len());
                            input
                                .send(Input::Event(Frame::control(Kind::Credit, id)))
                                .await?;
                        }
                        Kind::Eof | Kind::Closed => {
                            remote_closed = frame.kind == Kind::Closed;
                            writer.shutdown().await?;
                            return Ok::<(), anyhow::Error>(());
                        }
                        Kind::Error => {
                            remote_closed = true;
                            bail!(
                                "Remote target connection failed: {}",
                                String::from_utf8_lossy(&frame.data[..frame.data.len().min(1024)])
                                    .escape_debug()
                            );
                        }
                        _ => bail!("Unexpected TCP event"),
                    }
                }
                bail!("Bridge disconnected during TCP transfer")
            };
            tokio::try_join!(upload, download)?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = socket2::SockRef::from(writer.as_ref()).set_linger(Some(Duration::ZERO));
        }
        if !remote_closed {
            let cleanup = async {
                // On a clean half-close, wait for the helper to flush queued data
                // and confirm Closed. A premature Close would abort its writer.
                if result.is_err() {
                    input
                        .send(Input::Event(Frame::control(Kind::Close, id)))
                        .await?;
                }
                while let Some(frame) = queue.recv().await {
                    if matches!(frame.kind, Kind::Closed | Kind::Error) {
                        return Ok::<(), anyhow::Error>(());
                    }
                }
                bail!("No channel close confirmation")
            };
            if !matches!(
                tokio::time::timeout(Duration::from_secs(5), cleanup).await,
                Ok(Ok(()))
            ) {
                bail!("Channel close timed out");
            }
        }
        result
    }
}
