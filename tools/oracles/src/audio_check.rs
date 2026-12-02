//! `audio-check`: the artist, composer and album that `sniff-rs graph` reads
//! from audio tags.
//!
//!   oracles audio-check [--example PATH] [--files N] [--break]
//!
//! Run from the repository root, after `cargo +nightly build --release
//! --example file_meta`.
//!
//! Silent clips (MP3, M4A, FLAC, Ogg Vorbis, Ogg Opus: the hand-written
//! frames of `audio-fixtures`) get random tags, some with accents, CJK and
//! emoji, and decoys (title, genre). Tags are written two ways: with `lofty`,
//! and by hand for the ID3 shapes that `lofty` does not write (v2.2, an
//! unsynchronised v2.3 tag, every text encoding, several NUL-separated
//! values, an ID3v1 trailer alone). What sniff-rs reads must equal what
//! `lofty` reads back from the same file.
//!
//! The old script made the clips with ffmpeg and used mutagen to write and to
//! read. `lofty` is the independent reader here. The check also counts the
//! files in which `lofty` does not find the artist that the generator wrote,
//! to show how far the oracle can be trusted.
//!
//! The draws follow Python's `random.Random(11)`.

use std::collections::BTreeSet;
use std::path::Path;

use lofty::TextEncoding;
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::tag::{ItemKey, Tag, TagExt, TagType};
use serde_json::Value;

use crate::audio_fixtures::{
    flac_clip, id3v1_trailer, m4a_clip, mp3_clip, opus_clip, syncsafe, vorbis_clip,
};
use crate::common::{items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::{Scratch, run as run_bin};

const WORDS: [&str; 12] = [
    "Blue", "Night", "Echo", "Garden", "Signal", "Harbor", "Ember", "Nova", "Static", "Lumen",
    "Orchid", "Vector",
];
const UNI: [&str; 12] = [
    "Björk",
    "Sigur Rós",
    "坂本龍一",
    "宇多田ヒカル",
    "Мумий Тролль",
    "Ёлка",
    "Café Tacvba",
    "😀 Band",
    "Ólafur Arnalds",
    "김광석",
    "Beyoncé",
    "Mötley Crüe",
];

fn name(rng: &mut PyRandom) -> String {
    if rng.random() < 0.35 {
        return rng.choice(&UNI).to_string();
    }
    let n = rng.randint(1, 3);
    rng.sample(&WORDS, n).join(" ")
}

fn latin_ok(s: &str) -> bool {
    s.chars().all(|c| (c as u32) < 256)
}

// ---- hand-written ID3 ----

fn encode(texts: &[String], enc: u8) -> Vec<u8> {
    let parts: Vec<Vec<u8>> = texts
        .iter()
        .map(|t| match enc {
            0 => t.chars().map(|c| c as u32 as u8).collect(),
            1 => [
                vec![0xFF, 0xFE],
                t.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            ]
            .concat(),
            2 => t.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            _ => t.as_bytes().to_vec(),
        })
        .collect();
    let sep: &[u8] = if enc == 1 || enc == 2 { &[0, 0] } else { &[0] };
    parts.join(sep)
}

/// The bytes of an ID3 tag of `version` (2, 3 or 4) with the given frames.
fn id3_tag(
    version: u8,
    frames: &[(&str, Vec<String>)],
    rng: &mut PyRandom,
    unsync: bool,
) -> Vec<u8> {
    let short = |id: &str| match id {
        "TPE1" => "TP1",
        "TPE2" => "TP2",
        "TCOM" => "TCM",
        "TALB" => "TAL",
        "TIT2" => "TT2",
        "TCON" => "TCO",
        _ => "TYE",
    };
    let mut body: Vec<u8> = Vec::new();
    for (fid, texts) in frames {
        let mut enc = if version == 4 {
            *rng.choice(&[0u8, 1, 2, 3])
        } else {
            *rng.choice(&[0u8, 1])
        };
        if enc == 0 && !texts.iter().all(|t| latin_ok(t)) {
            enc = 1;
        }
        let used = if version == 4 {
            texts.clone()
        } else {
            texts[..1].to_vec()
        };
        let mut payload = vec![enc];
        payload.extend(encode(&used, enc));
        if version == 2 {
            body.extend(short(fid).as_bytes());
            body.extend(&(payload.len() as u32).to_be_bytes()[1..]);
        } else {
            body.extend(fid.as_bytes());
            if version == 4 {
                body.extend(syncsafe(payload.len()));
            } else {
                body.extend((payload.len() as u32).to_be_bytes());
            }
            body.extend([0, 0]);
        }
        body.extend(payload);
    }
    body.extend(std::iter::repeat_n(0u8, rng.randint(0, 20)));
    let mut flags = 0u8;
    if unsync && version == 3 {
        let mut out = Vec::new();
        for (i, b) in body.iter().enumerate() {
            out.push(*b);
            if *b == 0xFF && (i + 1 == body.len() || body[i + 1] >= 0xE0 || body[i + 1] == 0) {
                out.push(0);
            }
        }
        body = out;
        flags = 0x80;
    }
    let mut out = b"ID3".to_vec();
    out.extend([version, 0, flags]);
    out.extend(syncsafe(body.len()));
    out.extend(body);
    out
}

// ---- tags written with lofty ----

struct Tags {
    artist: String,
    album_artist: Option<String>,
    composer: Option<String>,
    album: Option<String>,
}

fn write_id3v2_lofty(path: &Path, ver: u8, tags: &Tags, rng: &mut PyRandom) -> Result<(), String> {
    let mut tag = Id3v2Tag::new();
    let encodings = if ver == 4 {
        vec![
            TextEncoding::Latin1,
            TextEncoding::UTF16,
            TextEncoding::UTF16BE,
            TextEncoding::UTF8,
        ]
    } else {
        vec![TextEncoding::Latin1, TextEncoding::UTF16]
    };
    let slots: [(&str, Option<&String>); 4] = [
        ("TPE1", Some(&tags.artist)),
        ("TPE2", tags.album_artist.as_ref()),
        ("TCOM", tags.composer.as_ref()),
        ("TALB", tags.album.as_ref()),
    ];
    for (fid, value) in slots {
        let Some(value) = value else { continue };
        let mut enc = *rng.choice(&encodings);
        let texts = if ver == 3 || rng.random() < 0.7 {
            vec![value.clone()]
        } else {
            vec![value.clone(), name(rng)]
        };
        if enc == TextEncoding::Latin1 && !latin_ok(value) {
            enc = TextEncoding::UTF16;
        }
        let id = FrameId::new(fid.to_string()).map_err(|e| e.to_string())?;
        tag.insert(Frame::Text(TextInformationFrame::new(
            id,
            enc,
            texts.join("\0"),
        )));
    }
    for (fid, value) in [("TIT2", "decoy title"), ("TCON", "Jazz")] {
        let id = FrameId::new(fid.to_string()).map_err(|e| e.to_string())?;
        tag.insert(Frame::Text(TextInformationFrame::new(
            id,
            TextEncoding::UTF8,
            value.to_string(),
        )));
    }
    let options = WriteOptions::default().use_id3v23(ver == 3);
    tag.save_to_path(path, options).map_err(|e| e.to_string())?;
    if *rng.choice(&[0, 2]) == 2 {
        let mut v1 = Tag::new(TagType::Id3v1);
        v1.insert_text(
            ItemKey::TrackArtist,
            tags.artist.chars().filter(|c| (*c as u32) < 256).collect(),
        );
        v1.insert_text(ItemKey::TrackTitle, "decoy title".to_string());
        v1.save_to_path(path, WriteOptions::default())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn write_generic(path: &Path, kind: &str, tags: &Tags, rng: &mut PyRandom) -> Result<(), String> {
    let mut tagged = lofty::read_from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut tag = Tag::new(tagged.primary_tag_type());
    let push = |tag: &mut Tag, key: ItemKey, value: &str| {
        tag.push(lofty::tag::TagItem::new(
            key,
            lofty::tag::ItemValue::Text(value.to_string()),
        ));
    };
    push(&mut tag, ItemKey::TrackArtist, &tags.artist);
    if kind != "m4a" && rng.random() < 0.3 {
        let extra = name(rng);
        push(&mut tag, ItemKey::TrackArtist, &extra);
    }
    if let Some(v) = &tags.album_artist {
        push(&mut tag, ItemKey::AlbumArtist, v);
    }
    if let Some(v) = &tags.composer {
        push(&mut tag, ItemKey::Composer, v);
    }
    if let Some(v) = &tags.album {
        push(&mut tag, ItemKey::AlbumTitle, v);
    }
    push(&mut tag, ItemKey::TrackTitle, "decoy");
    tagged.insert_tag(tag);
    tagged
        .save_to_path(path, WriteOptions::default())
        .map_err(|e| e.to_string())
}

/// The facts that `lofty` finds, shaped as the old script shaped what
/// `mutagen` found: `artist`, `composer` and `album - lead artist`.
fn expected_from_lofty(path: &Path, kind: &str) -> Result<Vec<(String, String)>, String> {
    let tagged = lofty::read_from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let tag = tagged
        .tag(TagType::Id3v2)
        .or_else(|| tagged.tag(TagType::Id3v1))
        .or_else(|| tagged.first_tag())
        .ok_or_else(|| format!("{}: lofty finds no tag", path.display()))?;
    let mut artist: Vec<String> = Vec::new();
    let (mut album_artist, mut composer, mut album) = (Vec::new(), Vec::new(), Vec::new());
    let add = |list: &mut Vec<String>, values: Vec<&str>| {
        for v in values {
            let v = v.trim();
            if !v.is_empty() && !list.iter().any(|x| x == v) {
                list.push(v.to_string());
            }
        }
    };
    let strings = |key: ItemKey| tag.get_strings(key).collect::<Vec<&str>>();
    let first = |key: ItemKey| tag.get_strings(key).take(1).collect::<Vec<&str>>();
    if kind == "m4a" {
        add(&mut artist, first(ItemKey::TrackArtist));
        add(&mut album_artist, first(ItemKey::AlbumArtist));
        add(&mut composer, first(ItemKey::Composer));
        add(&mut album, first(ItemKey::AlbumTitle));
    } else if matches!(kind, "flac" | "ogg" | "opus") {
        let mut both = strings(ItemKey::TrackArtist);
        both.extend(strings(ItemKey::Performer));
        add(&mut artist, both);
        add(&mut album_artist, strings(ItemKey::AlbumArtist));
        add(&mut composer, strings(ItemKey::Composer));
        add(&mut album, strings(ItemKey::AlbumTitle));
    } else {
        // MP3: every value of each frame, split at the NUL. An ID3v1 tag
        // fills only what the ID3v2 tag has no value for: the rule that
        // mutagen applies when it loads a file with both tags, and the rule
        // that the old script (and so the graph) takes as the specification.
        let v1 = if tag.tag_type() == TagType::Id3v2 {
            tagged.tag(TagType::Id3v1)
        } else {
            None
        };
        let split = |key: ItemKey| -> Vec<&str> {
            let own: Vec<&str> = tag
                .get_strings(key.clone())
                .flat_map(|v| v.split('\0'))
                .collect();
            match v1 {
                Some(old) if own.iter().all(|s| s.trim().is_empty()) => {
                    old.get_strings(key).collect()
                }
                _ => own,
            }
        };
        add(&mut artist, split(ItemKey::TrackArtist));
        add(&mut album_artist, split(ItemKey::AlbumArtist));
        add(&mut composer, split(ItemKey::Composer));
        add(&mut album, split(ItemKey::AlbumTitle));
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |k: &str, v: String| {
        if !out.iter().any(|(a, b)| a == k && *b == v) {
            out.push((k.to_string(), v));
        }
    };
    for a in artist.iter().chain(&album_artist) {
        push("artist", a.clone());
    }
    for c in &composer {
        push("composer", c.clone());
    }
    let lead = album_artist.first().or(artist.first()).cloned();
    for al in &album {
        push(
            "album",
            match &lead {
                Some(l) => format!("{al} - {l}"),
                None => al.clone(),
            },
        );
    }
    Ok(out)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["example", "files"])?;
    let example = opts
        .get("example")
        .unwrap_or("target/release/examples/file_meta")
        .to_string();
    let files = opts.num("files", 60)?;
    let scratch = Scratch::new("audio")?;
    let tmp = &scratch.0;
    let mut rng = PyRandom::new(11);
    let clips: [(&str, Vec<u8>); 5] = [
        ("mp3", mp3_clip()),
        ("m4a", m4a_clip()),
        ("flac", flac_clip()),
        ("ogg", vorbis_clip()),
        ("opus", opus_clip()),
    ];
    let clip = |kind: &str| {
        clips
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, b)| b.clone())
            .unwrap_or_default()
    };
    let mut paths: Vec<(String, String)> = Vec::new();
    let mut plan_misses = 0;
    for i in 0..files {
        let kind = ["mp3", "m4a", "flac", "ogg", "opus", "mp3", "mp3", "mp3"][i % 8];
        let path = tmp.join(format!("t{i}.{kind}"));
        write(&path, clip(kind))?;
        let artist = name(&mut rng);
        let album_artist = if rng.random() < 0.5 {
            Some(name(&mut rng))
        } else {
            None
        };
        let composer = if rng.random() < 0.5 {
            Some(name(&mut rng))
        } else {
            None
        };
        let album = if rng.random() < 0.8 {
            Some(name(&mut rng))
        } else {
            None
        };
        let tags = Tags {
            artist,
            album_artist,
            composer,
            album,
        };
        let mut wrote_artist = tags.artist.clone();
        if kind == "mp3" {
            let mode = *rng.choice(&[
                "lofty3",
                "lofty4",
                "hand2",
                "hand3",
                "hand3_unsync",
                "hand4",
                "v1only",
                "hand4_v1",
            ]);
            if mode.starts_with("lofty") {
                write_id3v2_lofty(&path, if mode == "lofty3" { 3 } else { 4 }, &tags, &mut rng)?;
            } else if mode == "v1only" {
                let a = if latin_ok(&tags.artist) {
                    tags.artist.clone()
                } else {
                    "x".to_string()
                };
                let b = match &tags.album {
                    Some(al) if latin_ok(al) => al.clone(),
                    _ => "y".to_string(),
                };
                wrote_artist = a.clone();
                let mut data = clip("mp3");
                data.extend(id3v1_trailer(&a, &b));
                write(&path, data)?;
            } else {
                let ver = match mode {
                    "hand2" => 2,
                    "hand3" | "hand3_unsync" => 3,
                    _ => 4,
                };
                let mut frames: Vec<(&str, Vec<String>)> = vec![
                    ("TIT2", vec!["decoy".into()]),
                    ("TCON", vec!["Rock".into()]),
                ];
                for (fid, value) in [
                    ("TPE1", Some(&tags.artist)),
                    ("TPE2", tags.album_artist.as_ref()),
                    ("TCOM", tags.composer.as_ref()),
                    ("TALB", tags.album.as_ref()),
                ] {
                    if let Some(v) = value {
                        let texts = if ver != 4 || rng.random() < 0.6 {
                            vec![v.clone()]
                        } else {
                            vec![v.clone(), name(&mut rng)]
                        };
                        frames.push((fid, texts));
                    }
                }
                rng.shuffle(&mut frames);
                let mut data = id3_tag(ver, &frames, &mut rng, mode == "hand3_unsync");
                data.extend(clip("mp3"));
                if mode == "hand4_v1" {
                    data.extend(id3v1_trailer("legacy", "legacy album"));
                }
                write(&path, data)?;
            }
        } else {
            write_generic(&path, kind, &tags, &mut rng)?;
        }
        let want = expected_from_lofty(&path, kind)?;
        if !want
            .iter()
            .any(|(k, v)| k == "artist" && *v == wrote_artist)
        {
            plan_misses += 1;
        }
        paths.push((path.to_string_lossy().to_string(), kind.to_string()));
    }
    let args: Vec<&str> = paths.iter().map(|(p, _)| p.as_str()).collect();
    let out = run_bin(&example, &args)?;
    let mut got: std::collections::BTreeMap<String, BTreeSet<(String, String)>> =
        std::collections::BTreeMap::new();
    for l in out.lines() {
        let v: Value = serde_json::from_str(l).map_err(|e| e.to_string())?;
        let file = Path::new(text(&v, "file"))
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let facts = items(&v, "facts")
            .iter()
            .map(|f| {
                (
                    f[0].as_str().unwrap_or("").to_string(),
                    f[1].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        got.insert(file, facts);
    }
    let (mut bad, mut total) = (0, 0);
    for (p, kind) in &paths {
        let want: BTreeSet<(String, String)> = expected_from_lofty(Path::new(p), kind)?
            .into_iter()
            .collect();
        let file = Path::new(p)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let have = got.get(&file).cloned().unwrap_or_default();
        total += want.len();
        let mut want = want;
        if opts.broken && file == "t0.mp3" {
            want.insert(("artist".to_string(), "Nobody At All".to_string()));
        }
        if want != have {
            bad += 1;
            println!("DIFF {file}: lofty {want:?} sniff-rs {have:?}");
        }
    }
    println!(
        "{} ({files} files, {total} facts; lofty misses the written artist in {plan_misses} files)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "file(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every hand-written ID3 shape is read by `lofty` to the artist that was
    /// written: v2.2, v2.3 (also unsynchronised) and v2.4, in all four text
    /// encodings.
    #[test]
    fn lofty_reads_the_hand_written_id3_shapes() {
        let scratch = Scratch::new("audio-test").unwrap();
        let mut rng = PyRandom::new(4);
        let artists = ["Sigur Rós", "坂本龍一", "Björk", "Blue Echo"];
        let mut seen_encodings = 0;
        for (i, (ver, unsync)) in [(2u8, false), (3, false), (3, true), (4, false)]
            .into_iter()
            .cycle()
            .take(40)
            .enumerate()
        {
            let artist = artists[i % artists.len()].to_string();
            let frames = vec![
                ("TIT2", vec!["decoy".to_string()]),
                ("TPE1", vec![artist.clone()]),
                ("TALB", vec!["An Album".to_string()]),
            ];
            let mut data = id3_tag(ver, &frames, &mut rng, unsync);
            data.extend(mp3_clip());
            let path = scratch.0.join(format!("t{i}.mp3"));
            write(&path, data).unwrap();
            let facts = expected_from_lofty(&path, "mp3").unwrap();
            assert!(
                facts.contains(&("artist".to_string(), artist.clone())),
                "v2.{ver} unsync={unsync}: {facts:?}"
            );
            assert!(
                facts.contains(&("album".to_string(), format!("An Album - {artist}"))),
                "{facts:?}"
            );
            seen_encodings += 1;
        }
        assert_eq!(seen_encodings, 40);
    }

    #[test]
    fn an_id3v1_trailer_alone_is_read() {
        let scratch = Scratch::new("audio-test-v1").unwrap();
        let mut data = mp3_clip();
        data.extend(id3v1_trailer("Radiohead", "Kid A"));
        let path = scratch.0.join("v1.mp3");
        write(&path, data).unwrap();
        let facts = expected_from_lofty(&path, "mp3").unwrap();
        assert_eq!(
            facts,
            [
                ("artist".to_string(), "Radiohead".to_string()),
                ("album".to_string(), "Kid A - Radiohead".to_string())
            ]
        );
    }

    #[test]
    fn the_unsynchronisation_adds_a_zero_after_ff_before_e0_or_more() {
        let mut rng = PyRandom::new(1);
        // A frame whose text holds 0xFF bytes in UTF-16 (a code unit like U+FFFE is not
        // used, but U+00FF followed by U+00E0 gives FF 00 E0 00 in UTF-16-LE).
        let frames = vec![("TPE1", vec!["\u{ff}\u{e0}".to_string()])];
        let plain = id3_tag(3, &frames, &mut PyRandom::new(1), false);
        let unsynced = id3_tag(3, &frames, &mut rng, true);
        assert_eq!(unsynced[5], 0x80);
        assert_ne!(plain.len(), unsynced.len());
    }
}
