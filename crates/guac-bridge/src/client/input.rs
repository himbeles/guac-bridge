//! Terminal input, gateway flow control and reliable helper delivery.
use super::{Gateway, Input, Transport, fortigate};
use crate::{Frame, Kind, instruction};
use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, time::timeout};
use tokio_tungstenite::tungstenite::Message;

impl Transport {
    pub(super) async fn guacamole_send(&self, args: &[&str]) -> Result<()> {
        self.out
            .send(Message::Text(instruction(args).into()))
            .await
            .map_err(|_| anyhow!("WebSocket writer stopped"))
    }

    pub(super) async fn terminal_input(&self, args: &[&str]) -> Result<()> {
        timeout(self.timeout(), self.slots.acquire())
            .await??
            .forget();
        self.pending.lock().unwrap().push_back(Instant::now());
        self.guacamole_send(args).await
    }

    pub(super) async fn drain(&self) -> Result<()> {
        if self.args.gateway == Gateway::Guacamole {
            let permits = self.slots.acquire_many(self.args.input_window as u32);
            drop(timeout(self.timeout(), permits).await??);
        }
        Ok(())
    }

    async fn raw_input(&self, bytes: &[u8], chunk: usize) -> Result<()> {
        for part in bytes.chunks(chunk) {
            if self.args.gateway == Gateway::Fortigate {
                // hterm has no gateway delivery ACK. Only the helper can confirm receipt.
                let value = std::str::from_utf8(part)
                    .context("FortiGate Windows carrier requires printable input")?;
                timeout(
                    self.timeout(),
                    self.out.send(fortigate::instruction("str", value)),
                )
                .await??;
            } else {
                self.terminal_input(&["blob", "0", &B64.encode(part)])
                    .await?;
            }
        }
        Ok(())
    }

    async fn write_packet(&self, packet: &[u8]) -> Result<()> {
        if self.windows() {
            let mut wire = B64.encode(packet).into_bytes();
            wire.push(b'\r');
            self.raw_input(&wire, self.args.input_chunk).await
        } else {
            self.raw_input(packet, self.args.input_chunk).await
        }
    }

    async fn retry_due(&self) -> Result<()> {
        let (packets, warning) = {
            let mut sender = self.reliable.lock().unwrap();
            let now = Instant::now();
            (sender.due(now)?, sender.warning(now))
        };
        report(warning);
        for packet in packets {
            self.write_packet(&packet).await?;
        }
        Ok(())
    }

    async fn wait_for_ack(&self) -> Result<()> {
        tokio::select! {
            _ = self.changed.notified() => (),
            _ = tokio::time::sleep(Duration::from_millis(25)) => (),
        }
        self.retry_due().await
    }

    async fn reliable_send(&self, bytes: &[u8]) -> Result<()> {
        for part in bytes.chunks(crate::reliable::CHUNK) {
            loop {
                let packet = self.reliable.lock().unwrap().queue(part, Instant::now())?;
                if let Some(packet) = packet {
                    self.write_packet(&packet).await?;
                    break;
                }
                self.wait_for_ack().await?;
            }
        }
        Ok(())
    }

    pub(super) async fn send_input(
        self: Arc<Self>,
        mut input: mpsc::Receiver<Input>,
    ) -> Result<()> {
        let mut tick = tokio::time::interval(Duration::from_millis(25));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pending = None;
        loop {
            let message = if let Some(message) = pending.take() {
                message
            } else {
                tokio::select! {
                    message = input.recv() => message.context("Helper input stopped")?,
                    _ = tick.tick(), if !self.reliable.lock().unwrap().idle() => {
                        self.retry_due().await?;
                        continue;
                    }
                }
            };
            let (bytes, chunk, done) = match message {
                Input::Raw(bytes) => (bytes, 3072, None),
                Input::Upload(bytes, done) => {
                    let chunk = if self.windows() {
                        self.args.input_chunk
                    } else {
                        crate::deploy::UPLOAD_INPUT_CHUNK
                    };
                    (bytes, chunk, Some(done))
                }
                Input::Event(frame) => {
                    let batch = coalesce(frame, &mut input, &mut pending)?;
                    self.reliable_send(&batch).await?;
                    continue;
                }
                Input::Shutdown(done) => {
                    while !self.reliable.lock().unwrap().idle() {
                        self.wait_for_ack().await?;
                    }
                    let frame = Frame::control(Kind::Shutdown, 0);
                    crate::diagnostics::frame("tx", &frame);
                    self.reliable_send(&crate::encode_plain(&frame)?).await?;
                    report(self.reliable.lock().unwrap().final_warning(Instant::now()));
                    self.drain().await?;
                    let _ = done.send(());
                    return Ok(());
                }
            };
            self.raw_input(&bytes, chunk).await.context("Gateway terminal input stopped progressing; increase --connect-timeout for a slow link")?;
            if let Some(done) = done {
                self.drain()
                    .await
                    .context("Guacamole did not acknowledge terminal input")?;
                let _ = done.send(());
            }
        }
    }
}

fn report(warning: Option<String>) {
    if let Some(warning) = warning {
        crate::diagnostics::event(&warning);
        eprintln!("{warning}");
    }
}

// Only combine events already queued. Waiting to fill a record adds latency to interactive traffic.
fn coalesce(
    frame: Frame,
    input: &mut mpsc::Receiver<Input>,
    pending: &mut Option<Input>,
) -> Result<Vec<u8>> {
    crate::diagnostics::frame("tx", &frame);
    let mut bytes = crate::encode_plain(&frame)?;
    while bytes.len() < crate::reliable::CHUNK {
        let Ok(next) = input.try_recv() else { break };
        if let Input::Event(frame) = &next {
            let extra = crate::encode_plain(frame)?;
            if bytes.len() + extra.len() <= crate::reliable::CHUNK {
                crate::diagnostics::frame("tx", frame);
                bytes.extend_from_slice(&extra);
                continue;
            }
        }
        *pending = Some(next);
        break;
    }
    Ok(bytes)
}
