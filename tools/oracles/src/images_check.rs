//! `images-check`: the picture decoding and the `looks_like` links of
//! `sniff-rs graph`.
//!
//!   oracles images-check [--bin PATH] [--example PATH] [--png N] [--jpeg N]
//!                        [--groups N] [--break]
//!
//! Run from the repository root, after `cargo +nightly build --release
//! --example image_hash`.
//!
//! 1. PNG: files written in every colour type and bit depth, with and
//!    without Adam7 interlacing, odd sizes (by a PNG writer of this tool,
//!    which uses all five scanline filters). The `png` crate reads each file
//!    back to the source samples. The brightness plane that sniff-rs reads
//!    must equal the one computed here from the source samples, exactly
//!    (ITU-R 601 luma as Pillow computes it; 16-bit samples by their high
//!    byte; sub-byte grey scaled to 8 bits; alpha ignored).
//! 2. JPEG: files written by `jpeg-encoder` (quality, 4:4:4/4:2:2/4:2:0,
//!    progressive, optimised Huffman tables, restart intervals, grey) are
//!    decoded by `zune-jpeg` in luma-only mode; each full 8x8 block's mean
//!    must match the value sniff-rs gets from the DC coefficient alone, to
//!    within 2 levels.
//! 3. Copies: several pictures each saved as PNG, JPEG at three qualities,
//!    progressive JPEG, scaled, brightened and lightly blurred. The graph
//!    must link the copies of one picture (`looks_like`) and never two
//!    pictures; the same pairs are classified with the gradient hash of
//!    `image_hasher` (the dhash of the `imagehash` package) for comparison.
//!
//! The old script used NumPy, Pillow, pypng and imagehash. The pictures are
//! of the same kind as the old ones, drawn by `image_fixtures::smooth_image`.
//! The draws follow Python's `random.Random(5)` as far as that is possible.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;

use image::imageops::FilterType;
use image::{DynamicImage, RgbImage};
use serde_json::Value;

use crate::common::{graph_json, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::{Scratch, run as run_bin};

#[derive(Clone, Copy, PartialEq)]
enum Color {
    Grey,
    Rgb,
    Palette,
    GreyAlpha,
    Rgba,
}

impl Color {
    fn channels(self) -> usize {
        match self {
            Color::Grey | Color::Palette => 1,
            Color::GreyAlpha => 2,
            Color::Rgb => 3,
            Color::Rgba => 4,
        }
    }

    fn code(self) -> u8 {
        match self {
            Color::Grey => 0,
            Color::Rgb => 2,
            Color::Palette => 3,
            Color::GreyAlpha => 4,
            Color::Rgba => 6,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Color::Grey => "grey",
            Color::Rgb => "rgb",
            Color::Palette => "palette",
            Color::GreyAlpha => "greyalpha",
            Color::Rgba => "rgba",
        }
    }
}

/// The samples of a row, packed at `depth` bits each, most significant bit
/// first, padded to a whole byte.
fn pack_row(samples: &[u16], depth: u8) -> Vec<u8> {
    match depth {
        16 => samples.iter().flat_map(|s| s.to_be_bytes()).collect(),
        8 => samples.iter().map(|s| *s as u8).collect(),
        _ => {
            let per_byte = (8 / depth) as usize;
            samples
                .chunks(per_byte)
                .map(|c| {
                    let mut byte = 0u8;
                    for (i, s) in c.iter().enumerate() {
                        byte |= (*s as u8) << (8 - depth as usize * (i + 1));
                    }
                    byte
                })
                .collect()
        }
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i32::from(a), i32::from(b), i32::from(c));
    let p = ia + ib - ic;
    let (pa, pb, pc) = ((p - ia).abs(), (p - ib).abs(), (p - ic).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// One scanline filtered with filter type `kind` (0 none, 1 sub, 2 up, 3
/// average, 4 paeth).
fn filter(kind: u8, row: &[u8], prev: &[u8], bpp: usize) -> Vec<u8> {
    (0..row.len())
        .map(|i| {
            let a = if i >= bpp { row[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            let predictor = match kind {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                _ => paeth(a, b, c),
            };
            row[i].wrapping_sub(predictor)
        })
        .collect()
}

/// The filter with the smallest sum of absolute values, as libpng chooses.
fn best_filter(row: &[u8], prev: &[u8], bpp: usize) -> Vec<u8> {
    let mut best: Option<(u64, Vec<u8>)> = None;
    for kind in 0..5u8 {
        let mut f = filter(kind, row, prev, bpp);
        let cost: u64 = f.iter().map(|v| u64::from((*v as i8).unsigned_abs())).sum();
        if best.as_ref().is_none_or(|(c, _)| cost < *c) {
            f.insert(0, kind);
            best = Some((cost, f));
        }
    }
    best.map(|(_, f)| f).unwrap_or_default()
}

struct PngSpec<'a> {
    w: usize,
    h: usize,
    color: Color,
    depth: u8,
    interlace: bool,
    samples: &'a [u16],
    palette: &'a [[u8; 3]],
}

/// A PNG file. `png` cannot write interlaced images, so this writer does the
/// seven Adam7 passes itself.
fn encode_png(s: &PngSpec) -> Result<Vec<u8>, String> {
    let ch = s.color.channels();
    let bpp = (usize::from(s.depth) * ch).div_ceil(8).max(1);
    const PASSES: [(usize, usize, usize, usize); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let passes: &[(usize, usize, usize, usize)] = if s.interlace {
        &PASSES
    } else {
        &[(0, 0, 1, 1)]
    };
    let mut raw = Vec::new();
    for &(x0, y0, dx, dy) in passes {
        if x0 >= s.w || y0 >= s.h {
            continue;
        }
        let mut prev: Vec<u8> = Vec::new();
        for y in (y0..s.h).step_by(dy) {
            let mut row_samples = Vec::new();
            for x in (x0..s.w).step_by(dx) {
                row_samples
                    .extend_from_slice(&s.samples[(y * s.w + x) * ch..(y * s.w + x + 1) * ch]);
            }
            let row = pack_row(&row_samples, s.depth);
            if prev.is_empty() {
                prev = vec![0; row.len()];
            }
            raw.extend(best_filter(&row, &prev, bpp));
            prev = row;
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
    ihdr.extend((s.w as u32).to_be_bytes());
    ihdr.extend((s.h as u32).to_be_bytes());
    ihdr.extend([s.depth, s.color.code(), 0, 0, u8::from(s.interlace)]);
    chunk(&mut out, b"IHDR", &ihdr);
    if s.color == Color::Palette {
        chunk(&mut out, b"PLTE", &s.palette.concat());
    }
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// The samples that the `png` crate reads back (no transformation).
fn read_png_samples(bytes: &[u8], depth: u8) -> Result<(usize, usize, Vec<u16>), String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("no buffer size")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in buf[..info.buffer_size()].chunks(info.line_size) {
        let samples = info.width as usize * info.color_type.samples();
        match depth {
            16 => out.extend(
                row.chunks(2)
                    .take(samples)
                    .map(|c| u16::from_be_bytes([c[0], c[1]])),
            ),
            8 => out.extend(row.iter().take(samples).map(|b| u16::from(*b))),
            _ => {
                let per = 8 / depth as usize;
                let mask = (1u16 << depth) - 1;
                for i in 0..samples {
                    let byte = row[i / per];
                    let shift = 8 - depth as usize * (i % per + 1);
                    out.push((u16::from(byte) >> shift) & mask);
                }
            }
        }
    }
    Ok((info.width as usize, info.height as usize, out))
}

fn luma8(r: u32, g: u32, b: u32) -> u8 {
    ((r * 19595 + g * 38470 + b * 7471 + 0x8000) >> 16) as u8
}

/// A PNG case: the file, and the brightness plane that a reader must find.
struct PngCase {
    label: String,
    w: usize,
    h: usize,
    want: Vec<u8>,
}

fn png_case(rng: &mut PyRandom, path: &Path, broken: bool) -> Result<PngCase, String> {
    let color = *rng.choice(&[
        Color::Grey,
        Color::Rgb,
        Color::Palette,
        Color::GreyAlpha,
        Color::Rgba,
    ]);
    let depths: &[u8] = match color {
        Color::Grey => &[1, 2, 4, 8, 16],
        Color::Rgb | Color::GreyAlpha | Color::Rgba => &[8, 16],
        Color::Palette => &[1, 2, 4, 8],
    };
    let depth = *rng.choice(depths);
    let w = rng.randint(32, 90);
    let h = rng.randint(32, 70);
    let interlace = rng.random() < 0.5;
    let ch = color.channels();
    let top = (1i64 << depth) - 1;
    // Smooth-ish samples so the filters (sub, up, average, paeth) all get used.
    let mut walker = PyRandom::new(rng.randint(0, 1 << 30) as u32);
    let mut pix: Vec<u16> = Vec::with_capacity(w * h * ch);
    for y in 0..h {
        let mut run = 0i64;
        for _ in 0..w * ch {
            run += walker.randint_i(-3, 3);
            pix.push((run + y as i64 * 2 + top / 2).clamp(0, top) as u16);
        }
    }
    let mut palette: Vec<[u8; 3]> = Vec::new();
    if color == Color::Palette {
        let n = (1usize << depth).min(256);
        for _ in 0..n {
            palette.push([
                rng.randint(0, 255) as u8,
                rng.randint(0, 255) as u8,
                rng.randint(0, 255) as u8,
            ]);
        }
        for p in &mut pix {
            *p %= n as u16;
        }
    }
    let bytes = encode_png(&PngSpec {
        w,
        h,
        color,
        depth,
        interlace,
        samples: &pix,
        palette: &palette,
    })?;
    // The independent reader must read the source samples back.
    let (rw, rh, back) = read_png_samples(&bytes, depth)?;
    if (rw, rh) != (w, h) || back != pix {
        return Err(format!(
            "{}: the png crate does not read the written samples",
            path.display()
        ));
    }
    write(path, &bytes)?;
    let mut want = Vec::with_capacity(w * h);
    for px in pix.chunks(ch) {
        let high = |v: u16| {
            if depth == 16 {
                u32::from(v >> 8)
            } else {
                u32::from(v)
            }
        };
        want.push(match color {
            Color::Grey if depth == 16 => high(px[0]) as u8,
            Color::Grey if depth < 8 => (u32::from(px[0]) * 255 / top as u32) as u8,
            Color::Grey | Color::GreyAlpha => high(px[0]) as u8,
            Color::Palette => {
                let rgb = palette[px[0] as usize];
                luma8(u32::from(rgb[0]), u32::from(rgb[1]), u32::from(rgb[2]))
            }
            Color::Rgb | Color::Rgba => luma8(high(px[0]), high(px[1]), high(px[2])),
        });
    }
    if broken && !want.is_empty() {
        want[0] = want[0].wrapping_add(1);
    }
    Ok(PngCase {
        label: format!(
            "{}/{}/{}/{w}x{h}",
            color.name(),
            depth,
            if interlace { "adam7" } else { "plain" }
        ),
        w,
        h,
        want,
    })
}

type Probe = BTreeMap<String, Value>;

fn probe(example: &str, files: &[String], plane: bool) -> Result<Probe, String> {
    let mut args: Vec<&str> = Vec::new();
    if plane {
        args.push("--plane");
    }
    args.extend(files.iter().map(String::as_str));
    let out = run_bin(example, &args)?;
    let mut map = BTreeMap::new();
    for l in out.lines() {
        let v: Value = serde_json::from_str(l).map_err(|e| e.to_string())?;
        let name = Path::new(text(&v, "file"))
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        map.insert(name, v);
    }
    Ok(map)
}

fn luma_of(v: &Value) -> Vec<u8> {
    items(v, "luma")
        .iter()
        .map(|n| n.as_u64().unwrap_or(0) as u8)
        .collect()
}

fn jpeg_bytes(
    img: &RgbImage,
    gray: bool,
    quality: u8,
    progressive: bool,
    optimize: bool,
    sampling: Option<jpeg_encoder::SamplingFactor>,
    restart: Option<u16>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality);
    enc.set_progressive(progressive);
    enc.set_optimized_huffman_tables(optimize);
    if let Some(s) = sampling {
        enc.set_sampling_factor(s);
    }
    if let Some(r) = restart {
        enc.set_restart_interval(r);
    }
    let (w, h) = (img.width() as u16, img.height() as u16);
    if gray {
        let luma = DynamicImage::ImageRgb8(img.clone()).to_luma8();
        enc.encode(luma.as_raw(), w, h, jpeg_encoder::ColorType::Luma)
    } else {
        enc.encode(img.as_raw(), w, h, jpeg_encoder::ColorType::Rgb)
    }
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// The luma plane of a JPEG as `zune-jpeg` decodes it in luma-only mode.
fn decode_luma(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().map_err(|e| format!("{e:?}"))?;
    let info = decoder.info().ok_or("no image info")?;
    Ok((usize::from(info.width), usize::from(info.height), pixels))
}

/// The brightness that a JPEG encoder starts from: ITU-R 601 luma for a
/// colour picture, and the grey conversion of the `image` crate for a grey
/// one (that is the plane that `jpeg_bytes` encodes).
fn source_luma(img: &RgbImage, gray: bool) -> Vec<u8> {
    if gray {
        DynamicImage::ImageRgb8(img.clone()).to_luma8().into_raw()
    } else {
        img.pixels()
            .map(|p| luma8(u32::from(p.0[0]), u32::from(p.0[1]), u32::from(p.0[2])))
            .collect()
    }
}

/// The largest difference between the mean of a full 8x8 block of one plane
/// and the mean of the same block of the other.
fn worst_block_error(a: &[u8], b: &[u8], w: usize, h: usize) -> f64 {
    let mean = |p: &[u8], bx: usize, by: usize| -> f64 {
        let mut sum = 0u32;
        for y in 0..8 {
            for x in 0..8 {
                sum += u32::from(p[(by * 8 + y) * w + bx * 8 + x]);
            }
        }
        f64::from(sum) / 64.0
    };
    let mut worst = 0.0f64;
    for by in 0..h / 8 {
        for bx in 0..w / 8 {
            worst = worst.max((mean(a, bx, by) - mean(b, bx, by)).abs());
        }
    }
    worst
}

fn png_bytes(img: &RgbImage) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType as Filter, PngEncoder};
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Default, Filter::Adaptive)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["example", "png", "jpeg", "groups"])?;
    let example = opts
        .get("example")
        .unwrap_or("target/release/examples/image_hash")
        .to_string();
    let (n_png, n_jpeg, n_groups) = (
        opts.num("png", 150)?,
        opts.num("jpeg", 150)?,
        opts.num("groups", 12)?,
    );
    let scratch = Scratch::new("images")?;
    let tmp = &scratch.0;
    let mut rng = PyRandom::new(5);
    let mut bad = 0;

    // 1. PNG planes.
    let mut cases: BTreeMap<String, PngCase> = BTreeMap::new();
    for i in 0..n_png {
        let name = format!("p{i}.png");
        let case = png_case(&mut rng, &tmp.join(&name), opts.broken && i == 0)?;
        cases.insert(name, case);
    }
    let names: Vec<String> = cases
        .keys()
        .map(|n| tmp.join(n).to_string_lossy().to_string())
        .collect();
    let got = probe(&example, &names, true)?;
    let mut wrong = 0;
    let mut by_mode: BTreeSet<String> = BTreeSet::new();
    for (n, case) in &cases {
        by_mode.insert(case.label.split('/').take(3).collect::<Vec<_>>().join("/"));
        let g = &got[n];
        let same_size =
            g["w"].as_u64() == Some(case.w as u64) && g["h"].as_u64() == Some(case.h as u64);
        if !same_size || luma_of(g) != case.want {
            wrong += 1;
            if wrong <= 5 {
                println!("PNG DIFF {}", case.label);
            }
        }
    }
    println!(
        "PNG: {}/{n_png} planes exact ({} colour/depth/interlace modes)",
        n_png - wrong,
        by_mode.len()
    );
    bad += wrong;

    // 2. JPEG block means.
    struct JpegCase {
        desc: String,
        w: usize,
        h: usize,
        luma: Vec<u8>,
    }
    let mut jcases: BTreeMap<String, JpegCase> = BTreeMap::new();
    let mut writer_faults: Vec<String> = Vec::new();
    for i in 0..n_jpeg {
        let gray = rng.random() < 0.15;
        let w = rng.randint(72, 260);
        let h = rng.randint(64, 220);
        let img = crate::image_fixtures::smooth_image(&mut rng, w as u32, h as u32);
        let quality = *rng.choice(&[10u8, 30, 50, 75, 90, 95]);
        let progressive = rng.random() < 0.4;
        let optimize = rng.random() < 0.4;
        let sampling = if gray {
            None
        } else {
            Some(*rng.choice(&[
                jpeg_encoder::SamplingFactor::R_4_4_4,
                jpeg_encoder::SamplingFactor::R_4_2_2,
                jpeg_encoder::SamplingFactor::R_4_2_0,
            ]))
        };
        let restart = if rng.random() < 0.3 {
            Some(rng.randint(1, 9) as u16)
        } else {
            None
        };
        let bytes = jpeg_bytes(
            &img,
            gray,
            quality,
            progressive,
            optimize,
            sampling,
            restart,
        )?;
        let name = format!("j{i}.jpg");
        write(&tmp.join(&name), &bytes)?;
        let (dw, dh, luma) = decode_luma(&bytes)?;
        if (dw, dh) != (w, h) {
            return Err(format!("{name}: zune-jpeg reads {dw}x{dh}, not {w}x{h}"));
        }
        // The encoder must have written a good file. With optimised Huffman
        // tables, `jpeg-encoder` 0.7.1 sometimes writes a symbol that its
        // table has no code for (a `debug_assert!` in its source says so).
        // The file is then corrupt, and a decoder reads noise. Such a file
        // is no test of sniff-rs, so it is counted and left out.
        // A good file decodes to a plane whose every 8x8 block is near the
        // source (quantisation moves a block mean by a few levels at most).
        if worst_block_error(&luma, &source_luma(&img, gray), w, h) > 20.0 {
            writer_faults.push(format!(
                "{name} (optimize={optimize} progressive={progressive})"
            ));
            continue;
        }
        let desc = format!(
            "quality={quality} progressive={progressive} optimize={optimize} restart={restart:?} gray={gray} {w}x{h}"
        );
        jcases.insert(name, JpegCase { desc, w, h, luma });
    }
    let names: Vec<String> = jcases
        .keys()
        .map(|n| tmp.join(n).to_string_lossy().to_string())
        .collect();
    let got = probe(&example, &names, true)?;
    let (mut wrong, mut worst) = (0, 0.0f64);
    for (n, c) in &jcases {
        let g = &got[n];
        let (bw, bh) = (c.w.div_ceil(8), c.h.div_ceil(8));
        let ours = luma_of(g);
        let mut ok = g["w"].as_u64() == Some(bw as u64)
            && g["h"].as_u64() == Some(bh as u64)
            && ours.len() == bw * bh;
        if ok {
            let mut diff = 0.0f64;
            for by in 0..c.h / 8 {
                for bx in 0..c.w / 8 {
                    let mut sum = 0u32;
                    for y in 0..8 {
                        for x in 0..8 {
                            sum += u32::from(c.luma[(by * 8 + y) * c.w + bx * 8 + x]);
                        }
                    }
                    let mean = f64::from(sum) / 64.0;
                    diff = diff.max((f64::from(ours[by * bw + bx]) - mean).abs());
                }
            }
            worst = worst.max(diff);
            ok = diff <= 2.0;
        }
        if !ok || (opts.broken && n == "j0.jpg") {
            wrong += 1;
            if wrong <= 5 {
                println!("JPEG DIFF {n} {}", c.desc);
            }
        }
    }
    println!(
        "JPEG: {}/{} block-mean planes within 2 levels (worst {worst:.2}); \
         {} of the {n_jpeg} files left out because the encoder wrote a corrupt file",
        jcases.len() - wrong,
        jcases.len(),
        writer_faults.len()
    );
    let plain = writer_faults
        .iter()
        .filter(|f| f.contains("optimize=false"))
        .count();
    println!(
        "  {} of the {} corrupt files were written with optimised tables and {plain} without",
        writer_faults.len() - plain,
        writer_faults.len()
    );
    for f in writer_faults.iter().take(3) {
        println!("  corrupt file from the encoder: {f}");
    }
    bad += wrong;

    // 3. Copies.
    let folder = tmp.join("copies");
    let mut truth: BTreeMap<String, usize> = BTreeMap::new();
    for gidx in 0..n_groups {
        let w = rng.randint(180, 320) as u32;
        let h = rng.randint(140, 260) as u32;
        let src = crate::image_fixtures::smooth_image(&mut rng, w, h);
        let bright = {
            let mut b = src.clone();
            for p in b.pixels_mut() {
                for c in &mut p.0 {
                    *c = (f32::from(*c) * 1.06).round().clamp(0.0, 255.0) as u8;
                }
            }
            b
        };
        let variants: Vec<(&str, Vec<u8>)> = vec![
            ("orig.png", png_bytes(&src)?),
            (
                "q90.jpg",
                jpeg_bytes(&src, false, 90, false, false, None, None)?,
            ),
            (
                "q50.jpg",
                jpeg_bytes(&src, false, 50, false, false, None, None)?,
            ),
            (
                "q20.jpg",
                jpeg_bytes(&src, false, 20, false, false, None, None)?,
            ),
            (
                "prog.jpg",
                jpeg_bytes(&src, false, 75, true, false, None, None)?,
            ),
            (
                "half.png",
                png_bytes(&image::imageops::resize(
                    &src,
                    w / 2,
                    h / 2,
                    FilterType::Lanczos3,
                ))?,
            ),
            ("bright.png", png_bytes(&bright)?),
            ("blur.png", png_bytes(&image::imageops::blur(&src, 1.2))?),
        ];
        for (name, bytes) in variants {
            let file = format!("g{gidx}_{name}");
            write(&folder.join(&file), bytes)?;
            truth.insert(file, gidx);
        }
    }
    let doc = graph_json(&opts.bin, &folder, &[])?;
    let linked: BTreeSet<(String, String)> = items(&doc, "links")
        .iter()
        .filter(|l| text(l, "relation") == "looks_like")
        .map(|l| {
            let (a, b) = (text(l, "source").to_string(), text(l, "target").to_string());
            if a <= b { (a, b) } else { (b, a) }
        })
        .collect();
    let all: Vec<String> = truth.keys().cloned().collect();
    let mut same: BTreeSet<(String, String)> = BTreeSet::new();
    for a in &all {
        for b in &all {
            if a < b && truth[a] == truth[b] {
                same.insert((a.clone(), b.clone()));
            }
        }
    }
    let wrong_links: Vec<&(String, String)> = linked.difference(&same).collect();
    let paths: Vec<String> = all
        .iter()
        .map(|n| folder.join(n).to_string_lossy().to_string())
        .collect();
    let got = probe(&example, &paths, false)?;
    let hashes: BTreeMap<&String, u64> = all
        .iter()
        .filter_map(|n| {
            got[n]["hash"]
                .as_str()
                .and_then(|h| u64::from_str_radix(h, 16).ok())
                .map(|h| (n, h))
        })
        .collect();
    let bits = |a: &String, b: &String| (hashes[a] ^ hashes[b]).count_ones();
    // The rule: link two pictures whose hashes differ in at most 5 bits, each
    // picture to its five closest. So every link is within 5 bits; a picture
    // with five or fewer such partners has a link to each; one with more has
    // at least five.
    let too_far = linked
        .iter()
        .filter(|(a, b)| !hashes.contains_key(a) || !hashes.contains_key(b) || bits(a, b) > 5)
        .count();
    let mut missing = 0;
    let pair = |a: &String, b: &String| {
        if a <= b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        }
    };
    for a in hashes.keys() {
        let partners: Vec<&&String> = hashes
            .keys()
            .filter(|b| *b != a && bits(a, b) <= 5)
            .collect();
        let have = partners
            .iter()
            .filter(|b| linked.contains(&pair(a, b)))
            .count();
        if (partners.len() <= 5 && have != partners.len()) || (partners.len() > 5 && have < 5) {
            missing += 1;
        }
    }
    // The gradient hash of `image_hasher` (the dhash of the `imagehash` package).
    let hasher = image_hasher::HasherConfig::new()
        .hash_alg(image_hasher::HashAlg::Gradient)
        .hash_size(8, 8)
        .resize_filter(FilterType::Lanczos3)
        .to_hasher();
    let mut gradient: BTreeMap<&String, image_hasher::ImageHash> = BTreeMap::new();
    for n in &all {
        let img = image::open(folder.join(n)).map_err(|e| format!("{n}: {e}"))?;
        gradient.insert(n, hasher.hash_image(&img));
    }
    let mut ih: BTreeSet<(String, String)> = BTreeSet::new();
    for a in &all {
        for b in &all {
            if a < b && gradient[a].dist(&gradient[b]) <= 5 {
                ih.insert((a.clone(), b.clone()));
            }
        }
    }
    println!(
        "copies: {}/{} pictures hashed; {} looks_like links, {} between copies of one picture and {} between different pictures; \
         {too_far} beyond 5 bits; {missing} pictures missing a link the rule asks for; \
         image_hasher gradient hash (<=5 bits) finds {} of the {} copy pairs and {} wrong",
        hashes.len(),
        all.len(),
        linked.len(),
        linked.intersection(&same).count(),
        wrong_links.len(),
        ih.intersection(&same).count(),
        same.len(),
        ih.difference(&same).count()
    );
    if too_far > 0 || missing > 0 || wrong_links.len() as f64 > 0.02 * linked.len() as f64 {
        bad += 1;
    }
    if !wrong_links.is_empty() {
        println!(
            "  between different pictures: {:?}",
            &wrong_links[..wrong_links.len().min(4)]
        );
    }
    println!(
        "{}",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} problem(s)")
        }
    );
    verdict(bad, "problem(s)")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `png` crate reads back what the writer wrote, for every colour
    /// type, every bit depth, plain and Adam7, and the five scanline filters
    /// are all used.
    #[test]
    fn the_png_writer_round_trips_through_the_png_crate() {
        let mut rng = PyRandom::new(9);
        let mut modes = 0;
        for (color, depths) in [
            (Color::Grey, &[1u8, 2, 4, 8, 16][..]),
            (Color::Rgb, &[8, 16]),
            (Color::Palette, &[1, 2, 4, 8]),
            (Color::GreyAlpha, &[8, 16]),
            (Color::Rgba, &[8, 16]),
        ] {
            for &depth in depths {
                for interlace in [false, true] {
                    let (w, h) = (rng.randint(9, 40), rng.randint(9, 30));
                    let top = (1i64 << depth) - 1;
                    let n = if color == Color::Palette {
                        (1usize << depth).min(256)
                    } else {
                        usize::MAX
                    };
                    let samples: Vec<u16> = (0..w * h * color.channels())
                        .map(|i| {
                            let v = ((i as i64 * 7 + (i as i64 / w as i64) * 3) % (top + 1)) as u16;
                            if color == Color::Palette {
                                v % n as u16
                            } else {
                                v
                            }
                        })
                        .collect();
                    let palette: Vec<[u8; 3]> = (0..n.min(256))
                        .map(|i| [i as u8, (i * 3) as u8, (i * 5) as u8])
                        .collect();
                    let bytes = encode_png(&PngSpec {
                        w,
                        h,
                        color,
                        depth,
                        interlace,
                        samples: &samples,
                        palette: &palette,
                    })
                    .unwrap();
                    let (rw, rh, back) = read_png_samples(&bytes, depth).unwrap();
                    assert_eq!((rw, rh), (w, h));
                    assert!(back == samples, "{} {depth} {interlace}", color.name());
                    modes += 1;
                }
            }
        }
        assert_eq!(modes, 30);
    }

    #[test]
    fn the_five_filters_are_chosen_by_their_cost() {
        let prev = [10u8, 20, 30, 40];
        // A row equal to the one above is best coded as `up` (2).
        assert_eq!(best_filter(&prev, &prev, 1)[0], 2);
        // A constant ramp is best coded as `sub` (1).
        assert_eq!(best_filter(&[5, 6, 7, 8], &[0, 0, 0, 0], 1)[0], 1);
        for kind in 0..5u8 {
            assert_eq!(filter(kind, &prev, &prev, 1).len(), 4);
        }
    }

    #[test]
    fn luma_follows_itu_601_with_rounding() {
        assert_eq!(luma8(255, 255, 255), 255);
        assert_eq!(luma8(0, 0, 0), 0);
        assert_eq!(luma8(255, 0, 0), 76);
        assert_eq!(luma8(0, 255, 0), 150);
        assert_eq!(luma8(0, 0, 255), 29);
    }

    /// `zune-jpeg` reads a JPEG written by `jpeg-encoder`, in luma-only mode,
    /// to a plane that is near the source picture's brightness.
    #[test]
    fn a_jpeg_decodes_to_its_luma_plane() {
        let mut rng = PyRandom::new(2);
        let img = crate::image_fixtures::smooth_image(&mut rng, 96, 80);
        for (progressive, sampling) in [
            (false, Some(jpeg_encoder::SamplingFactor::R_4_2_0)),
            (true, Some(jpeg_encoder::SamplingFactor::R_4_4_4)),
            (false, None),
        ] {
            let gray = sampling.is_none();
            let bytes = jpeg_bytes(&img, gray, 90, progressive, false, sampling, Some(3)).unwrap();
            let (w, h, luma) = decode_luma(&bytes).unwrap();
            assert_eq!((w, h), (96, 80));
            let want = DynamicImage::ImageRgb8(img.clone()).to_luma8();
            let mean_error: f64 = luma
                .iter()
                .zip(want.as_raw())
                .map(|(a, b)| (f64::from(*a) - f64::from(*b)).abs())
                .sum::<f64>()
                / luma.len() as f64;
            assert!(mean_error < 8.0, "{mean_error}");
        }
    }
}
