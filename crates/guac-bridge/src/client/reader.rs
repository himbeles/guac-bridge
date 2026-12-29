//! Decode gateway traffic without blocking helper acknowledgements on TCP writers.
use super::{Gateway, Incoming, Input, Transport, fortigate, guacamole};
use crate::{Decoder, Frame, Kind, Parser, terminal_wire};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use futures_util::{StreamExt, stream::SplitStream};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

struct Reader<'a> {
    transport: &'a Transport,
    incoming: mpsc::Sender<Incoming>,
    replies: mpsc::Sender<String>,
    decoder: Decoder,
    boot_buffer: Vec<u8>,
    boot_stream: Option<String>,
    output_stream: Option<String>,
    remote_error: Vec<u8>,
    pipe_ended: Option<Instant>,
    heartbeat: Instant,
}

impl Transport {
    pub(super) async fn read(
        self: Arc<Self>,
        mut stream: SplitStream<guacamole::Socket>,
        incoming: mpsc::Sender<Incoming>,
        replies: mpsc::Sender<String>,
    ) -> Result<()> {
        let mut reader = Reader {
            transport: &self,
            incoming,
            replies,
            decoder: Decoder::default(),
            boot_buffer: Vec::new(),
            boot_stream: None,
            output_stream: None,
            remote_error: Vec::new(),
            pipe_ended: None,
            heartbeat: Instant::now(),
        };
        let mut parser = Parser::default();
        let mut fortigate = fortigate::Decoder::default();
        let mut records = crate::reliable::Receiver::default();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            let message = tokio::select! {
                _ = tick.tick() => {
                    reader.check_progress()?;
                    continue;
                }
                message = stream.next() => message.context("Gateway terminal closed")?,
            }
            .map_err(|_| anyhow!("WebSocket read failed"))?;
            match message {
                Message::Ping(bytes) => self.out.send(Message::Pong(bytes)).await?,
                Message::Close(reason) => match self.args.gateway {
                    Gateway::Fortigate => bail!("FortiGate terminal closed"),
                    Gateway::Guacamole => bail!("Guacamole WebSocket closed: {reason:?}"),
                },
                Message::Text(text) if self.args.gateway == Gateway::Guacamole => {
                    for values in parser.feed(&text)? {
                        reader.guacamole(&values).await?;
                    }
                }
                Message::Text(_) | Message::Binary(_)
                    if self.args.gateway == Gateway::Fortigate =>
                {
                    self.synced.notify_one();
                    for event in fortigate.feed(&message.into_data())? {
                        reader.fortigate(event, &mut records)?;
                    }
                    if let Some(ack) = records.take_ack() {
                        // Replay recovers a dropped output ACK. Waiting here would block input ACKs.
                        let event = Input::Event(Frame::payload(Kind::OutputAck, 0, ack.encode()));
                        if self.input.try_send(event).is_err() && self.input.is_closed() {
                            bail!("Helper input stopped");
                        }
                    }
                }
                _ => (),
            }
        }
    }

    fn input_ack(&self, data: &[u8]) -> Result<()> {
        self.reliable.lock().unwrap().ack(data, Instant::now())?;
        self.changed.notify_one();
        Ok(())
    }

    fn helper_ready(&self, frame: Frame) -> Result<()> {
        ensure!(frame.id == 0, "Invalid helper ready frame");
        let meta: serde_json::Value = serde_json::from_slice(&frame.data)?;
        ensure!(
            meta["package_version"] == env!("CARGO_PKG_VERSION"),
            "Bundled helper version does not match client"
        );
        ensure!(
            meta["window"] == self.args.window && meta["frame_size"] == self.args.frame_size,
            "Helper transport settings do not match"
        );
        ensure!(
            meta["input_protocol"] == "reliable-v1",
            "Helper must support reliable-v1 input; rebuild client and helper from the same release"
        );
        if self.args.gateway == Gateway::Fortigate {
            ensure!(
                meta["output_protocol"] == "reliable-v1",
                "FortiGate requires reliable helper output"
            );
        }
        ensure!(
            meta["reverse"].as_bool().unwrap_or(false) == self.args.reverse,
            "Helper forwarding direction does not match client"
        );
        if self.args.reverse {
            ensure!(
                meta["listen"] == self.args.listening_endpoint(),
                "Helper listener does not match requested endpoint"
            );
        }
        self.started.store(true, Ordering::Relaxed);
        self.ready.notify_one();

        Ok(())
    }

    fn accept(&self, frame: Frame, incoming: &mpsc::Sender<Incoming>) -> Result<()> {
        crate::diagnostics::frame("rx", &frame);
        match frame.kind {
            Kind::Ready => self.helper_ready(frame)?,
            Kind::Open => {
                ensure!(
                    self.args.reverse && self.started.load(Ordering::Relaxed),
                    "Unexpected helper-initiated connection"
                );
                if let Some(channel) = self.register_channel(frame.id)? {
                    incoming.try_send(channel)?;
                } else {
                    self.input.try_send(Input::Event(Frame::payload(
                        Kind::Error,
                        frame.id,
                        b"Connection limit reached".to_vec(),
                    )))?;
                }
            }
            Kind::Heartbeat => (),
            Kind::InputAck => self.input_ack(&frame.data)?,
            Kind::Credit => {
                if let Some(channel) = self.channels.lock().unwrap().get(&frame.id) {
                    ensure!(
                        channel.credits.available_permits() < self.args.window,
                        "Excess channel credits"
                    );
                    channel.credits.add_permits(1);
                }
            }
            _ => {
                ensure!(
                    frame.kind != Kind::Data || frame.data.len() <= self.args.frame_size as usize,
                    "TCP frame exceeds limit"
                );
                if let Some(channel) = self.channels.lock().unwrap().get(&frame.id) {
                    let id = frame.id;
                    channel.queue.try_send(frame).map_err(|error| anyhow!("Local download queue rejected frame: channel={id} capacity={} error={error}", channel.queue.capacity()))?;
                }
            }
        }

        Ok(())
    }
}

impl Reader<'_> {
    fn check_progress(&self) -> Result<()> {
        let transport = self.transport;
        let started = transport.started.load(Ordering::Relaxed);
        ensure!(
            self.pipe_ended
                .is_none_or(|time| time.elapsed() <= Duration::from_secs(2)),
            "Remote helper output pipe closed; helper exited without a fatal report. Check --server-debug-log"
        );
        ensure!(
            !started || self.heartbeat.elapsed() < Duration::from_secs(45),
            "Remote helper heartbeat lost"
        );
        let expired = transport
            .pending
            .lock()
            .unwrap()
            .front()
            .is_some_and(|time| time.elapsed() > transport.timeout());
        ensure!(
            !expired,
            "Guacamole input acknowledgement timed out while {}",
            if started {
                "forwarding data"
            } else {
                *transport.phase.lock().unwrap()
            }
        );
        Ok(())
    }

    fn frames(&mut self, frames: Vec<Frame>) -> Result<()> {
        if !frames.is_empty() {
            self.heartbeat = Instant::now();
        }
        for frame in frames {
            self.transport.accept(frame, &self.incoming)?;
        }
        Ok(())
    }

    fn bootstrap(&mut self, data: &[u8]) -> Result<()> {
        self.transport
            .bootstrap_bytes(&mut self.boot_buffer, data, &self.replies)
    }

    fn output(&mut self, data: &[u8]) -> Result<()> {
        let frames = self
            .decoder
            .feed(data)
            .with_context(|| format!("Helper output decode failed: {}", self.decoder.status()))?;
        self.frames(frames)
    }

    fn fatal_bytes(&mut self, data: &[u8]) -> Result<()> {
        ensure!(
            self.remote_error.len() + data.len() <= 8192,
            "Remote helper fatal report exceeds limit"
        );
        self.remote_error.extend_from_slice(data);
        Ok(())
    }

    fn fatal(&self) -> anyhow::Error {
        let report = String::from_utf8_lossy(&self.remote_error);
        crate::diagnostics::event(&format!("remote fatal: {report}"));
        anyhow!("Remote helper failed: {}", report.escape_debug())
    }

    fn fortigate(
        &mut self,
        event: fortigate::Output,
        records: &mut crate::reliable::Receiver,
    ) -> Result<()> {
        use fortigate::Output;
        match event {
            Output::Bootstrap(data) => self.bootstrap(&data)?,
            Output::Data(data) => {
                let frames = records
                    .feed(&data, &mut self.decoder)
                    .context("Reliable helper output decode failed")?;
                self.frames(frames)?;
            }
            Output::InputAck(data) => self.transport.input_ack(&data)?,
            Output::Corrupt => records.reject_armor(),
            Output::Legacy => bail!("FortiGate requires the matching helper with reliable output"),
            Output::Fatal(data) => self.fatal_bytes(&data)?,
            Output::FatalEnd => return Err(self.fatal()),
        }
        Ok(())
    }

    fn open_pipe(&mut self, stream: &str, name: &str) -> Result<bool> {
        if name == "GBERR:END" {
            return Err(self.fatal());
        } else if let Some(value) = name.strip_prefix(terminal_wire::ERROR_PREFIX) {
            self.pipe_ended = Some(Instant::now());
            self.fatal_bytes(&B64.decode(value)?)?;
        } else if self.transport.windows()
            && let Some(value) = name.strip_prefix(terminal_wire::BOOT_PREFIX)
        {
            self.bootstrap(&B64.decode(value)?)?;
        } else if self.transport.windows()
            && let Some(value) = name.strip_prefix(terminal_wire::OSC_PREFIX)
        {
            self.output(&B64.decode(value)?)?;
        } else if name == "BOOT" && self.boot_stream.is_none() {
            self.boot_stream = Some(stream.to_owned());
        } else if name == terminal_wire::OUTPUT_STREAM && self.output_stream.is_none() {
            self.output_stream = Some(stream.to_owned());
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    async fn guacamole(&mut self, values: &[String]) -> Result<()> {
        let transport = self.transport;
        let Some(op) = values.first() else {
            return Ok(());
        };
        let stream = values.get(1);
        match op.as_str() {
            "sync" => {
                transport
                    .guacamole_send(&["sync", stream.context("Invalid sync")?])
                    .await?;
                transport.synced.notify_one();
                return Ok(());
            }
            "ack" if stream.is_some_and(|s| s == "0") => {
                ensure!(
                    values.get(3).is_some_and(|s| s == "0"),
                    "Guacamole rejected terminal input"
                );
                ensure!(
                    transport.pending.lock().unwrap().pop_front().is_some(),
                    "Unexpected input ACK"
                );
                transport.slots.add_permits(1);
                return Ok(());
            }
            "pipe" => {
                let name = values.get(3).context("Invalid pipe")?;
                if !self.open_pipe(&values[1], name)? {
                    return transport
                        .guacamole_send(&["ack", &values[1], "Unsupported", "256"])
                        .await;
                }
            }
            "blob" if stream == self.boot_stream.as_ref() => {
                self.bootstrap(&B64.decode(values.get(2).context("Invalid bootstrap blob")?)?)?;
            }
            "blob" if stream == self.output_stream.as_ref() => {
                self.output(&B64.decode(values.get(2).context("Invalid blob")?)?)?;
            }
            "end" if stream == self.boot_stream.as_ref() => {
                self.boot_stream = None;
                return Ok(());
            }
            "end" if stream == self.output_stream.as_ref() => {
                if !transport.windows() {
                    self.pipe_ended = Some(Instant::now());
                }
                self.output_stream = None;
                return Ok(());
            }
            "error" | "disconnect" => bail!("Guacamole disconnected or reported a terminal error"),
            "img" | "file" | "audio" | "video" | "body" if stream.is_some() => {
                return transport
                    .guacamole_send(&["ack", &values[1], "Not needed", "256"])
                    .await;
            }
            _ => return Ok(()),
        }
        transport
            .guacamole_send(&["ack", &values[1], "OK", "0"])
            .await
    }
}
