//! Portable archives ship the native CLI, its manager and redistribution notices.
//! Wheel extraction preserves the manylinux binary instead of rebuilding on the host.
use crate::project::Project;
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, write::GzEncoder};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

// Maturin normalizes Cargo prereleases to PEP 440 in distribution filenames.
pub(crate) fn wheel_version(version: &str) -> Result<String> {
    let Some((base, prerelease)) = version.split_once('-') else {
        return Ok(version.into());
    };
    let (phase, number) = prerelease
        .split_once('.')
        .context("Use alpha.N, beta.N or rc.N for Python prereleases")?;
    let phase = match phase {
        "alpha" => "a",
        "beta" => "b",
        "rc" => "rc",
        _ => bail!("Unsupported Python prerelease phase"),
    };
    let number: u64 = number.parse().context("Invalid prerelease number")?;
    Ok(format!("{base}{phase}{number}"))
}

fn archive_suffix(wheel: Option<&str>) -> Result<&'static str> {
    if let Some(name) = wheel {
        return match name {
            n if n.ends_with("-win_amd64.whl") => Ok("windows-x86_64.zip"),
            n if n.contains("-manylinux") && n.ends_with("_x86_64.whl") => {
                Ok("linux-x86_64.tar.gz")
            }
            n if n.contains("-macosx_") && n.ends_with("_arm64.whl") => Ok("macos-aarch64.tar.gz"),
            n if n.contains("-macosx_") && n.ends_with("_x86_64.whl") => Ok("macos-x86_64.tar.gz"),
            _ => bail!("Unsupported wheel platform: {name}"),
        };
    }
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok("windows-x86_64.zip"),
        ("linux", "x86_64") => Ok("linux-x86_64.tar.gz"),
        ("macos", "aarch64") => Ok("macos-aarch64.tar.gz"),
        _ => bail!("Unsupported native archive platform"),
    }
}

pub(crate) fn portable(
    project: &Project,
    binary: Option<&Path>,
    wheel: Option<&Path>,
) -> Result<()> {
    let wheel_name = wheel.map(|p| p.to_string_lossy());
    let suffix = archive_suffix(wheel_name.as_deref())?;
    let windows = suffix.ends_with(".zip");
    let executables = if windows {
        ["guac-bridge.exe", "guac-bridge-ui.exe"]
    } else {
        ["guac-bridge", "guac-bridge-ui"]
    };
    let mut files = Vec::new();
    let mut bundled_libs = false;
    if let Some(path) = wheel {
        ensure!(
            path.file_name()
                .context("Missing wheel filename")?
                .to_string_lossy()
                .starts_with(&format!(
                    "guac_bridge-{}-",
                    wheel_version(&project.version)?
                )),
            "Wheel version must match Cargo workspace version"
        );
        let mut archive = ZipArchive::new(File::open(path)?)?;
        // When auditwheel grafts Linux libraries, Maturin puts Python launchers
        // in .data/scripts and moves both real executables into platlib. Keep
        // their relative paths so that $ORIGIN/../guac_bridge.libs still works.
        bundled_libs = archive
            .index_for_name(&format!("guac_bridge.scripts/{}", executables[0]))
            .is_some();
        if bundled_libs {
            ensure!(
                suffix.starts_with("linux-"),
                "Unexpected bundled desktop runtime"
            );
            for index in 0..archive.len() {
                let mut entry = archive.by_index(index)?;
                let name = entry.name()?;
                if let Some(lib) = name.strip_prefix("guac_bridge.libs/") {
                    ensure!(
                        !lib.contains(['/', '\\']) && lib.contains(".so."),
                        "Unexpected library path: {name}"
                    );
                    let name = name.to_string();
                    let mut bytes = vec![];
                    entry.read_to_end(&mut bytes)?;
                    files.push((name, bytes, 0o644));
                }
            }
            ensure!(
                !files.is_empty(),
                "Missing shared libraries from repaired wheel"
            );
        }
        for name in executables {
            let bytes = wheel_binary(&mut archive, name, bundled_libs)?;
            let target = if bundled_libs {
                format!("bin/{name}")
            } else {
                name.to_string()
            };
            files.push((target, bytes, 0o755));
        }
    } else {
        let binary = binary.context("Missing native binary")?;
        for name in executables {
            let path = binary.with_file_name(name);
            files.push((
                name.to_owned(),
                fs::read(&path).with_context(|| format!("Reading {}", path.display()))?,
                0o755,
            ));
        }
    }
    for (name, dir) in [
        ("README.md", &project.root),
        ("LICENSE", &project.root),
        ("THIRD-PARTY-NOTICES.txt", &project.assets()),
    ] {
        files.push((name.into(), fs::read(dir.join(name))?, 0o644));
    }
    let output = project
        .dist()?
        .join(format!("guac-bridge-{}-{suffix}", project.version));
    if windows {
        let mut archive = ZipWriter::new(File::create(&output)?);
        for (name, bytes, mode) in files {
            archive.start_file(
                name,
                SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .unix_permissions(mode),
            )?;
            archive.write_all(&bytes)?;
        }
        archive.finish()?;
    } else {
        let mut archive = tar::Builder::new(GzEncoder::new(
            File::create(&output)?,
            Compression::default(),
        ));
        for (name, bytes, mode) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            archive.append_data(&mut header, name, bytes.as_slice())?;
        }
        if bundled_libs {
            for name in executables {
                let mut link = tar::Header::new_gnu();
                link.set_entry_type(tar::EntryType::Symlink);
                link.set_size(0);
                link.set_mode(0o777);
                archive.append_link(&mut link, name, format!("bin/{name}"))?;
            }
        }
        archive.into_inner()?.finish()?;
    }
    println!("Created {}", output.display());
    Ok(())
}

fn wheel_binary<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    executable: &str,
    bundled_libs: bool,
) -> Result<Vec<u8>> {
    let windows = executable.ends_with(".exe");
    let platlib = format!("guac_bridge.scripts/{executable}");
    let suffix = format!("/scripts/{executable}");
    let mut matches = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name()?;
        let lowercase = name.to_ascii_lowercase();
        ensure!(
            !windows
                || ![".dll", ".msix", ".msixbundle"]
                    .iter()
                    .any(|extension| lowercase.ends_with(extension)),
            "Unexpected Windows runtime in native wheel"
        );
        if (bundled_libs && name == platlib) || (!bundled_libs && name.ends_with(&suffix)) {
            matches.push(index);
        }
    }
    ensure!(
        matches.len() == 1,
        "Missing or duplicate native binary: {executable}"
    );
    let mut bytes = Vec::new();
    archive.by_index(matches[0])?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn wheel(files: &[(&str, &[u8])]) -> ZipArchive<Cursor<Vec<u8>>> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        ZipArchive::new(writer.finish().unwrap()).unwrap()
    }
    #[test]
    fn archive_platform_follows_wheel_instead_of_build_host() {
        for (tag, suffix) in [
            ("win_amd64", "windows-x86_64.zip"),
            ("manylinux_2_28_x86_64", "linux-x86_64.tar.gz"),
            ("macosx_11_0_arm64", "macos-aarch64.tar.gz"),
        ] {
            assert_eq!(
                archive_suffix(Some(&format!("guac_bridge-5.0.2-py3-none-{tag}.whl"))).unwrap(),
                suffix
            );
        }
        assert!(archive_suffix(Some("guac_bridge-5.0.2-py3-none-any.whl")).is_err());
        assert!(
            archive_suffix(Some(
                "guac_bridge-5.0.2-py3-none-macosx_11_0_universal2.whl"
            ))
            .is_err()
        );
    }
    #[test]
    fn wheel_versions_match_maturin_prerelease_normalization() {
        for (cargo, python) in [
            ("4.0.2", "4.0.2"),
            ("5.0.0-beta.1", "5.0.0b1"),
            ("5.0.0-alpha.2", "5.0.0a2"),
            ("5.0.0-rc.3", "5.0.0rc3"),
        ] {
            assert_eq!(wheel_version(cargo).unwrap(), python);
        }
        assert!(wheel_version("5.0.0-preview.1").is_err());
        assert!(wheel_version("5.0.0-beta.invalid").is_err());
    }
    #[test]
    fn wheel_extraction_preserves_binary_and_rejects_ambiguous_or_bundled_payloads() {
        let binary = b"\0\xffunchanged executable\r\n";
        assert_eq!(
            wheel_binary(
                &mut wheel(&[("pkg.data/scripts/guac-bridge", binary)]),
                "guac-bridge",
                false
            )
            .unwrap(),
            binary
        );
        let mut repaired = wheel(&[
            ("pkg.data/scripts/guac-bridge-ui", b"#!python"),
            ("guac_bridge.scripts/guac-bridge-ui", binary),
        ]);
        assert_eq!(
            wheel_binary(&mut repaired, "guac-bridge-ui", true).unwrap(),
            binary
        );
        assert!(wheel_binary(&mut repaired, "guac-bridge", true).is_err());
        for files in [
            vec![("other/file", binary.as_slice())],
            vec![
                ("a/scripts/guac-bridge", binary.as_slice()),
                ("b/scripts/guac-bridge", binary.as_slice()),
            ],
        ] {
            assert!(wheel_binary(&mut wheel(&files), "guac-bridge", false).is_err());
        }
        assert!(
            wheel_binary(
                &mut wheel(&[
                    ("pkg.data/scripts/guac-bridge.exe", binary),
                    ("pkg/runtime.DLL", b"runtime")
                ]),
                "guac-bridge.exe",
                false
            )
            .is_err()
        );
    }
}
