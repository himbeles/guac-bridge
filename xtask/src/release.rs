//! Release preparation is local and inspectable. CI alone holds publication credentials.
use crate::{distribution::wheel_version, project::Project};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::Read};

pub(crate) fn verify(project: &Project, tag: Option<&str>) -> Result<()> {
    let python: toml::Value =
        toml::from_str(&fs::read_to_string(project.root.join("pyproject.toml"))?)?;
    ensure!(
        python["project"].get("version").is_none(),
        "Python version must come from Cargo, not a second version field"
    );
    ensure!(
        python["project"]["dynamic"]
            .as_array()
            .is_some_and(|v| v.iter().any(|s| s.as_str() == Some("version"))),
        "maturin must use Cargo's version"
    );
    if let Some(tag) = tag {
        ensure!(
            tag == "main" || tag == format!("v{}", project.version),
            "Release tag does not match Cargo workspace version"
        );
    }
    println!("Release version: {}", project.version);
    Ok(())
}

// Both publishers consume this exact set. Cargo and Python spell beta versions differently.
fn check_artifacts(version: &str, files: &[String]) -> Result<()> {
    let python = wheel_version(version)?;
    let mut missing = BTreeSet::from([
        format!("guac-bridge-{version}-linux-x86_64.tar.gz"),
        format!("guac-bridge-{version}-macos-aarch64.tar.gz"),
        format!("guac-bridge-{version}-windows-x86_64.zip"),
        format!("guac-bridge-{version}-windows-x86_64-setup.exe"),
        format!("guac_bridge-{python}-py3-none-manylinux_2_28_x86_64.whl"),
        format!("guac_bridge-{python}-py3-none-macosx_11_0_arm64.whl"),
        format!("guac_bridge-{python}-py3-none-win_amd64.whl"),
        format!("guac_bridge-{python}.tar.gz"),
        "installer-size.json".to_owned(),
    ]);
    for file in files {
        ensure!(missing.remove(file), "Unexpected release artifact: {file}");
    }
    ensure!(missing.is_empty(), "Missing release artifacts: {missing:?}");
    Ok(())
}

pub(crate) fn notes(project: &Project, complete: bool) -> Result<()> {
    verify(project, std::env::var("RELEASE_TAG").ok().as_deref())?;
    let changelog = fs::read_to_string(project.root.join("CHANGELOG.md"))?;
    let heading = format!("## {}\n", project.version);
    let section = changelog
        .split_once(&heading)
        .context("No changelog section for this version")?
        .1
        .split("\n## ")
        .next()
        .unwrap()
        .trim();
    let mut files: Vec<_> = fs::read_dir(project.dist()?)?.collect::<std::io::Result<_>>()?;
    files.sort_by_key(|entry| entry.file_name());
    let mut checksums = String::new();
    let mut names = Vec::new();
    for entry in files {
        if entry.file_name() == "SHA256SUMS" || !entry.file_type()?.is_file() {
            continue;
        }
        let mut file = fs::File::open(entry.path())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if complete {
            ensure!(file.metadata()?.len() > 0, "Empty release artifact: {name}");
        }
        let mut hash = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
        }
        checksums.push_str(&format!("{:x}  {name}\n", hash.finalize()));
        names.push(name);
    }
    ensure!(!checksums.is_empty(), "No release artifacts in dist/");
    if complete {
        check_artifacts(&project.version, &names)?;
    }
    fs::write(
        project.root.join("release-notes.md"),
        format!("{section}\n"),
    )?;
    fs::write(project.dist()?.join("SHA256SUMS"), checksums)?;
    if let Some(path) = std::env::var_os("GITHUB_ENV") {
        use std::io::Write;
        writeln!(
            fs::OpenOptions::new().append(true).open(path)?,
            "RELEASE_TAG=v{}",
            project.version
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_and_beta_require_the_same_platforms_and_packages() {
        for (version, python) in [("5.2.0", "5.2.0"), ("6.0.0-beta.1", "6.0.0b1")] {
            let mut files = vec![
                format!("guac-bridge-{version}-windows-x86_64-setup.exe"),
                format!("guac-bridge-{version}-windows-x86_64.zip"),
                format!("guac-bridge-{version}-macos-aarch64.tar.gz"),
                format!("guac-bridge-{version}-linux-x86_64.tar.gz"),
                "installer-size.json".to_owned(),
                format!("guac_bridge-{python}.tar.gz"),
                format!("guac_bridge-{python}-py3-none-win_amd64.whl"),
                format!("guac_bridge-{python}-py3-none-manylinux_2_28_x86_64.whl"),
                format!("guac_bridge-{python}-py3-none-macosx_11_0_arm64.whl"),
            ];
            check_artifacts(version, &files).unwrap();
            files.pop();
            assert!(check_artifacts(version, &files).is_err());
            files.push("guac_bridge-0.1.0-py3-none-macosx_11_0_arm64.whl".into());
            assert!(check_artifacts(version, &files).is_err());
        }
    }
}
