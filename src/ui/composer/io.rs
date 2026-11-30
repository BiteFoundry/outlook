//! Clipboard RGBA-to-PNG encoding and external `$EDITOR` editing helpers.

use std::process::Command;

use image::{codecs::png::PngEncoder, ExtendedColorType, ImageBuffer, ImageEncoder, Rgba};

use super::normalize;

/// Encodes raw RGBA8 pixel buffer into PNG bytes.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("Clipboard has 0x0 image data".to_string());
    }
    let img = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba)
        .ok_or_else(|| "Clipboard image RGBA buffer size mismatch".to_string())?;
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder
        .write_image(img.as_raw(), width, height, ExtendedColorType::Rgba8)
        .map_err(|err| format!("Failed to encode clipboard image as PNG: {err}"))?;
    Ok(out)
}

/// Encodes raw clipboard RGBA8 pixels to PNG and writes them to `<temp_dir>/outlook-pasted-<unix_ms>.png`.
pub fn save_clipboard_rgba_to_temp_png(
    temp_dir: &std::path::Path,
    unix_ms: u128,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) -> Result<(std::path::PathBuf, Vec<u8>), String> {
    let png_bytes = encode_rgba_to_png(width, height, rgba)?;
    let path = temp_dir.join(format!("outlook-pasted-{unix_ms}.png"));
    std::fs::write(&path, &png_bytes).map_err(|err| {
        format!(
            "Failed to save clipboard image to {}: {err}",
            path.display()
        )
    })?;
    Ok((path, png_bytes))
}

// ---------------------------------------------------------------------------
// External Editor
// ---------------------------------------------------------------------------

pub fn external_edit(current: &str) -> std::io::Result<String> {
    let path = std::env::temp_dir().join(format!(
        "outlook-compose-{}-{}.md",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0)
    ));
    std::fs::write(&path, current)?;

    let editor = bitefoundry_tui_chrome::resolve_external_editor();
    let (program, args) = resolve_editor_command(&editor);

    let status = Command::new(&program).args(&args).arg(&path).status();

    let contents = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);

    let _ = status?;
    Ok(normalize(&contents?).trim_end().to_string())
}

pub(super) fn resolve_editor_command(editor: &str) -> (std::path::PathBuf, Vec<String>) {
    let parts = parse_editor_command(editor);
    let program_raw = parts.first().map(String::as_str).unwrap_or("vi");
    let program = crate::config::expand_tilde(program_raw);
    let args = parts.get(1..).unwrap_or(&[]).to_vec();
    (program, args)
}

pub(super) fn parse_editor_command(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;

    for ch in raw.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else if ch.is_whitespace() {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
        }
    }
    if in_token {
        args.push(current);
    }
    args
}
