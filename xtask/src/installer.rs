//! Package the native executables and notices with Inno Setup.
use crate::{BuildOptions, project::Project};
use anyhow::Result;
#[cfg(not(windows))]
use anyhow::bail;

pub(crate) fn build(project: &Project, options: &BuildOptions) -> Result<()> {
    #[cfg(windows)]
    {
        windows::build(project, options)
    }
    #[cfg(not(windows))]
    {
        let _ = (project, options);
        bail!("The installer requires Windows MSVC and Inno Setup 6")
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::{build, project::run};
    use anyhow::{Context, ensure};
    use std::{env, fs, io::Write, path::PathBuf};

    pub(super) fn build(project: &Project, options: &BuildOptions) -> Result<()> {
        let binary = build::client(project, options, build::Client::Desktop)?;
        let directory = binary.parent().context("Binary has no parent")?;
        let iscc = env::var_os("ISCC").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(
                env::var_os("ProgramFiles(x86)").unwrap_or_else(|| "C:/Program Files (x86)".into()),
            )
            .join("Inno Setup 6/ISCC.exe")
        });
        ensure!(
            iscc.is_file(),
            "Install Inno Setup 6 or set ISCC to ISCC.exe"
        );
        run(project
            .command(iscc)
            .arg(format!("/DVersion={}", project.version))
            .arg(format!(
                "/DNumericVersion={}",
                project.version.split('-').next().unwrap()
            ))
            .arg(format!("/DBinaryDir={}", directory.display()))
            .arg("installer/guac-bridge.iss"))?;
        let setup = project.dist()?.join(format!(
            "guac-bridge-{}-windows-x86_64-setup.exe",
            project.version
        ));
        let size = fs::metadata(setup)?.len();
        let installed = fs::metadata(&binary)?.len()
            + fs::metadata(directory.join("guac-bridge-ui.exe"))?.len()
            + fs::metadata(project.assets().join("THIRD-PARTY-NOTICES.txt"))?.len()
            + fs::metadata(project.root.join("LICENSE"))?.len();
        let report = serde_json::json!({
            "version": project.version,
            "installer_bytes": size,
            "installed_payload_bytes": installed,
            "runtime": "GPUI"
        });
        fs::write(
            project.dist()?.join("installer-size.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        let summary = format!(
            "Installer: {:.2} MB. Installed payload: {:.2} MB.\n",
            size as f64 / 1e6,
            installed as f64 / 1e6
        );
        print!("{summary}");
        if let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") {
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)?
                .write_all(summary.as_bytes())?;
        }
        Ok(())
    }
}
