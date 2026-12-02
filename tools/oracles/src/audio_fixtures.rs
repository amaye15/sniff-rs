//! `audio-fixtures`: `tests/fixtures/edge_graph_audio/`.
//!
//! A few short silent tracks with tags: five tracks of one album by "Sigur
//! Rós" (ID3v2.4 UTF-8, ID3v2.3 UTF-16, ID3v2.2 Latin-1, FLAC, Ogg Vorbis),
//! three of "Kid A" by Radiohead (M4A, Opus, an MP3 with only an ID3v1
//! trailer), and one track that shares nothing.
//!
//!   oracles audio-fixtures generate OUT_DIR
//!   oracles audio-fixtures compare COMMITTED_DIR [--bin target/release/sniff-rs]
//!
//! The old script made the silent clips with `ffmpeg` and wrote the tags with
//! `mutagen`. This port writes the silent frames itself for MP3, FLAC, Opus
//! (in Ogg pages) and AAC (in an MP4 box tree). The Vorbis clip is
//! `data/silence_vorbis.ogg`, a silent Vorbis stream from the old fixture,
//! because a Vorbis setup header cannot be written by hand in a few lines.
//! All tags are written with `lofty`, except the two that the old script
//! wrote by hand (the ID3v2.2 tag and the ID3v1 trailer).
//!
//! `compare` generates into a scratch folder and checks:
//! - `symphonia`, an independent decoder, decodes the MP3, FLAC, Vorbis and
//!   AAC clips to silence (every sample within 0.001), and the `ogg` crate
//!   reads every page and packet of the Opus clip (it checks each CRC);
//! - `lofty` reads back the artist and album that the table gives, from each
//!   generated file;
//! - `sniff-rs graph` gives the same `metadata` links, with their evidence,
//!   for the generated folder and the committed folder.
//!
//! The committed files are not replaced.

use std::path::Path;

use lofty::TextEncoding;
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::tag::{Accessor, Tag, TagExt};

const ARTIST: &str = "Sigur Rós";
const ALBUM: &str = "Ágætis byrjun";

// ---- the silent clips ----

/// 13 frames of MPEG-1 Layer III, 128 kbit/s, 48 kHz, stereo, with all
/// side information and data zero: 312 ms of silence.
pub(crate) fn mp3_clip() -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..13 {
        out.extend([0xFF, 0xFB, 0x94, 0x00]);
        out.extend(std::iter::repeat_n(0u8, 384 - 4));
    }
    out
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// FLAC, 48 kHz, stereo, 16 bits, 14,400 samples (0.3 s) as constant
/// subframes of zero.
pub(crate) fn flac_clip() -> Vec<u8> {
    let total: u64 = 14_400;
    let mut out = b"fLaC".to_vec();
    // STREAMINFO, the last metadata block, 34 bytes.
    out.extend([0x80, 0, 0, 34]);
    out.extend(4096u16.to_be_bytes());
    out.extend(4096u16.to_be_bytes());
    out.extend([0, 0, 0]); // smallest frame: unknown
    out.extend([0, 0, 0]); // largest frame: unknown
    let packed: u64 = (48_000u64 << 44) | (1u64 << 41) | (15u64 << 36) | total;
    out.extend(packed.to_be_bytes());
    out.extend([0u8; 16]); // MD5 of the audio: not given
    let mut done = 0u64;
    let mut frame_number = 0u8;
    while done < total {
        let size = (total - done).min(4096);
        let mut f = vec![0xFF, 0xF8];
        // Block size code (12: 4096; 7: 16 bits at the end of the header),
        // sample rate code 10 (48 kHz).
        f.push(if size == 4096 { 0xCA } else { 0x7A });
        // Two independent channels, 16 bits per sample.
        f.push(0x18);
        f.push(frame_number);
        if size != 4096 {
            f.extend(((size - 1) as u16).to_be_bytes());
        }
        f.push(crc8(&f));
        // Each channel: a subframe header (constant) and a 16-bit value.
        f.extend([0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
        f.extend(crc16(&f).to_be_bytes());
        out.extend(f);
        done += size;
        frame_number += 1;
    }
    out
}

fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// One Ogg page that holds whole packets.
fn ogg_page(kind: u8, granule: i64, serial: u32, seq: u32, packets: &[Vec<u8>]) -> Vec<u8> {
    let mut lacing = Vec::new();
    for p in packets {
        lacing.extend(std::iter::repeat_n(255u8, p.len() / 255));
        lacing.push((p.len() % 255) as u8);
    }
    let mut page = b"OggS".to_vec();
    page.push(0);
    page.push(kind);
    page.extend(granule.to_le_bytes());
    page.extend(serial.to_le_bytes());
    page.extend(seq.to_le_bytes());
    page.extend([0u8; 4]);
    page.push(lacing.len() as u8);
    page.extend(&lacing);
    for p in packets {
        page.extend(p);
    }
    let crc = ogg_crc(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

/// Ogg Opus: 15 packets of 20 ms, each the 3-byte silence frame of a
/// stereo CELT stream, with 312 samples of pre-skip.
pub(crate) fn opus_clip() -> Vec<u8> {
    let serial = 0x0A0B_0C0D;
    let mut head = b"OpusHead".to_vec();
    head.extend([1, 2]); // version, channels
    head.extend(312u16.to_le_bytes()); // pre-skip
    head.extend(48_000u32.to_le_bytes());
    head.extend(0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family
    let mut tags = b"OpusTags".to_vec();
    let vendor = b"oracles";
    tags.extend((vendor.len() as u32).to_le_bytes());
    tags.extend(vendor);
    tags.extend(0u32.to_le_bytes());
    let audio: Vec<Vec<u8>> = (0..15).map(|_| vec![0xFC, 0xFF, 0xFE]).collect();
    let mut out = ogg_page(0x02, 0, serial, 0, &[head]);
    out.extend(ogg_page(0x00, 0, serial, 1, &[tags]));
    out.extend(ogg_page(0x04, 312 + 15 * 960, serial, 2, &audio));
    out
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(body);
    out
}

fn full(kind: &[u8; 4], flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = flags.to_be_bytes().to_vec(); // version 0, then 24 bits of flags
    b.extend(body);
    bx(kind, &b)
}

/// AAC-LC, 48 kHz, stereo, in an MP4 file: 15 frames of 1,024 samples, each
/// the 6-byte silent frame of a stereo AAC stream.
pub(crate) fn m4a_clip() -> Vec<u8> {
    const FRAME: [u8; 6] = [0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];
    let n: u32 = 15;
    let duration = n * 1024;
    let ftyp = bx(
        b"ftyp",
        &[b"M4A ".as_slice(), &[0; 4], b"M4A mp42isom"].concat(),
    );
    let build_moov = |chunk_offset: u32| {
        let mut mvhd = vec![0u8; 8]; // creation and modification times
        mvhd.extend(48_000u32.to_be_bytes());
        mvhd.extend(duration.to_be_bytes());
        mvhd.extend(0x0001_0000u32.to_be_bytes()); // rate
        mvhd.extend(0x0100u16.to_be_bytes()); // volume
        mvhd.extend([0u8; 10]);
        let matrix = [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
        matrix.iter().for_each(|m| mvhd.extend(m.to_be_bytes()));
        mvhd.extend([0u8; 24]);
        mvhd.extend(2u32.to_be_bytes()); // next track
        let mut tkhd = vec![0u8; 8];
        tkhd.extend(1u32.to_be_bytes()); // track id
        tkhd.extend([0u8; 4]);
        tkhd.extend(duration.to_be_bytes());
        tkhd.extend([0u8; 8]);
        tkhd.extend([0u8; 4]); // layer, alternate group
        tkhd.extend(0x0100u16.to_be_bytes());
        tkhd.extend([0u8; 2]);
        matrix.iter().for_each(|m| tkhd.extend(m.to_be_bytes()));
        tkhd.extend([0u8; 8]); // width, height
        let mut mdhd = vec![0u8; 8];
        mdhd.extend(48_000u32.to_be_bytes());
        mdhd.extend(duration.to_be_bytes());
        mdhd.extend(0x55C4u16.to_be_bytes()); // "und"
        mdhd.extend([0u8; 2]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend(b"soun");
        hdlr.extend([0u8; 12]);
        hdlr.extend(b"SoundHandler\0");
        let url = full(b"url ", 1, &[]);
        let dref = full(b"dref", 0, &[&1u32.to_be_bytes()[..], &url].concat());
        let dinf = bx(b"dinf", &dref);
        // The AudioSpecificConfig: AAC-LC, 48 kHz, two channels.
        let esds_body = [
            &[0x03, 0x19, 0, 0, 0][..],
            &[0x04, 0x11, 0x40, 0x15, 0, 0, 0],
            &[0u8; 8],
            &[0x05, 0x02, 0x11, 0x90],
            &[0x06, 0x01, 0x02],
        ]
        .concat();
        let esds = full(b"esds", 0, &esds_body);
        let mut mp4a = vec![0u8; 6];
        mp4a.extend(1u16.to_be_bytes()); // data reference
        mp4a.extend([0u8; 8]);
        mp4a.extend(2u16.to_be_bytes()); // channels
        mp4a.extend(16u16.to_be_bytes()); // sample size
        mp4a.extend([0u8; 4]);
        mp4a.extend((48_000u32 << 16).to_be_bytes());
        mp4a.extend(esds);
        let stsd = full(
            b"stsd",
            0,
            &[&1u32.to_be_bytes()[..], &bx(b"mp4a", &mp4a)].concat(),
        );
        let stts = full(
            b"stts",
            0,
            &[
                &1u32.to_be_bytes()[..],
                &n.to_be_bytes(),
                &1024u32.to_be_bytes(),
            ]
            .concat(),
        );
        let stsc = full(
            b"stsc",
            0,
            &[
                &1u32.to_be_bytes()[..],
                &1u32.to_be_bytes(),
                &n.to_be_bytes(),
                &1u32.to_be_bytes(),
            ]
            .concat(),
        );
        let mut stsz_body = vec![0u8; 4];
        stsz_body.extend(n.to_be_bytes());
        for _ in 0..n {
            stsz_body.extend((FRAME.len() as u32).to_be_bytes());
        }
        let stsz = full(b"stsz", 0, &stsz_body);
        let stco = full(
            b"stco",
            0,
            &[&1u32.to_be_bytes()[..], &chunk_offset.to_be_bytes()].concat(),
        );
        let stbl = bx(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let smhd = full(b"smhd", 0, &[0u8; 4]);
        let minf = bx(b"minf", &[smhd, dinf, stbl].concat());
        let mdia = bx(
            b"mdia",
            &[full(b"mdhd", 0, &mdhd), full(b"hdlr", 0, &hdlr), minf].concat(),
        );
        let trak = bx(b"trak", &[full(b"tkhd", 3, &tkhd), mdia].concat());
        bx(b"moov", &[full(b"mvhd", 0, &mvhd), trak].concat())
    };
    let moov_len = build_moov(0).len();
    let offset = (ftyp.len() + moov_len + 8) as u32;
    let moov = build_moov(offset);
    let mdat_body: Vec<u8> = (0..n).flat_map(|_| FRAME).collect();
    [ftyp, moov, bx(b"mdat", &mdat_body)].concat()
}

pub(crate) fn vorbis_clip() -> Vec<u8> {
    include_bytes!("../data/silence_vorbis.ogg").to_vec()
}

// ---- the tags ----

pub(crate) fn syncsafe(n: usize) -> [u8; 4] {
    [
        ((n >> 21) & 0x7F) as u8,
        ((n >> 14) & 0x7F) as u8,
        ((n >> 7) & 0x7F) as u8,
        (n & 0x7F) as u8,
    ]
}

fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

/// A hand-written ID3v2.2 tag in front of the audio: frames TP1, TAL, TT2,
/// each with a Latin-1 text.
fn id3v22_mp3(audio: &[u8]) -> Vec<u8> {
    let mut frames = Vec::new();
    for (id, text) in [("TP1", ARTIST), ("TAL", ALBUM), ("TT2", "Svefn-g-englar")] {
        let mut payload = vec![0u8];
        payload.extend(latin1(text));
        frames.extend(id.as_bytes());
        frames.extend(&(payload.len() as u32).to_be_bytes()[1..]);
        frames.extend(payload);
    }
    let mut out = b"ID3\x02\x00\x00".to_vec();
    out.extend(syncsafe(frames.len()));
    out.extend(frames);
    out.extend(audio);
    out
}

/// An ID3v1 trailer: "TAG", title, artist and album of 30 bytes each, a
/// year, a comment and a genre.
pub(crate) fn id3v1_trailer(artist: &str, album: &str) -> Vec<u8> {
    let field = |s: &str| {
        let mut v = latin1(s);
        v.resize(30, 0);
        v
    };
    let mut out = b"TAG".to_vec();
    out.extend(field("t"));
    out.extend(field(artist));
    out.extend(field(album));
    out.extend(b"2020");
    out.extend([0u8; 30]);
    out.push(0);
    out
}

fn write_id3v2(path: &Path, v23: bool, utf16: bool, frames: &[(&str, &str)]) -> Result<(), String> {
    let mut tag = Id3v2Tag::new();
    let encoding = if utf16 {
        TextEncoding::UTF16
    } else {
        TextEncoding::UTF8
    };
    for (id, text) in frames {
        let id = FrameId::new(id.to_string()).map_err(|e| e.to_string())?;
        tag.insert(Frame::Text(TextInformationFrame::new(
            id,
            encoding,
            text.to_string(),
        )));
    }
    let options = WriteOptions::default().use_id3v23(v23);
    tag.save_to_path(path, options).map_err(|e| e.to_string())
}

/// Vorbis comments, an MP4 `ilst` or the like, by the generic route.
fn write_generic(
    path: &Path,
    artist: &str,
    album: &str,
    title: Option<&str>,
) -> Result<(), String> {
    let mut tagged = lofty::read_from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let kind = tagged.primary_tag_type();
    let mut tag = Tag::new(kind);
    tag.set_artist(artist.to_string());
    tag.set_album(album.to_string());
    if let Some(t) = title {
        tag.set_title(t.to_string());
    }
    tagged.insert_tag(tag);
    tagged
        .save_to_path(path, WriteOptions::default())
        .map_err(|e| e.to_string())
}

/// One track: its file name, and the artist and album that a reader finds.
const TRACKS: [(&str, &str, &str); 9] = [
    ("sigur_01.mp3", ARTIST, ALBUM),
    ("sigur_02.mp3", ARTIST, ALBUM),
    ("sigur_03.mp3", ARTIST, ALBUM),
    ("sigur_04.flac", ARTIST, ALBUM),
    ("sigur_05.ogg", ARTIST, ALBUM),
    ("radiohead_01.m4a", "Radiohead", "Kid A"),
    ("radiohead_02.opus", "Radiohead", "Kid A"),
    ("radiohead_03.mp3", "Radiohead", "Kid A"),
    ("alone.mp3", "Lone Wolf Quartet", "Nobody Else"),
];

fn write_all(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let put = |name: &str, bytes: Vec<u8>| {
        std::fs::write(dir.join(name), bytes).map_err(|e| format!("{name}: {e}"))
    };
    let mp3 = mp3_clip();
    put("sigur_01.mp3", mp3.clone())?;
    write_id3v2(
        &dir.join("sigur_01.mp3"),
        false,
        false,
        &[("TPE1", ARTIST), ("TALB", ALBUM), ("TIT2", "Intro")],
    )?;
    put("sigur_02.mp3", mp3.clone())?;
    write_id3v2(
        &dir.join("sigur_02.mp3"),
        true,
        true,
        &[("TPE1", ARTIST), ("TALB", ALBUM)],
    )?;
    put("sigur_03.mp3", id3v22_mp3(&mp3))?;
    put("sigur_04.flac", flac_clip())?;
    write_generic(&dir.join("sigur_04.flac"), ARTIST, ALBUM, Some("Track"))?;
    put("sigur_05.ogg", vorbis_clip())?;
    write_generic(&dir.join("sigur_05.ogg"), ARTIST, ALBUM, Some("Track"))?;
    put("radiohead_01.m4a", m4a_clip())?;
    write_generic(&dir.join("radiohead_01.m4a"), "Radiohead", "Kid A", None)?;
    put("radiohead_02.opus", opus_clip())?;
    write_generic(&dir.join("radiohead_02.opus"), "Radiohead", "Kid A", None)?;
    put(
        "radiohead_03.mp3",
        [mp3.clone(), id3v1_trailer("Radiohead", "Kid A")].concat(),
    )?;
    put("alone.mp3", mp3)?;
    write_id3v2(
        &dir.join("alone.mp3"),
        false,
        false,
        &[("TPE1", "Lone Wolf Quartet"), ("TALB", "Nobody Else")],
    )
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, out] if mode == "generate" => {
            write_all(Path::new(out))?;
            println!("wrote {} files to {out}", TRACKS.len());
            Ok(())
        }
        [mode, rest @ ..] if mode == "compare" => {
            let (bin, rest) = crate::sniff::take_bin(rest);
            let [committed] = &rest[..] else {
                return Err(
                    "usage: oracles audio-fixtures compare COMMITTED_DIR [--bin PATH]".into(),
                );
            };
            compare(Path::new(committed), &bin)
        }
        _ => Err(
            "usage: oracles audio-fixtures generate OUT_DIR | compare COMMITTED_DIR [--bin PATH]"
                .into(),
        ),
    }
}

/// Decodes a file with `symphonia`. Returns the sample count and the
/// largest absolute sample.
fn decode(path: &Path) -> Result<(usize, f32), String> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    let src = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(src), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("no codec parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;
    let (mut count, mut peak) = (0usize, 0f32);
    let mut samples: Vec<f32> = Vec::new();
    while let Some(packet) = format.next_packet().map_err(|e| e.to_string())? {
        if packet.track_id != track_id {
            continue;
        }
        let buf = decoder
            .decode(&packet)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        samples.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut samples);
        count += samples.len();
        peak = samples.iter().fold(peak, |p, s| p.max(s.abs()));
    }
    Ok((count, peak))
}

/// The packets of an Ogg file, read with the `ogg` crate (which checks the
/// CRC of each page).
fn ogg_packets(path: &Path) -> Result<usize, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut reader = ogg::PacketReader::new(file);
    let mut n = 0;
    while reader
        .read_packet()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .is_some()
    {
        n += 1;
    }
    Ok(n)
}

/// The artist and album that `lofty` reads from a file: the first tag that
/// has them.
fn lofty_tags(path: &Path) -> Result<(Option<String>, Option<String>), String> {
    let tagged = lofty::read_from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    for tag in tagged.tags() {
        let (a, b) = (
            tag.artist().map(|s| s.to_string()),
            tag.album().map(|s| s.to_string()),
        );
        if a.is_some() || b.is_some() {
            return Ok((a, b));
        }
    }
    Ok((None, None))
}

fn compare(committed: &Path, bin: &str) -> Result<(), String> {
    let scratch = crate::sniff::Scratch::new("audio")?;
    write_all(&scratch.0)?;
    let mut bad = 0;
    for (name, artist, album) in TRACKS {
        let p = scratch.0.join(name);
        let (got_artist, got_album) = lofty_tags(&p)?;
        let tags_ok = got_artist.as_deref() == Some(artist) && got_album.as_deref() == Some(album);
        let ext = name.rsplit('.').next().unwrap_or("");
        let audio = match ext {
            "opus" => {
                let packets = ogg_packets(&p)?;
                format!("ogg crate reads {packets} packets (17 expected)")
                    + if packets == 17 { "" } else { " WRONG" }
            }
            // The ID3v1 trailer alone: symphonia reads the frames in front of it.
            _ => {
                let (count, peak) = decode(&p)?;
                let ok = count >= 14_000 && peak < 0.001;
                if !ok {
                    bad += 1;
                }
                format!(
                    "symphonia decodes {count} samples, peak {peak:.6}{}",
                    if ok { "" } else { " WRONG" }
                )
            }
        };
        let old_tags = lofty_tags(&committed.join(name))?;
        let same_tags = old_tags == (got_artist, got_album);
        println!(
            "{name}: lofty reads the table's tags {tags_ok}, as it does from the committed file {same_tags}; {audio}"
        );
        if !tags_ok || !same_tags || audio.ends_with("WRONG") {
            bad += 1;
        }
    }
    let links = |d: &Path| crate::sniff::graph_links(bin, d, &[], &["metadata"], true);
    if !crate::sniff::report_sets(
        "graph (metadata links, with evidence)",
        &links(committed)?,
        &links(&scratch.0)?,
    ) {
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
    fn the_flac_header_and_frames_have_the_right_crcs() {
        // CRC-8 and CRC-16 of the standard check string "123456789".
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
        let clip = flac_clip();
        assert_eq!(&clip[..4], b"fLaC");
        // The last two bytes are the CRC-16 of the last frame.
        let n = clip.len();
        let start = clip.len() - (4 + 1 + 2 + 1 + 6 + 2);
        assert_eq!(&clip[start..start + 2], &[0xFF, 0xF8]);
        assert_eq!(
            u16::from_be_bytes([clip[n - 2], clip[n - 1]]),
            crc16(&clip[start..n - 2])
        );
    }

    #[test]
    fn the_ogg_crc_matches_the_standard_check_value() {
        // The Ogg CRC (polynomial 0x04C11DB7, no reflection, zero start).
        assert_eq!(ogg_crc(b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn the_opus_clip_is_three_pages() {
        let clip = opus_clip();
        assert_eq!(clip.windows(4).filter(|w| *w == b"OggS").count(), 3);
    }

    #[test]
    fn the_tag_helpers_write_the_old_layouts() {
        let t = id3v1_trailer("Radiohead", "Kid A");
        assert_eq!(t.len(), 128);
        assert_eq!(&t[..3], b"TAG");
        let tag = id3v22_mp3(&[1, 2, 3]);
        assert_eq!(&tag[..6], b"ID3\x02\x00\x00");
        assert!(tag.ends_with(&[1, 2, 3]));
    }
}
