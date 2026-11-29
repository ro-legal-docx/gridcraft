//! A standalone TrueType font for embedding: one face taken out of a collection (`.ttc`), and
//! optionally subset by emptying the outlines of the glyphs a document does not use.
//!
//! Glyph ids are kept, so a `/CIDToGIDMap` built against the original face stays valid; only
//! the `glyf` data of unused glyphs (and the tables a PDF reader never consults) are dropped.
//! Anything unexpected yields `None`, and the caller keeps the face as it is or does not embed it.

use std::collections::BTreeSet;

/// Tables a PDF reader needs from an embedded TrueType program; the rest (layout, colour,
/// signature, …) are left out.
const KEPT: [&[u8; 4]; 13] = [b"OS/2", b"cmap", b"cvt ", b"fpgm", b"gasp", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp", b"name", b"prep"];

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Offset of face `index`'s table directory: 0 for a single font, from the header for a collection.
fn face_offset(b: &[u8], index: u32) -> Option<usize> {
    if b.get(..4)? == b"ttcf" {
        let count = u32_at(b, 8)?;
        if index >= count {
            return None;
        }
        return u32_at(b, 12 + 4 * usize::try_from(index).ok()?).and_then(|o| usize::try_from(o).ok());
    }
    (index == 0).then_some(0)
}

/// The face's tables, by tag, as slices of `b`.
fn tables(b: &[u8], index: u32) -> Option<Vec<([u8; 4], &[u8])>> {
    let off = face_offset(b, index)?;
    let count = usize::from(u16_at(b, off + 4)?);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let rec = off + 12 + 16 * i;
        let tag: [u8; 4] = b.get(rec..rec + 4)?.try_into().ok()?;
        let start = usize::try_from(u32_at(b, rec + 8)?).ok()?;
        let len = usize::try_from(u32_at(b, rec + 12)?).ok()?;
        out.push((tag, b.get(start..start.checked_add(len)?)?));
    }
    Some(out)
}

/// Glyph `gid`'s byte range in `glyf`, from `loca` in the given format.
fn glyph_range(loca: &[u8], long: bool, gid: usize) -> Option<(usize, usize)> {
    if long {
        Some((usize::try_from(u32_at(loca, gid * 4)?).ok()?, usize::try_from(u32_at(loca, gid * 4 + 4)?).ok()?))
    } else {
        Some((usize::from(u16_at(loca, gid * 2)?) * 2, usize::from(u16_at(loca, gid * 2 + 2)?) * 2))
    }
}

/// Components of a composite glyph (their ids), or nothing for a simple or empty one.
fn components(glyph: &[u8]) -> Option<Vec<u16>> {
    if glyph.len() < 10 || i16::from_be_bytes([glyph[0], glyph[1]]) >= 0 {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut at = 10;
    loop {
        let flags = u16_at(glyph, at)?;
        out.push(u16_at(glyph, at + 2)?);
        at += 4 + if flags & 0x0001 != 0 { 4 } else { 2 };
        at += if flags & 0x0008 != 0 {
            2
        } else if flags & 0x0040 != 0 {
            4
        } else if flags & 0x0080 != 0 {
            8
        } else {
            0
        };
        if flags & 0x0020 == 0 || out.len() > 256 {
            return Some(out);
        }
    }
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, c| {
        let mut word = [0u8; 4];
        word[..c.len()].copy_from_slice(c);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// A standalone TrueType font holding face `index` of `b`. With `used`, only those glyphs (with
/// `.notdef` and the components of composite glyphs) keep their outlines.
pub(super) fn standalone(b: &[u8], index: u32, used: Option<&BTreeSet<u16>>) -> Option<Vec<u8>> {
    let all = tables(b, index)?;
    let find = |tag: &[u8; 4]| all.iter().find(|(t, _)| t == tag).map(|(_, d)| *d);
    let head = find(b"head")?;
    let glyf = find(b"glyf")?;
    let loca = find(b"loca")?;
    let glyphs = usize::from(u16_at(find(b"maxp")?, 4)?);
    let long = i16::from_be_bytes(head.get(50..52)?.try_into().ok()?) == 1;
    // New glyf and loca: kept glyphs copied, others empty; loca always in the long format.
    let mut keep = vec![used.is_none(); glyphs];
    if let Some(used) = used {
        let mut pending: Vec<u16> = std::iter::once(0).chain(used.iter().copied()).collect();
        while let Some(gid) = pending.pop() {
            let g = usize::from(gid);
            if g >= glyphs || keep[g] {
                continue;
            }
            keep[g] = true;
            let (s, e) = glyph_range(loca, long, g)?;
            pending.extend(components(glyf.get(s..e)?)?);
        }
    }
    let mut new_glyf = Vec::new();
    let mut new_loca = Vec::with_capacity((glyphs + 1) * 4);
    for (g, k) in keep.iter().enumerate() {
        new_loca.extend_from_slice(&u32::try_from(new_glyf.len()).ok()?.to_be_bytes());
        if *k {
            let (s, e) = glyph_range(loca, long, g)?;
            new_glyf.extend_from_slice(glyf.get(s..e)?);
            while new_glyf.len() % 4 != 0 {
                new_glyf.push(0);
            }
        }
    }
    new_loca.extend_from_slice(&u32::try_from(new_glyf.len()).ok()?.to_be_bytes());
    let mut new_head = head.to_vec();
    new_head.get_mut(8..12)?.copy_from_slice(&[0; 4]);
    new_head.get_mut(50..52)?.copy_from_slice(&1i16.to_be_bytes());
    let mut out_tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    for tag in KEPT {
        let data = match tag {
            b"glyf" => new_glyf.clone(),
            b"loca" => new_loca.clone(),
            b"head" => new_head.clone(),
            _ => match find(tag) {
                Some(d) => d.to_vec(),
                None => continue,
            },
        };
        out_tables.push((*tag, data));
    }
    // Header, table records (sorted by tag, as KEPT is), then the 4-byte aligned tables.
    let n = u16::try_from(out_tables.len()).ok()?;
    let pow = 1u16 << (15 - n.leading_zeros());
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [n, pow * 16, pow.trailing_zeros() as u16, n * 16 - pow * 16] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut offset = 12 + 16 * out_tables.len();
    let mut head_at = None;
    for (tag, data) in &out_tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&u32::try_from(offset).ok()?.to_be_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).ok()?.to_be_bytes());
        if tag == b"head" {
            head_at = Some(offset);
        }
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in &out_tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let adjust = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
    out.get_mut(head_at? + 8..head_at? + 12)?.copy_from_slice(&adjust.to_be_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A face with three simple glyphs and a composite one (glyph 3, made of glyph 1).
    fn face() -> Vec<u8> {
        let simple = |n: u8| -> Vec<u8> {
            let mut g = vec![0, 1, 0, 0, 0, 0, 0, 10, 0, 10];
            g.extend(std::iter::repeat_n(n, 10));
            g
        };
        let composite = vec![0xff, 0xff, 0, 0, 0, 0, 0, 10, 0, 10, 0, 0, 0, 1, 0, 0];
        let glyphs = [simple(0), simple(1), simple(2), composite];
        let mut glyf = Vec::new();
        let mut loca = Vec::new();
        for g in &glyphs {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            glyf.extend_from_slice(g);
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        let mut head = vec![0u8; 54];
        head[50..52].copy_from_slice(&1i16.to_be_bytes());
        let maxp = vec![0, 0, 0x50, 0, 0, 4];
        let tables: [(&[u8; 4], Vec<u8>); 6] =
            [(b"GSUB", vec![9; 8]), (b"glyf", glyf), (b"head", head), (b"hmtx", vec![0; 16]), (b"loca", loca), (b"maxp", maxp)];
        let mut b = vec![0u8; 12 + 16 * tables.len()];
        b[..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        b[4..6].copy_from_slice(&(tables.len() as u16).to_be_bytes());
        for (i, (tag, data)) in tables.into_iter().enumerate() {
            let rec = 12 + 16 * i;
            b[rec..rec + 4].copy_from_slice(tag);
            let at = b.len() as u32;
            b[rec + 8..rec + 12].copy_from_slice(&at.to_be_bytes());
            b[rec + 12..rec + 16].copy_from_slice(&(data.len() as u32).to_be_bytes());
            b.extend(data);
        }
        b
    }

    fn glyph_lengths(font: &[u8]) -> Vec<usize> {
        let t = tables(font, 0).unwrap();
        let loca = t.iter().find(|(tag, _)| tag == b"loca").unwrap().1;
        (0..4).map(|g| glyph_range(loca, true, g).map(|(s, e)| e - s).unwrap()).collect()
    }

    #[test]
    fn subsetting_keeps_ids_notdef_used_glyphs_and_composite_parts() {
        let font = face();
        let sub = standalone(&font, 0, Some(&BTreeSet::from([3]))).unwrap();
        // .notdef, glyph 1 (a component of 3) and 3 keep their outlines; glyph 2 is emptied.
        assert_eq!(glyph_lengths(&sub), vec![20, 20, 0, 16]);
        // Layout tables are left out; the parser still reads the face.
        assert!(!tables(&sub, 0).unwrap().iter().any(|(t, _)| t == b"GSUB"));
        // The whole font sums to the magic number once head's adjustment is in place.
        assert_eq!(checksum(&sub), 0xB1B0_AFBA);
        // Without a glyph set, every outline is kept.
        assert_eq!(glyph_lengths(&standalone(&font, 0, None).unwrap()), vec![20, 20, 20, 16]);
    }

    #[test]
    fn a_face_is_taken_out_of_a_collection_and_bad_input_is_refused() {
        let font = face();
        // A collection of the same face twice: offsets in a TTC are from the file's start.
        let mut ttc = b"ttcf".to_vec();
        ttc.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 2]);
        let start = 20u32;
        ttc.extend_from_slice(&start.to_be_bytes());
        ttc.extend_from_slice(&start.to_be_bytes());
        let mut body = font.clone();
        // Table offsets inside the face move by the collection header's length.
        let n = usize::from(u16_at(&body, 4).unwrap());
        for i in 0..n {
            let rec = 12 + 16 * i;
            let o = u32_at(&body, rec + 8).unwrap() + start;
            body[rec + 8..rec + 12].copy_from_slice(&o.to_be_bytes());
        }
        ttc.extend(body);
        assert_eq!(glyph_lengths(&standalone(&ttc, 1, None).unwrap()), vec![20, 20, 20, 16]);
        assert!(standalone(&ttc, 2, None).is_none());
        assert!(standalone(b"not a font", 0, None).is_none());
        assert!(standalone(&font[..40], 0, None).is_none());
    }
}
