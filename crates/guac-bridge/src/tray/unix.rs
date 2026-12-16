//! The companion owns the tray on macOS and Linux. A private datagram socket
//! carries only show/quit, never credentials or bridge control messages.
use crate::{background::directory, desktop::sibling};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::{fs::FileTypeExt, net::UnixDatagram, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn graphical_session() -> bool {
    cfg!(target_os = "macos")
        || ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|s| !s.is_empty()))
}

fn lock_file() -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory()?.join("manager.lock"))?)
}

fn notify(command: &[u8]) -> Result<bool> {
    let path = directory()?.join("manager.sock");
    if !path.exists() {
        return Ok(false);
    }
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    match socket.send_to(command, path) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn run(background: bool) -> Result<()> {
    let executable = sibling("guac-bridge-ui")?;
    if background && (!executable.is_file() || !graphical_session()) {
        return Ok(());
    }
    ensure!(
        executable.is_file(),
        "Install guac-bridge-ui alongside guac-bridge, or build both with cargo xtask desktop."
    );
    ensure!(
        graphical_session(),
        "A Wayland or X11 desktop session is required to open Guac Bridge."
    );
    if background {
        if matches!(
            lock_file()?.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ) {
            return Ok(());
        }
    } else if notify(b"show")? {
        return Ok(());
    }

    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory()?.join("manager.log"))?;
    let mut command = Command::new(executable);
    if background {
        command.arg("--background");
    }
    let mut child = command
        .env_remove("GUAC_BRIDGE_PASSWORD")
        .env_remove("GUAC_BRIDGE_SERVER_PASSWORD")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .context("Cannot start guac-bridge-ui")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub(super) fn shutdown() -> Result<()> {
    let lock = lock_file()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut sent = false;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            Err(std::fs::TryLockError::WouldBlock) => {}
        }
        ensure!(
            Instant::now() < deadline,
            "The manager did not exit. Close it and retry."
        );
        // The socket exists before GPUI finishes opening a window. Retry only
        // until the datagram is queued, then wait for the host to drop its lock.
        if !sent {
            sent = notify(b"quit")?;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub enum ManagerRequest {
    Show,
    Quit,
}

pub struct ManagerHost {
    _lock: File,
    socket: UnixDatagram,
    path: PathBuf,
}

impl ManagerHost {
    /// Race the automatic and explicit launches under one per-user lock.
    pub fn claim(background: bool) -> Result<Option<Self>> {
        ensure!(graphical_session(), "A desktop session is required.");
        let lock = lock_file()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
                Err(std::fs::TryLockError::WouldBlock) if background || notify(b"show")? => {
                    return Ok(None);
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
            }
            if Instant::now() >= deadline {
                bail!("The running bridge manager is not responding.");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let path = directory()?.join("manager.sock");
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
            fs::remove_file(&path)?;
        }
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Some(Self {
            _lock: lock,
            socket,
            path,
        }))
    }

    pub fn next_request(&self) -> Result<Option<ManagerRequest>> {
        let mut buf = [0; 8];
        match self.socket.recv(&mut buf) {
            Ok(n) => Ok(match &buf[..n] {
                b"show" => Some(ManagerRequest::Show),
                b"quit" => Some(ManagerRequest::Quit),
                _ => None,
            }),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

impl Drop for ManagerHost {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
