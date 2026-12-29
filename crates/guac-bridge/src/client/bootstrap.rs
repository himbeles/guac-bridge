//! Helper preparation, cache checks and console-safe upload.
use super::{Gateway, Input, Transport};
use crate::{console, deploy};
use anyhow::{Context, Result, bail, ensure};
use std::time::Duration;
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const UPLOADING: &str = "uploading bundled helper";
const WAITING: &str = "waiting for remote upload block acknowledgement";

impl Transport {
    pub(super) async fn bootstrap(&self, mut replies: mpsc::Receiver<String>) -> Result<()> {
        let args = &self.args;
        timeout(self.timeout(), self.synced.notified()).await?;
        tokio::time::sleep(Duration::from_secs_f64(args.startup_delay)).await;
        if args.gateway == Gateway::Guacamole {
            self.terminal_input(&["pipe", "0", "text/plain", "STDIN"])
                .await?;
            self.drain().await?;
        }

        if !args.benchmark_control {
            let platform = if self.windows() { "Windows" } else { "Linux" };
            eprintln!("Remote helper platform: {platform} x86-64");
        }
        if self.windows() {
            *self.phase.lock().unwrap() = "configuring Windows SSH console; check PowerShell availability and application policy";
        }
        self.input
            .send(Input::Raw(deploy::prepare(args, &self.nonce)?))
            .await?;
        let prepared = timeout(self.timeout(), replies.recv())
            .await?
            .context("Terminal preparation closed")?;
        ensure!(
            prepared == "PREPARED",
            "Unexpected terminal preparation response"
        );

        *self.phase.lock().unwrap() = "checking server helper cache";
        if !args.benchmark_control {
            eprintln!("Checking server helper…");
        }
        if !self.windows() {
            self.input
                .send(Input::Raw(deploy::linux_command(args, &self.nonce)?))
                .await?;
        }
        if args.server_command.is_none() {
            let reply = timeout(self.timeout(), replies.recv())
                .await?
                .context("Helper bootstrap closed")?;
            match reply.as_str() {
                "UPLOAD" => self.upload(&mut replies).await?,
                "CACHED" => {
                    if !args.benchmark_control {
                        eprintln!("Using cached helper");
                    }
                }
                _ => bail!("Unexpected helper cache response"),
            }
        }
        timeout(self.timeout(), self.ready.notified()).await?;
        Ok(())
    }

    async fn upload(&self, replies: &mut mpsc::Receiver<String>) -> Result<()> {
        let args = &self.args;
        *self.phase.lock().unwrap() = UPLOADING;
        let agent = deploy::agent(args)?;
        let total = deploy::encoded_len(agent);
        if !args.benchmark_control {
            eprintln!(
                "Uploading bundled helper ({} KiB)…",
                agent.len().div_ceil(1024)
            );
        }
        let mut progress = console::UploadProgress::new(!args.benchmark_control);
        let block = if self.windows() {
            args.input_chunk * args.input_window
        } else {
            args.upload_batch_size as usize
        };
        let mut sent = 0;
        for (index, part) in deploy::upload_blocks(agent, block).enumerate() {
            sent += part.len();
            let (done, receipt) = oneshot::channel();
            self.input.send(Input::Upload(part, done)).await?;
            receipt.await.context("Helper upload sender stopped")?;
            if !self.windows() {
                // A gateway ACK cannot confirm that the Linux shell decoded this block.
                let number = index + 1;
                self.advance(UPLOADING, WAITING);
                let reply = timeout(self.timeout(), replies.recv()).await.with_context(|| format!(
                    "Remote shell did not acknowledge helper upload block {number} ({sent} / {total} encoded bytes sent); try --upload-batch-size 12288 (or 3072) and --input-window 4 (or 2)"
                ))?.context("Helper bootstrap closed during upload")?;
                ensure!(
                    reply == format!("CHUNK:{number}"),
                    "Unexpected remote upload acknowledgement for block {number}: {reply}"
                );
                self.advance(WAITING, UPLOADING);
            }
            progress.update(sent * 100 / total);
        }
        self.advance(UPLOADING, "waiting for server to finish helper upload");
        Ok(())
    }

    // VERIFY or STARTING can arrive before the last local send completes.
    fn advance(&self, from: &str, to: &'static str) {
        let mut phase = self.phase.lock().unwrap();
        if *phase == from {
            *phase = to;
        }
    }

    pub(super) fn bootstrap_bytes(
        &self,
        buffer: &mut Vec<u8>,
        data: &[u8],
        replies: &mpsc::Sender<String>,
    ) -> Result<()> {
        buffer.extend(data);
        ensure!(buffer.len() < 4096, "Bootstrap output exceeds limit");
        while let Some(n) = buffer.iter().position(|b| *b == b'\n') {
            let line = String::from_utf8(buffer.drain(..=n).collect())?;
            let Some(reply) = line
                .trim()
                .strip_prefix(&self.nonce)
                .and_then(|line| line.strip_prefix(':'))
            else {
                continue;
            };
            if let Some(message) = reply.strip_prefix("ERROR:") {
                let lower = message.to_ascii_lowercase();
                if lower.contains("checksum")
                    || lower.contains("decode")
                    || lower.contains("upload")
                {
                    bail!(
                        "Server helper bootstrap failed: {message}. Possible upload corruption or stalled input; reduce --input-window to 4 or 2; on Linux also try --upload-batch-size 12288 or 3072"
                    );
                }
                bail!("Server helper bootstrap failed: {message}");
            }
            if let Some(path) = reply.strip_prefix("LOCATION:") {
                if !self.args.benchmark_control {
                    eprintln!("Server helper cache: {path}");
                }
            } else if reply == "VERIFY" {
                console::complete_upload();
                *self.phase.lock().unwrap() = "verifying helper checksum";
                if !self.args.benchmark_control {
                    eprintln!("Verifying helper checksum…");
                }
            } else if reply == "STARTING" {
                console::finish_progress();
                *self.phase.lock().unwrap() = "starting server helper";
                if !self.args.benchmark_control {
                    eprintln!("Starting server helper…");
                }
            } else {
                replies.try_send(reply.to_owned())?;
            }
        }
        Ok(())
    }
}
