//! Puts the app's icon (assets/harbor.ico) into HarborDock.exe, so Explorer, the taskbar and
//! the settings window show it.
//!
//! Normally a resource compiler (rc.exe / windres) does this; to need nothing extra installed,
//! this writes the small object file such a tool would make: a `.rsrc` section holding the
//! icon images and the icon group that lists them, which the linker places in the program.

use std::path::PathBuf;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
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

    // Leaves of the tree, in order: each picture (RT_ICON, ids 1..n), then the group (id 1).
    let mut leaves: Vec<&[u8]> = images.iter().map(|i| i.data.as_slice()).collect();
    leaves.push(&group);

    // Sizes of the directory tables.
    let dir = |entries: usize| 16 + 8 * entries;
    let root = dir(2);
    let icon_names = dir(count);
    let group_names = dir(1);
    let langs = dir(1) * (count + 1);
    let data_entries = 16 * (count + 1);
    let tables = root + icon_names + group_names + langs + data_entries;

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
    let langs_at = group_names_at + group_names as u32;
    let data_at = langs_at + langs as u32;
    let lang_dir = |k: usize| langs_at + (dir(1) * k) as u32;
    let data_entry = |k: usize| data_at + (16 * k) as u32;

    table(&mut s, &[(RT_ICON, SUBDIR | icon_names_at), (RT_GROUP_ICON, SUBDIR | group_names_at)]);
    let icon_entries: Vec<(u32, u32)> = (0..count).map(|k| ((k + 1) as u32, SUBDIR | lang_dir(k))).collect();
    table(&mut s, &icon_entries);
    table(&mut s, &[(1, SUBDIR | lang_dir(count))]);
    for k in 0..=count {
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
