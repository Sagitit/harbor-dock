//! Puts the app icon and version information into the Not Another Dock installer.
//!
//! Normally a resource compiler (rc.exe / windres) does this; to need nothing extra installed,
//! this writes a small object file containing the `.rsrc` section.

use std::path::PathBuf;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const LANG_EN_US: u32 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed=assets/harbor.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = std::fs::read("assets/harbor.ico").expect("assets/harbor.ico");
    let obj = resource_object(&ico);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("harbor-icon.o");
    std::fs::write(&out, obj).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn u16le(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn u32le(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn rd16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn rd32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn align_dword(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}

fn version_block(key: &str, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut block = Vec::new();
    let value_length = if text { value.len() / 2 } else { value.len() };
    u16le(&mut block, 0); // Length, filled in after writing the children.
    u16le(&mut block, value_length as u16);
    u16le(&mut block, u16::from(text));
    block.extend(utf16z(key));
    if !value.is_empty() {
        align_dword(&mut block);
        block.extend_from_slice(value);
    }
    for child in children {
        align_dword(&mut block);
        block.extend_from_slice(child);
    }
    let length = u16::try_from(block.len()).expect("version resource block fits in a WORD");
    block[..2].copy_from_slice(&length.to_le_bytes());
    block
}

fn version_resource() -> Vec<u8> {
    let major = env!("CARGO_PKG_VERSION_MAJOR").parse::<u16>().expect("major version fits in a WORD");
    let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u16>().expect("minor version fits in a WORD");
    let patch = env!("CARGO_PKG_VERSION_PATCH").parse::<u16>().expect("patch version fits in a WORD");
    let version_ms = (u32::from(major) << 16) | u32::from(minor);
    let version_ls = u32::from(patch) << 16;
    let fixed_info: Vec<u8> = [
        0xFEEF04BD, 0x00010000, // VS_FIXEDFILEINFO signature and structure version
        version_ms, version_ls, version_ms, version_ls,
        0x3F, 0, 0x00040004, 1, 0, 0, 0, // flag mask, flags, Windows NT, application, subtype, date
    ].into_iter().flat_map(u32::to_le_bytes).collect();

    let version = env!("CARGO_PKG_VERSION");
    let strings: Vec<_> = [
        ("FileDescription", "Not Another Dock"),
        ("FileVersion", version),
        ("ProductName", "Not Another Dock"),
        ("ProductVersion", version),
    ].into_iter().map(|(key, value)| version_block(key, true, &utf16z(value), &[])).collect();
    let strings = version_block("040904B0", true, &[], &strings); // US English, Unicode (1200)
    let strings = version_block("StringFileInfo", true, &[], &[strings]);
    let translation = [LANG_EN_US as u16, 1200].into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
    let translation = version_block("Translation", false, &translation, &[]);
    let translation = version_block("VarFileInfo", true, &[], &[translation]);
    version_block("VS_VERSION_INFO", false, &fixed_info, &[strings, translation])
}

/// One picture from the .ico, and its directory entry.
struct Image {
    entry: [u8; 12],
    data: Vec<u8>,
}

fn resource_object(ico: &[u8]) -> Vec<u8> {
    let count = rd16(ico, 4) as usize;
    let images: Vec<Image> = (0..count)
        .map(|i| {
            let e = 6 + i * 16;
            let size = rd32(ico, e + 8) as usize;
            let off = rd32(ico, e + 12) as usize;
            let mut entry = [0u8; 12];
            entry.copy_from_slice(&ico[e..e + 12]);
            Image { entry, data: ico[off..off + size].to_vec() }
        })
        .collect();

    // The icon group: like the .ico's own directory, but naming each picture by resource id.
    let mut group = Vec::new();
    u16le(&mut group, 0);
    u16le(&mut group, 1);
    u16le(&mut group, count as u16);
    for (i, img) in images.iter().enumerate() {
        group.extend_from_slice(&img.entry); // width .. bytes in resource
        u16le(&mut group, (i + 1) as u16);
    }

    // Leaves of the tree in resource type order.
    let version = version_resource();
    let mut leaves: Vec<&[u8]> = images.iter().map(|i| i.data.as_slice()).collect();
    leaves.push(&group);
    leaves.push(&version);

    // Sizes of the directory tables.
    let dir = |entries: usize| 16 + 8 * entries;
    let root = dir(3);
    let icon_names = dir(count);
    let group_names = dir(1);
    let version_names = dir(1);
    let langs = dir(1) * leaves.len();
    let data_entries = 16 * leaves.len();
    let tables = root + icon_names + group_names + version_names + langs + data_entries;

    let mut s = Vec::new();
    let table = |s: &mut Vec<u8>, entries: &[(u32, u32)]| {
        u32le(s, 0); // characteristics
        u32le(s, 0); // time stamp
        u16le(s, 0); // version
        u16le(s, 0);
        u16le(s, 0); // named entries
        u16le(s, entries.len() as u16);
        for &(id, off) in entries {
            u32le(s, id);
            u32le(s, off);
        }
    };
    const SUBDIR: u32 = 0x8000_0000;
    let icon_names_at = root as u32;
    let group_names_at = icon_names_at + icon_names as u32;
    let version_names_at = group_names_at + group_names as u32;
    let langs_at = version_names_at + version_names as u32;
    let data_at = langs_at + langs as u32;
    let lang_dir = |k: usize| langs_at + (dir(1) * k) as u32;
    let data_entry = |k: usize| data_at + (16 * k) as u32;

    table(&mut s, &[
        (RT_ICON, SUBDIR | icon_names_at),
        (RT_GROUP_ICON, SUBDIR | group_names_at),
        (RT_VERSION, SUBDIR | version_names_at),
    ]);
    let icon_entries: Vec<(u32, u32)> = (0..count).map(|k| ((k + 1) as u32, SUBDIR | lang_dir(k))).collect();
    table(&mut s, &icon_entries);
    table(&mut s, &[(1, SUBDIR | lang_dir(count))]);
    table(&mut s, &[(1, SUBDIR | lang_dir(count + 1))]);
    for k in 0..leaves.len() {
        table(&mut s, &[(LANG_EN_US, data_entry(k))]);
    }

    // Data entries point at the bytes; their address is fixed up by the linker (relocations).
    let mut blobs_at = Vec::new();
    let mut at = tables;
    for leaf in &leaves {
        at = (at + 7) & !7;
        blobs_at.push(at);
        at += leaf.len();
    }
    let mut relocs = Vec::new();
    for (k, leaf) in leaves.iter().enumerate() {
        relocs.push(s.len() as u32);
        u32le(&mut s, blobs_at[k] as u32);
        u32le(&mut s, leaf.len() as u32);
        u32le(&mut s, 0); // code page
        u32le(&mut s, 0);
    }
    assert_eq!(s.len(), tables);
    for (k, leaf) in leaves.iter().enumerate() {
        s.resize(blobs_at[k], 0);
        s.extend_from_slice(leaf);
    }
    s.resize((s.len() + 7) & !7, 0);

    // The COFF object: header, one section, its bytes, relocations, one symbol.
    let mut o = Vec::new();
    let raw_at = 20 + 40;
    let reloc_at = raw_at + s.len();
    let sym_at = reloc_at + relocs.len() * 10;
    u16le(&mut o, 0x8664); // x86-64
    u16le(&mut o, 1); // sections
    u32le(&mut o, 0);
    u32le(&mut o, sym_at as u32);
    u32le(&mut o, 1); // symbols
    u16le(&mut o, 0);
    u16le(&mut o, 0);
    o.extend_from_slice(b".rsrc\0\0\0");
    u32le(&mut o, 0);
    u32le(&mut o, 0);
    u32le(&mut o, s.len() as u32);
    u32le(&mut o, raw_at as u32);
    u32le(&mut o, reloc_at as u32);
    u32le(&mut o, 0);
    u16le(&mut o, relocs.len() as u16);
    u16le(&mut o, 0);
    u32le(&mut o, 0x4000_0040); // initialized data, readable
    o.extend_from_slice(&s);
    for r in relocs {
        u32le(&mut o, r);
        u32le(&mut o, 0); // symbol 0: the section
        u16le(&mut o, 3); // IMAGE_REL_AMD64_ADDR32NB: an address relative to the image
    }
    o.extend_from_slice(b".rsrc\0\0\0");
    u32le(&mut o, 0);
    u16le(&mut o, 1); // section 1
    u16le(&mut o, 0);
    o.push(3); // static
    o.push(0);
    u32le(&mut o, 4); // empty string table
    o
}
