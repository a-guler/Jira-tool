//! What is new in each version: `CHANGELOG.md`, which is part of the app and of the notes of every
//! release, so an installed version can show what a newer one brings.
use serde::Serialize;

/// The list this version was built with.
const LIST: &str = include_str!("../CHANGELOG.md");

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Version {
    pub version: String,
    pub en: Vec<String>,
    pub tr: Vec<String>,
}

/// The versions in a list: "## 0.70.1", its points, "### Türkçe", its points in Turkish.
pub fn parse(text: &str) -> Vec<Version> {
    let mut out: Vec<Version> = vec![];
    let mut turkish = false;
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("## ") {
            let v = v.trim().trim_start_matches('v');
            turkish = false;
            out.push(Version {
                version: v.to_string(),
                ..Default::default()
            });
        } else if let Some(h) = line.strip_prefix("### ") {
            turkish = h.trim().eq_ignore_ascii_case("türkçe");
        } else if let (Some(p), Some(v)) = (line.strip_prefix("- "), out.last_mut()) {
            match turkish {
                true => v.tr.push(p.trim().to_string()),
                false => v.en.push(p.trim().to_string()),
            }
        }
    }
    out.retain(|v| !v.en.is_empty());
    out
}

/// The changes up to the version this app is.
pub fn installed() -> Vec<Version> {
    parse(LIST)
}

fn parts(v: &str) -> Vec<u64> {
    let v = v.trim_start_matches('v');
    let v = v.split(['-', '+']).next().unwrap_or(v);
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// Whether version `a` is newer than `b`.
pub fn newer(a: &str, b: &str) -> bool {
    parts(a) > parts(b)
}

/// The changes a newer version brings, from the notes of its release. Notes without a list are
/// shown as they are, under the new version.
pub fn coming(notes: &str, version: &str, installed: &str) -> Vec<Version> {
    let mut all = parse(notes);
    all.retain(|v| newer(&v.version, installed));
    let text = notes.trim();
    // releases before 0.70.1 only said that they are a build for the dev channel
    if all.is_empty() && !text.is_empty() && !text.starts_with("Dev build") && !text.contains("## ")
    {
        let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        all.push(Version {
            version: version.to_string(),
            en: lines
                .map(|l| l.trim_start_matches("- ").to_string())
                .collect(),
            tr: vec![],
        });
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_version_is_described_in_both_languages() {
        let all = installed();
        assert_eq!(all[0].version, env!("CARGO_PKG_VERSION"));
        for v in &all {
            assert_eq!(v.en.len(), v.tr.len(), "{}", v.version);
        }
        let sorted = all.windows(2).all(|w| newer(&w[0].version, &w[1].version));
        assert!(sorted, "the newest version comes first");
    }

    #[test]
    fn what_a_newer_version_brings() {
        let notes = "# What's new\n\n## 0.72.0\n- C\n\n### Türkçe\n- Ç\n\n## 0.71.0\n- B\n\n## 0.70.1\n- A\n";
        let new = coming(notes, "0.72.0", "0.70.1");
        let versions: Vec<&str> = new.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(versions, ["0.72.0", "0.71.0"]);
        assert_eq!((new[0].en[0].as_str(), new[0].tr[0].as_str()), ("C", "Ç"));
        // plain notes are shown, the sentence of the older dev builds is not
        assert_eq!(
            coming("Faster analysis", "0.9.0", "0.8.0")[0].en,
            ["Faster analysis"]
        );
        assert!(coming(
            "Dev build (pre-release) for the dev update channel.",
            "0.9.0",
            "0.8.0"
        )
        .is_empty());
        assert!(
            newer("0.70.10", "0.70.9") && newer("1.0.0", "0.99.0") && !newer("0.70.1", "0.70.1")
        );
    }
}
