//! `image-fixtures`: `tests/fixtures/edge_graph_images/`.
//!
//! Copies of one picture and some pictures that are not copies: `scene.png`
//! and its copies (a JPEG at quality 75, a progressive JPEG, a half-size PNG,
//! an Adam7-interlaced PNG, a byte-identical copy) must be linked by
//! `looks_like`; `other.png` (a different picture), `icon.png` (too small)
//! and `flat.png` (no detail) must not.
//!
//!   oracles image-fixtures generate OUT_DIR
//!   oracles image-fixtures compare COMMITTED_DIR [--bin target/release/sniff-rs]
//!
//! The old script drew the picture with NumPy's random generator and wrote
//! the files with Pillow and pypng. This port draws a picture of the same
//! kind (smooth blobs, a gradient, hard-edged rectangles) with a generator
//! of its own, so the pixels of `scene.png`, `other.png` and what comes from
//! them are not the pixels of the committed files. It writes the files with
//! the `image` crate (PNG, baseline JPEG), the `jpeg-encoder` crate
//! (progressive JPEG) and its own Adam7 writer.
//!
//! `compare` generates into a scratch folder and checks:
//! - every committed file has a generated file of the same name, format and
//!   size in pixels, and `flat.png` has the same pixels;
//! - the `png` crate reads the Adam7 file back to exactly the pixels of the
//!   scene, and the `image` crate reads each copy within a tolerance of the
//!   scene (JPEG at quality 75: mean error under 6 of 255);
//! - `sniff-rs graph` gives the same `looks_like`, `duplicate_of` and
//!   `same_name` links for the generated folder and the committed folder.
//!
//! The committed files are not replaced.

use std::path::Path;

use image::{DynamicImage, GenericImageView, ImageBuffer, Rgb, RgbImage, imageops::FilterType};

use crate::pyrandom::PyRandom;

const W: u32 = 192;
const H: u32 = 144;

/// A float in `[lo, hi)`.
fn uniform(r: &mut PyRandom, lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * r.random()
}

/// Something picture-like: a gradient, blobs, and a few rectangles with hard
/// edges, in each of three channels.
pub(crate) fn smooth_image(rng: &mut PyRandom, w: u32, h: u32) -> RgbImage {
    let mut r = PyRandom::new(rng.randint(0, 1 << 30) as u32);
    let mut chans: Vec<Vec<f64>> = Vec::new();
    for _ in 0..3 {
        let base = uniform(&mut r, 60.0, 190.0);
        let (gx, gy) = (uniform(&mut r, -90.0, 90.0), uniform(&mut r, -90.0, 90.0));
        let mut img = vec![0.0f64; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                img[(y * w + x) as usize] = base
                    + (f64::from(x) / f64::from(w) - 0.5) * gx
                    + (f64::from(y) / f64::from(h) - 0.5) * gy;
            }
        }
        for _ in 0..r.randint(5, 9) {
            let cx = uniform(&mut r, 0.0, f64::from(w));
            let cy = uniform(&mut r, 0.0, f64::from(h));
            let s = uniform(&mut r, 0.08, 0.3) * f64::from(w.max(h));
            let amp = uniform(&mut r, -80.0, 80.0);
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = (f64::from(x) - cx, f64::from(y) - cy);
                    img[(y * w + x) as usize] += amp * (-(dx * dx + dy * dy) / (2.0 * s * s)).exp();
                }
            }
        }
        for _ in 0..r.randint(1, 3) {
            let x0 = r.randint(0, (w / 2 - 1) as usize) as u32;
            let y0 = r.randint(0, (h / 2 - 1) as usize) as u32;
            let rh = r.randint((h / 8) as usize, (h / 3 - 1) as usize) as u32;
            let rw = r.randint((w / 8) as usize, (w / 3 - 1) as usize) as u32;
            let amp = uniform(&mut r, -50.0, 50.0);
            for y in y0..(y0 + rh).min(h) {
                for x in x0..(x0 + rw).min(w) {
                    img[(y * w + x) as usize] += amp;
                }
            }
        }
        chans.push(img);
    }
    ImageBuffer::from_fn(w, h, |x, y| {
        let i = (y * w + x) as usize;
        // Clip to 25..230 and truncate, as `astype(uint8)` did.
        Rgb([0, 1, 2].map(|c| chans[c][i].clamp(25.0, 230.0) as u8))
    })
}

fn hasher() -> image_hasher::Hasher {
    image_hasher::HasherConfig::new().to_hasher()
}

fn ones(h: &image_hasher::ImageHash) -> u32 {
    h.as_bytes().iter().map(|b| b.count_ones()).sum()
}

/// A picture with enough detail for a hash that says something (about half
/// its 64 bits set), and a second picture far from it.
fn pictures() -> Result<(RgbImage, RgbImage), String> {
    let mut rng = PyRandom::new(404);
    let hasher = hasher();
    for _ in 0..500 {
        let scene = smooth_image(&mut rng, W, H);
        let other = smooth_image(&mut rng, W, H);
        let a = hasher.hash_image(&DynamicImage::ImageRgb8(scene.clone()));
        let b = hasher.hash_image(&DynamicImage::ImageRgb8(other.clone()));
        if (24..=40).contains(&ones(&a)) && a.dist(&b) >= 20 {
            return Ok((scene, other));
        }
    }
    Err("no picture with a good hash in 500 tries".into())
}

fn png_bytes(img: &RgbImage) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType as Filter, PngEncoder};
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Best, Filter::Adaptive)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn jpeg_bytes(img: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn progressive_jpeg_bytes(img: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality);
    enc.set_progressive(true);
    enc.encode(
        img.as_raw(),
        img.width() as u16,
        img.height() as u16,
        jpeg_encoder::ColorType::Rgb,
    )
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// An Adam7-interlaced 8-bit RGB PNG: seven passes of filtered scanlines in
/// one zlib stream. The `png` crate cannot write interlaced images.
fn adam7_png_bytes(img: &RgbImage) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let (w, h) = (img.width(), img.height());
    const PASSES: [(u32, u32, u32, u32); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let mut raw = Vec::new();
    for (x0, y0, dx, dy) in PASSES {
        if x0 >= w || y0 >= h {
            continue;
        }
        let mut y = y0;
        while y < h {
            raw.push(0); // filter type: none
            let mut x = x0;
            while x < w {
                raw.extend(img.get_pixel(x, y).0);
                x += dx;
            }
            y += dy;
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(&raw).map_err(|e| e.to_string())?;
    let idat = z.finish().map_err(|e| e.to_string())?;
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(data);
        let mut crc = crc32fast::Hasher::new();
        crc.update(kind);
        crc.update(data);
        out.extend(crc.finalize().to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    // 8 bits, colour type 2 (RGB), deflate, filter method 0, interlace 1.
    ihdr.extend([8, 2, 0, 0, 1]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn resize(img: &RgbImage, w: u32, h: u32) -> RgbImage {
    image::imageops::resize(img, w, h, FilterType::Lanczos3)
}

/// A file name and its bytes.
type Named = (&'static str, Vec<u8>);

/// The nine files, and the scene they come from.
fn files() -> Result<(Vec<Named>, RgbImage), String> {
    let (scene, other) = pictures()?;
    let scene_png = png_bytes(&scene)?;
    let flat = RgbImage::from_pixel(160, 120, Rgb([200, 200, 200]));
    let v = vec![
        ("scene.png", scene_png.clone()),
        ("scene_q75.jpg", jpeg_bytes(&scene, 75)?),
        ("scene_progressive.jpg", progressive_jpeg_bytes(&scene, 60)?),
        ("scene_half.png", png_bytes(&resize(&scene, 96, 72))?),
        ("scene_adam7.png", adam7_png_bytes(&scene)?),
        ("scene_copy.png", scene_png),
        ("other.png", png_bytes(&other)?),
        ("icon.png", png_bytes(&resize(&scene, 24, 18))?),
        ("flat.png", png_bytes(&flat)?),
    ];
    Ok((v, scene))
}

fn write_all(dir: &Path) -> Result<RgbImage, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (list, scene) = files()?;
    for (name, bytes) in list {
        let p = dir.join(name);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(scene)
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, out] if mode == "generate" => {
            write_all(Path::new(out))?;
            println!("wrote 9 files to {out}");
            Ok(())
        }
        [mode, rest @ ..] if mode == "compare" => {
            let (bin, rest) = crate::sniff::take_bin(rest);
            let [committed] = &rest[..] else {
                return Err(
                    "usage: oracles image-fixtures compare COMMITTED_DIR [--bin PATH]".into(),
                );
            };
            compare(Path::new(committed), &bin)
        }
        _ => Err(
            "usage: oracles image-fixtures generate OUT_DIR | compare COMMITTED_DIR [--bin PATH]"
                .into(),
        ),
    }
}

/// The mean absolute difference per sample of two pictures of one size.
fn mean_error(a: &RgbImage, b: &RgbImage) -> f64 {
    let total: u64 = a
        .as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    total as f64 / a.as_raw().len() as f64
}

fn compare(committed: &Path, bin: &str) -> Result<(), String> {
    let scratch = crate::sniff::Scratch::new("images")?;
    let scene = write_all(&scratch.0)?;
    let mut bad = 0;
    let open = |p: &Path| image::open(p).map_err(|e| format!("{}: {e}", p.display()));
    // Same names, formats and sizes; the flat picture has the same pixels.
    for (name, _) in files()?.0 {
        let (old, new) = (committed.join(name), scratch.0.join(name));
        let (a, b) = (open(&old)?, open(&new)?);
        let same_shape = a.dimensions() == b.dimensions()
            && image::ImageFormat::from_path(&old).ok() == image::ImageFormat::from_path(&new).ok();
        let same_pixels = a.to_rgb8() == b.to_rgb8();
        println!(
            "{name}: {}x{} in both: {same_shape}; same pixels: {same_pixels}",
            b.width(),
            b.height()
        );
        if !same_shape || (name == "flat.png" && !same_pixels) {
            bad += 1;
        }
    }
    // The derived files hold the scene within a tolerance.
    let adam7 = png::Decoder::new(std::io::Cursor::new(
        std::fs::read(scratch.0.join("scene_adam7.png")).map_err(|e| e.to_string())?,
    ));
    let mut reader = adam7.read_info().map_err(|e| e.to_string())?;
    let interlaced = reader.info().interlaced;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("no buffer size")?];
    let frame = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let adam7_ok = interlaced && buf[..frame.buffer_size()] == scene.as_raw()[..];
    println!(
        "png crate: the Adam7 file is interlaced and holds exactly the scene pixels: {adam7_ok}"
    );
    if !adam7_ok {
        bad += 1;
    }
    for (name, limit) in [("scene_q75.jpg", 6.0), ("scene_progressive.jpg", 8.0)] {
        let got = open(&scratch.0.join(name))?.to_rgb8();
        let err = mean_error(&got, &scene);
        println!("{name}: mean error against the scene {err:.2} of 255 (limit {limit})");
        if err >= limit {
            bad += 1;
        }
    }
    let half = open(&scratch.0.join("scene_half.png"))?.to_rgb8();
    let err = mean_error(&half, &resize(&scene, 96, 72));
    println!("scene_half.png: mean error against a resize of the scene {err:.2}");
    if err > 0.0 {
        bad += 1;
    }
    let jpeg_header =
        std::fs::read(scratch.0.join("scene_progressive.jpg")).map_err(|e| e.to_string())?;
    // A progressive JPEG has a SOF2 marker (FF C2).
    let progressive = jpeg_header.windows(2).any(|w| w == [0xFF, 0xC2]);
    println!("scene_progressive.jpg has a SOF2 marker: {progressive}");
    if !progressive {
        bad += 1;
    }
    // What sniff-rs reports.
    let relations = ["looks_like", "duplicate_of", "same_name"];
    let links = |d: &Path| crate::sniff::graph_links(bin, d, &[], &relations, false);
    let (old, new) = (links(committed)?, links(&scratch.0)?);
    if !crate::sniff::report_sets("graph (looks_like, duplicate_of, same_name)", &old, &new) {
        bad += 1;
    }
    if bad > 0 {
        return Err(format!("{bad} checks differ"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adam7_file_reads_back_to_the_picture() {
        let img = ImageBuffer::from_fn(37, 29, |x, y| {
            Rgb([(x * 7) as u8, (y * 9) as u8, (x + y) as u8])
        });
        let bytes = adam7_png_bytes(&img).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        assert!(reader.info().interlaced);
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..frame.buffer_size()], img.as_raw().as_slice());
    }

    #[test]
    fn the_scene_has_a_hash_with_about_half_its_bits_set() {
        let (scene, other) = pictures().unwrap();
        let h = hasher();
        let a = h.hash_image(&DynamicImage::ImageRgb8(scene));
        let b = h.hash_image(&DynamicImage::ImageRgb8(other));
        assert!((24..=40).contains(&ones(&a)));
        assert!(a.dist(&b) >= 20);
    }
}
