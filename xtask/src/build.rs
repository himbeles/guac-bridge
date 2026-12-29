//! Build ordering: matching helpers → embedded client. No nested shell scripts.
use crate::{
    BuildOptions, Suite,
    project::{Project, run},
};
use anyhow::{Result, ensure};
use clap::ValueEnum;
use std::{fs, path::PathBuf};

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ServerOs {
    Linux,
    Windows,
}
pub(crate) const LINUX_HELPER: &str = "guac-bridge-agent-linux-x86_64";
pub(crate) const WINDOWS_HELPER: &str = "guac-bridge-agent-windows-x86_64.exe";

pub(crate) fn helper(project: &Project, os: ServerOs) -> Result<PathBuf> {
    let (target, name) = match os {
        ServerOs::Linux => ("x86_64-unknown-linux-musl", LINUX_HELPER),
        ServerOs::Windows => {
            ensure!(
                cfg!(windows),
                "Build the Windows MSVC helper on Windows; on Linux pass --windows-agent PATH"
            );
            ("x86_64-pc-windows-msvc", WINDOWS_HELPER)
        }
    };
    run(project.command("rustup").args(["target", "add", target]))?;
    let mut args = vec![
        "build",
        "--locked",
        "--release",
        "-p",
        "guac-bridge",
        "--no-default-features",
        "--features",
        "agent",
        "--bin",
        "guac-bridge-agent",
        "--target",
        target,
    ];
    if matches!(os, ServerOs::Linux) {
        args.extend([
            "--config",
            "target.x86_64-unknown-linux-musl.linker=\"rust-lld\"",
        ]);
    }
    let binary = project.artifact(&args, "guac-bridge-agent")?;
    let staged = project.assets().join(name);
    fs::create_dir_all(project.assets())?;
    fs::copy(binary, &staged)?;
    Ok(staged)
}

pub(crate) fn prepare(project: &Project, options: &BuildOptions) -> Result<()> {
    if !options.prepared {
        helper(project, ServerOs::Linux)?;
        if let Some(path) = &options.windows_agent {
            fs::copy(path, project.assets().join(WINDOWS_HELPER))?;
        } else if cfg!(windows) {
            helper(project, ServerOs::Windows)?;
        }
    }
    ensure!(
        project.assets().join(LINUX_HELPER).is_file(),
        "Missing Linux helper; run cargo xtask helper linux"
    );
    if cfg!(windows) || std::env::var_os("GUAC_BRIDGE_REQUIRE_WINDOWS_AGENT").is_some() {
        ensure!(
            project.assets().join(WINDOWS_HELPER).is_file(),
            "Missing Windows helper; run cargo xtask helper windows or pass --windows-agent PATH"
        );
    }
    Ok(())
}

pub(crate) enum Client {
    Cli,
    Desktop,
    ConsoleTests,
}

pub(crate) fn client(project: &Project, options: &BuildOptions, target: Client) -> Result<PathBuf> {
    prepare(project, options)?;
    let mut args = vec![
        "build",
        "--locked",
        "--release",
        "-p",
        "guac-bridge",
        "--bin",
        "guac-bridge",
    ];
    if matches!(target, Client::ConsoleTests) {
        args.push("--examples");
    }
    if !matches!(target, Client::Cli) {
        args.extend(["--features", "desktop", "--bin", "guac-bridge-ui"]);
    }
    project.artifact(&args, "guac-bridge")
}

pub(crate) fn integration(project: &Project, options: &BuildOptions, suite: Suite) -> Result<()> {
    let console = matches!(suite, Suite::All | Suite::Console) && cfg!(windows);
    ensure!(
        !matches!(suite, Suite::Console) || cfg!(windows),
        "Console integration requires Windows"
    );
    let target = if console {
        Client::ConsoleTests
    } else if cfg!(windows) {
        Client::Desktop
    } else {
        ensure!(
            cfg!(all(target_os = "linux", target_arch = "x86_64")),
            "Native PTY tests run the Linux x86-64 helper. Use a Linux x86-64 test host or Windows for the Windows suite."
        );
        Client::Cli
    };
    client(project, options, target)?;

    let discover = |folder: &str, pattern: &str| {
        let mut command =
            project.command(std::env::var_os("PYTHON").unwrap_or_else(|| "python".into()));
        command.args([
            "-m", "unittest", "discover", "-s", folder, "-p", pattern, "-v",
        ]);
        command
    };
    if matches!(suite, Suite::All | Suite::Native) {
        if cfg!(windows) {
            run(&mut discover("tests/native", "test_windows.py"))?;
        } else {
            run(&mut discover("tests/native", "test_native.py"))?;
            run(&mut discover("tests/native", "test_fortigate.py"))?;
        }
    }
    if console {
        project.python(&["tests/windows/probe.py"])?;
        run(discover("tests/windows", "test_*.py").env("GUAC_TEST_SHELL", "powershell.exe"))?;
        run(discover("tests/windows", "test_bootstrap.py").env("GUAC_TEST_SHELL", "cmd.exe"))?;
    }
    Ok(())
}
