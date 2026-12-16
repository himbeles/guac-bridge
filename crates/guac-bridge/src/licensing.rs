//! License texts accompany client distributions, covering their bundled helpers too.
use std::io::Read;

pub fn text() -> String {
    let mut text = include_str!("../assets/LICENSE").to_owned();
    text.push_str("\n\n");
    let mut decoder = flate2::read::GzDecoder::new(
        include_bytes!("../assets/THIRD-PARTY-NOTICES.txt.gz").as_slice(),
    );
    decoder
        .read_to_string(&mut text)
        .expect("Bundled license report must be valid UTF-8 gzip");
    text
}

#[cfg(all(windows, feature = "client"))]
pub(crate) fn open() -> anyhow::Result<()> {
    let path = crate::background::directory()?.join("licenses.txt");
    std::fs::write(&path, text())?;
    std::process::Command::new("notepad.exe")
        .arg(path)
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn standalone_notice_includes_project_native_and_rust_terms() {
        let text = super::text();
        for required in [
            "Copyright (c) 2026 Luis Riegger",
            "Permission is hereby granted",
            "THIRD-PARTY SOFTWARE NOTICES",
            "Academic Free License",
            "RUST STANDARD LIBRARY AND BUNDLED COMPONENTS",
            "MPL-2.0",
            "https://crates.io/api/v1/crates/",
        ] {
            assert!(
                text.contains(required),
                "Missing license information: {required}"
            );
        }
    }
}
