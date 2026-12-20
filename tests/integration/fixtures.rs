// SPDX-License-Identifier: GPL-3.0-only
//! Shared synthetic fixtures for deterministic integration tests.

use std::io::Write;
use std::time::{Duration, Instant};

use arad_forge::core::archive::classic::ClassicPack;
use arad_forge::core::archive::classic::compiler::compile;
use arad_forge::core::archive::classic::tables::StringTable;
use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
use arad_forge::core::archive::npk::encrypt_npk_name;
use arad_forge::core::text::TextEncoding;
use arad_forge::service::{AppEvent, JobRunner};
use flate2::Compression;
use flate2::write::ZlibEncoder;

/// Builds a self-consistent in-memory Classic PVF with `stringtable.bin`, `n_string.lst`,
/// `string/swordman.str`, a compiled `skill/swordman/ghostslash.skl`, and a 0-byte entry.
pub fn build_test_pack() -> ClassicPack {
    let mut st = StringTable::new(TextEncoding::UTF8);
    let skl_src = "#PVF_File\n\
[name]\n\
\t`skill_name_ghostslash`\n\
[consume MP]\n\
\t15\n\
[cool time]\n\
\t1.5\n\
[static data]\n\
\t100\n\
[/static data]\n";
    let skl_bytes = compile(&mut st, skl_src).expect("compile ghostslash.skl");
    let lst_bytes = b"0\t`string/swordman.str`\r\n".to_vec();
    let str_bytes = "skill_name_ghostslash>鬼斩\r\n".as_bytes().to_vec();
    let st_bytes = st.create_string_table();

    ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("stringtable.bin", &st_bytes),
            ("n_string.lst", &lst_bytes),
            ("string/swordman.str", &str_bytes),
            ("skill/swordman/ghostslash.skl", &skl_bytes),
            ("etc/empty.etc", &[]),
        ],
    )
}

/// Builds a synthetic 2-frame Neople V2 `.img` blob:
/// - frame 0: 4x4 red/sky-blue checkerboard ARGB8888 (zlib)
/// - frame 1: Link -> frame 0
pub fn build_synthetic_v2_img() -> Vec<u8> {
    build_synthetic_v2_img_with_size(4, 4)
}

pub fn build_synthetic_v2_img_with_size(width: i32, height: i32) -> Vec<u8> {
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            if (x + y) % 2 == 0 {
                bgra.extend_from_slice(&[0, 0, 255, 255]); // Red
            } else {
                bgra.extend_from_slice(&[255, 128, 0, 200]); // Sky-blue semi-alpha
            }
        }
    }
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(&bgra).unwrap();
    let comp = z.finish().unwrap();

    let mut index = Vec::new();
    index.extend_from_slice(&0x10i32.to_le_bytes()); // ARGB8888
    index.extend_from_slice(&6i32.to_le_bytes()); // zlib
    index.extend_from_slice(&width.to_le_bytes());
    index.extend_from_slice(&height.to_le_bytes());
    index.extend_from_slice(&(comp.len() as i32).to_le_bytes());
    index.extend_from_slice(&2i32.to_le_bytes()); // key_x
    index.extend_from_slice(&2i32.to_le_bytes()); // key_y
    index.extend_from_slice(&(width + 4).to_le_bytes()); // max_w
    index.extend_from_slice(&(height + 4).to_le_bytes()); // max_h
    index.extend_from_slice(&0x11i32.to_le_bytes()); // Link
    index.extend_from_slice(&0i32.to_le_bytes());

    let mut blob = Vec::new();
    blob.extend_from_slice(b"Neople Img File\0");
    blob.extend_from_slice(&(index.len() as i32).to_le_bytes());
    blob.extend_from_slice(&0i32.to_le_bytes());
    blob.extend_from_slice(&2i32.to_le_bytes());
    blob.extend_from_slice(&2i32.to_le_bytes());
    blob.extend_from_slice(&index);
    blob.extend_from_slice(&comp);
    blob
}

/// Builds a synthetic `NeoplePack_Bill` `.npk` archive from `(entry_path, payload)` pairs.
pub fn build_synthetic_npk(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let header_len = 20 + entries.len() * 264;
    let mut data_off = header_len;
    let mut out = Vec::new();
    out.extend_from_slice(b"NeoplePack_Bill\0");
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (name, payload) in entries {
        out.extend_from_slice(&(data_off as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&encrypt_npk_name(name));
        data_off += payload.len();
    }
    for (_, payload) in entries {
        out.extend_from_slice(payload);
    }
    out
}

/// Polls `JobRunner` until all spawned background jobs finish (bounded by 5 seconds).
pub fn drain_until_idle(jobs: &mut JobRunner) -> Vec<AppEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut out = Vec::new();
    while jobs.is_busy() && Instant::now() < deadline {
        out.extend(jobs.poll());
        std::thread::sleep(Duration::from_millis(5));
    }
    out.extend(jobs.poll());
    out
}

/// Real sample locations stay in a private JSON file outside the repository.
/// Ignored corpus tests require ARAD_FORGE_TEST_CORPUS; normal tests use synthetic fixtures.
pub fn local_corpus_path(label: &str) -> std::path::PathBuf {
    let manifest = std::env::var_os("ARAD_FORGE_TEST_CORPUS")
        .expect("set ARAD_FORGE_TEST_CORPUS to a private corpus JSON manifest");
    let json = std::fs::read_to_string(manifest).expect("read private corpus manifest");
    let config = arad_forge::core::text::parse_json(&json).expect("parse corpus manifest JSON");
    std::path::PathBuf::from(
        config
            .get_str(label)
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| panic!("missing corpus key: {label}")),
    )
}
