//! The rebuilt theme as its manifest declares it: checked before the browser is asked to take it,
//! and the colors the browser has to paint once it did.

use std::io::Read;
use std::path::Path;

use dev_hot::extension::refresh::MANIFEST_FILE;
use serde_json::{Map, Value};

/// A theme color the browser paints exactly as declared, under the name its stylesheet gives it.
const PAINTED_COLORS: [(&str, &str); 3] = [
    ("frame", "--color-frame-active"),
    ("toolbar", "--color-toolbar"),
    ("ntp_background", "--color-new-tab-page-background"),
];
const IMAGE_SIGNATURES: [&[u8]; 2] = [b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff"];
/// Enough of a file to hold either signature.
const SIGNATURE_CAPACITY: u64 = 8;
const CHANNELS: usize = 3;
/// A color with its opacity.
const CHANNELS_WITH_ALPHA: usize = 4;

fn object<'theme>(
    theme: &'theme Map<String, Value>,
    key: &str,
) -> Result<Option<&'theme Map<String, Value>>, String> {
    theme.get(key).map_or(Ok(None), |value| {
        value
            .as_object()
            .map(Some)
            .ok_or_else(|| format!("theme {key} must be an object"))
    })
}

/// The red, green and blue of an opaque color; none for one with an opacity, which the browser
/// blends before painting.
fn opaque_color(name: &str, value: &Value) -> Result<Option<[u8; CHANNELS]>, String> {
    let invalid = || format!("theme color {name} must be [red, green, blue] or with an opacity");
    let parts = value.as_array().ok_or_else(invalid)?;
    let is_color_length = parts.len() == CHANNELS || parts.len() == CHANNELS_WITH_ALPHA;
    if !is_color_length {
        return Err(invalid());
    }
    let channels: Option<Vec<u8>> = parts
        .iter()
        .take(CHANNELS)
        .map(|part| part.as_u64().and_then(|part| u8::try_from(part).ok()))
        .collect();
    let channels = <[u8; CHANNELS]>::try_from(channels.ok_or_else(invalid)?)
        .map_err(|_wrong_length| invalid())?;
    let alpha = parts.get(CHANNELS);
    if alpha.is_some_and(|alpha| !alpha.is_number()) {
        return Err(invalid());
    }
    Ok(alpha.is_none().then_some(channels))
}

fn check_tints(tints: &Map<String, Value>) -> Result<(), String> {
    for (name, tint) in tints {
        let is_tint = tint
            .as_array()
            .is_some_and(|parts| parts.len() == CHANNELS && parts.iter().all(Value::is_number));
        if !is_tint {
            return Err(format!("theme tint {name} must be three numbers"));
        }
    }
    Ok(())
}

/// Whether `file` starts the way a PNG or a JPEG does, which a half-written or misnamed one
/// doesn't.
fn is_image(file: &Path) -> bool {
    let mut start = Vec::new();
    let read = std::fs::File::open(file)
        .and_then(|file| file.take(SIGNATURE_CAPACITY).read_to_end(&mut start));
    read.is_ok()
        && IMAGE_SIGNATURES
            .iter()
            .any(|signature| start.starts_with(signature))
}

/// An image is one file, or one per scale factor.
fn check_images(images: &Map<String, Value>, directory: &Path) -> Result<(), String> {
    for (name, image) in images {
        let files: Vec<&Value> = image
            .as_object()
            .map_or_else(|| vec![image], |scales| scales.values().collect());
        for file in files {
            let is_readable = file
                .as_str()
                .is_some_and(|file| is_image(&directory.join(file.trim_start_matches('/'))));
            if !is_readable {
                return Err(format!(
                    "theme image {name} names no PNG or JPEG file: {file}"
                ));
            }
        }
    }
    Ok(())
}

fn painted_declarations(manifest: &str, directory: &Path) -> Result<Vec<String>, String> {
    let manifest: Value =
        serde_json::from_str(manifest).map_err(|error| format!("{MANIFEST_FILE}: {error}"))?;
    let theme = manifest
        .get("theme")
        .and_then(Value::as_object)
        .ok_or("the manifest has no theme object")?;
    if let Some(images) = object(theme, "images")? {
        check_images(images, directory)?;
    }
    if let Some(tints) = object(theme, "tints")? {
        check_tints(tints)?;
    }
    object(theme, "properties")?;
    let mut declarations = Vec::new();
    for (name, value) in object(theme, "colors")?.into_iter().flatten() {
        let color = opaque_color(name, value)?;
        let property = PAINTED_COLORS
            .iter()
            .find(|(declared, _property)| declared == name);
        if let (Some((_declared, property)), Some([red, green, blue])) = (property, color) {
            declarations.push(format!("{property}:#{red:02x}{green:02x}{blue:02x}ff;"));
        }
    }
    Ok(declarations)
}

/// The stylesheet declarations the browser shows once it paints the theme built in `directory`
/// (none when the theme declares no color that can be told apart), or why the theme is invalid.
pub(super) fn read(directory: &Path) -> Result<Vec<String>, String> {
    let manifest = std::fs::read_to_string(directory.join(MANIFEST_FILE))
        .map_err(|error| format!("{MANIFEST_FILE}: {error}"))?;
    painted_declarations(&manifest, directory)
}

#[cfg(test)]
mod tests {
    use crate::browser::theme::manifest::*;

    fn declarations(theme: &str) -> Result<Vec<String>, String> {
        painted_declarations(&format!("{{\"theme\":{theme}}}"), Path::new("missing"))
    }

    #[test]
    fn opaque_painted_colors_become_the_declarations_to_find() {
        let theme = r#"{"colors":{"toolbar":[5,8,12],"frame":[1,2,3,0.5],"tab_text":[0,0,0]}}"#;
        assert_eq!(
            declarations(theme),
            Ok(vec!["--color-toolbar:#05080cff;".to_owned()])
        );
    }

    #[test]
    fn a_broken_theme_is_refused() {
        for theme in [
            "[]",
            r#"{"colors":{"toolbar":[0,"x",0]}}"#,
            r#"{"colors":{"toolbar":[0,0,256]}}"#,
            r#"{"colors":{"toolbar":[0,0]}}"#,
            r#"{"tints":{"buttons":[1]}}"#,
            r#"{"images":{"theme_frame":"images/none.png"}}"#,
        ] {
            assert!(declarations(theme).is_err(), "{theme}");
        }
        assert!(painted_declarations("{", Path::new("missing")).is_err());
    }
}
