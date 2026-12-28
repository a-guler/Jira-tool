//! Whether the model can read pictures: tried out with a picture whose colours only a model that
//! sees it can name.
use std::hash::{BuildHasher, RandomState};

use anyhow::{anyhow, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{complete_pictures, Ai, Busy, Picture, UsedUp};
use crate::ai_trouble::Away;
use crate::config::Settings;
use crate::store::Store;

const KEY: &str = "ai_pictures_tried";
const COLOURS: [(&str, [u8; 3], &[&str]); 6] = [
    ("red", [214, 32, 32], &["red", "kırmızı"]),
    ("green", [24, 150, 60], &["green", "yeşil"]),
    ("blue", [28, 70, 210], &["blue", "mavi"]),
    ("yellow", [250, 214, 20], &["yellow", "sarı"]),
    ("black", [0, 0, 0], &["black", "siyah"]),
    ("white", [255, 255, 255], &["white", "beyaz"]),
];
const SEE_SYSTEM: &str = "You describe pictures.";

/// Whether a question only finds out if the model reads pictures: "no" is an answer to it.
pub fn is_trial(system: &str) -> bool {
    system.starts_with(SEE_SYSTEM)
}
const SEE: &str = "The picture has three stripes of the same width next to each other. Name the \
colour of each, from left to right, with one of: red, green, blue, yellow, black, white. Set \
`seen` to false when you get no picture.";

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct SeenPicture {
    #[serde(default)]
    pub seen: bool,
    #[serde(default)]
    pub left: String,
    #[serde(default)]
    pub middle: String,
    #[serde(default)]
    pub right: String,
}

/// An RGB picture as PNG.
pub fn png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![];
    let mut e = png::Encoder::new(&mut out, width, height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header()?;
    w.write_image_data(rgb)?;
    w.finish()?;
    Ok(out)
}

/// Three stripes and which colours they have.
fn stripes(pick: u64) -> Result<(Picture, [usize; 3])> {
    let n = COLOURS.len() as u64;
    let a = pick % n;
    let b = (a + 1 + pick / n % (n - 1)) % n;
    let c = (b + 1 + pick / (n * (n - 1)) % (n - 1)) % n;
    let found = [a as usize, b as usize, c as usize];
    let (width, height) = (240usize, 120usize);
    let row = (0..width).flat_map(|x| COLOURS[found[x * 3 / width]].1);
    let row: Vec<u8> = row.collect();
    Ok((
        Picture::png(png(width as u32, height as u32, &row.repeat(height))?),
        found,
    ))
}

/// Some servers report an internal error for a picture that the model cannot take.
fn about_pictures(e: &anyhow::Error) -> bool {
    let t = format!("{e:#}").to_lowercase();
    let words = ["image", "vision", "multimodal", "multi-modal", "mmproj"];
    words.iter().any(|w| t.contains(w))
}

/// Ask what is on a picture. Ok(why): it cannot read it; an error: the server did not answer.
pub async fn try_out(ai: &dyn Ai) -> Result<Result<(), String>> {
    let (picture, right) = stripes(RandomState::new().hash_one(0))?;
    let r: Result<SeenPicture> = complete_pictures(ai, SEE_SYSTEM, SEE, &[picture]).await;
    let said = match r {
        Ok(s) => s,
        // it says nothing about pictures: the server is busy or cannot be reached
        Err(e) if e.is::<Busy>() || e.is::<UsedUp>() => return Err(e),
        Err(e) if e.is::<Away>() && !about_pictures(&e) => return Err(e),
        Err(e) => return Ok(Err(format!("{e:#}"))),
    };
    let answers = [&said.left, &said.middle, &said.right];
    let names = |(said, i): (&&String, &usize)| {
        let said = said.trim().to_lowercase();
        COLOURS[*i].2.iter().any(|n| said.contains(n))
    };
    Ok(if answers.iter().zip(&right).all(names) {
        Ok(())
    } else if !said.seen {
        Err("it did not get the picture".into())
    } else {
        Err("it named the wrong colours".into())
    })
}

/// The server and model a result is for.
fn asked(ai: &dyn Ai, s: &Settings) -> String {
    format!("{} {}", s.ai_base_url, ai.picture_model())
}

pub fn keep(store: &Store, ai: &dyn Ai, s: &Settings, r: &Result<(), String>) -> Result<()> {
    let why = r.as_ref().err().cloned().unwrap_or_default();
    store.put_setting(
        KEY,
        &json!({"asked": asked(ai, s), "ok": r.is_ok(), "why": why, "at": crate::store::now()}),
    )
}

/// What is known without asking: the setting, or what was tried out with this model.
pub fn known(store: &Store, ai: &dyn Ai, s: &Settings) -> Result<Option<bool>> {
    Ok(match s.ai_pictures.as_str() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => store
            .get_setting(KEY)?
            .filter(|v| v["asked"] == asked(ai, s).as_str())
            .and_then(|v| v["ok"].as_bool()),
    })
}

/// Whether the model reads pictures. With "auto" it is tried out once per model.
pub async fn readable(store: &Store, ai: &dyn Ai, s: &Settings) -> Result<bool> {
    if let Some(k) = known(store, ai, s)? {
        return Ok(k);
    }
    let r = try_out(ai).await?;
    keep(store, ai, s, &r)?;
    if let Err(why) = &r {
        tracing::info!("{} does not read pictures: {why}", ai.picture_model());
    }
    Ok(r.is_ok())
}

/// For the settings page.
pub fn view(store: &Store, ai: &dyn Ai, s: &Settings) -> Result<Value> {
    let tried = store
        .get_setting(KEY)?
        .filter(|v| v["asked"] == asked(ai, s).as_str());
    Ok(json!({
        "setting": s.ai_pictures,
        "model": ai.picture_model(),
        "readable": known(store, ai, s)?,
        "tried": tried,
    }))
}

/// The lines of the connection test about pictures.
pub async fn test_line(store: &Store, ai: &dyn Ai, s: &Settings) -> Option<String> {
    if s.ai_pictures == "no" {
        return None;
    }
    let model = ai.picture_model();
    Some(match try_out(ai).await {
        Ok(r) => {
            let _ = keep(store, ai, s, &r);
            match r {
                Ok(()) => format!("Reads images: yes ('{model}')."),
                Err(why) => format!("Reads images: no ('{model}': {why})."),
            }
        }
        Err(e) => format!("Reads images: not tested ('{model}': {e:#})."),
    })
}

/// Say what is missing when a feature needs a model that reads pictures.
pub fn not_readable() -> anyhow::Error {
    anyhow!("the model cannot read images; choose one that can in Settings → AI server")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stripes_differ_from_their_neighbours() {
        for pick in 0..500u64 {
            let (p, c) = stripes(pick * 7919).unwrap();
            assert!(c[0] != c[1] && c[1] != c[2], "{c:?}");
            assert!(p.data.starts_with(b"\x89PNG"));
        }
    }
}
