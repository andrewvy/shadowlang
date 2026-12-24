//! Packs: many immutable objects in one binary object, each compressed with zstd (see
//! docs/storage.md for the format and how stores use it).
//!
//! A pack is stored as `packs/<sha256 hex of its bytes>`, so it is checked against its name
//! like any content-addressed object. Inside, objects are grouped in key order into blocks of
//! about 64 KB, and each block is one zstd frame compressed with a dictionary trained on
//! Shadowlang definitions. The Hub codebase packs 8.2x smaller at level 9, index included;
//! one frame per object would give 6.1x (3.2x without the dictionary), and reading one object
//! still decompresses at most one block. Hashes never cover compressed bytes: an object's key is
//! the codebase's hash of its canonical JSON, exactly as when it is stored loose.
//!
//! Layout (integers little-endian):
//!
//!   magic "SHPK" | version u8 (1) | flags u8 (bit 0: a dictionary) | dictionary sha256 (32 bytes, zero without one)
//!   blocks: zstd frames, one after another
//!   index:  one zstd frame (no dictionary) holding: block count u32, then per block: offset u64,
//!           frame length u32, length u32; object count u32, then per object: key length u16,
//!           key (UTF-8), block u32, offset in the block u32, length u32
//!   trailer: index frame length u32 | index length u32 | sha256 of every byte before it (32 bytes)
//!
//! Keys are sorted and unique, and the index sits at the end so a writer streams blocks first.

use crate::recent::{Recent, number};
use sha2::{Digest, Sha256};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

/// Objects are grouped into blocks of at least this many bytes (the last one may be smaller).
pub const BLOCK: usize = 64 * 1024;
/// Unpacked blocks that this process keeps, in bytes: those of all its packs together. To
/// unpack one again takes about 0.1 ms.
const UNPACKED_BYTES: usize = 16 * 1024 * 1024;

/// By their pack's number and their place in it.
type Blocks = Recent<(u64, usize), Arc<Vec<u8>>>;
static UNPACKED: LazyLock<Mutex<Blocks>> = LazyLock::new(|| Mutex::new(Recent::new(UNPACKED_BYTES)));

pub const MAGIC: &[u8; 4] = b"SHPK";
pub const VERSION: u8 = 1;
const HEADER: usize = 4 + 1 + 1 + 32;
const TRAILER: usize = 4 + 4 + 32;
/// The largest object a pack may say it holds once decompressed: anything bigger is hostile.
pub const MAX_BODY: usize = 64 * 1024 * 1024;
/// The largest index of a pack, how many times smaller compression may have made it, and what one
/// may take in any case.
const MAX_INDEX: usize = 4 * MAX_BODY;
const MOST_SHRUNK: usize = 16;
const SMALL_INDEX: usize = 64 * 1024;
/// zstd level for packs: most of level 19's ratio on definitions, at a fraction of its time.
pub const LEVEL: i32 = 9;
/// zstd level for the small pack each local write makes (an edit's definitions): level 9 made
/// a packed `shadow edit` slower than writing loose files, and `repack` (or a Hub's) packs the
/// code densely later.
pub const FAST_LEVEL: i32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackError(pub String);

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PackError {}

fn bad(m: impl Into<String>) -> PackError {
    PackError(format!("not a valid pack: {}", m.into()))
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

// The names of binary objects (packs, dictionaries): the one place they are made and checked,
// so the digest can change without touching the stores. Unrelated to object keys, which the
// codebase's hashes make and which packs treat as opaque strings.

/// The name a pack or a dictionary with these bytes is stored under (`packs/<name>`, `dicts/<name>`).
pub fn content_name(bytes: &[u8]) -> String {
    // Always sh2 (full sha256), whatever SHADOW_HASH_VERSION says: a pack's header holds its
    // dictionary's 32 digest bytes, and no pack was ever written in sh1.
    shadow_core::hash::digest_with(pack_version(), bytes)
}

/// The hash version pack and dictionary names are written in.
fn pack_version() -> &'static shadow_core::hash::HashVersion {
    shadow_core::hash::version("sh2").expect("sh2 is in the registry")
}

/// Could this be a name `content_name` makes? A versioned digest (`sh2_<64 hex>`), in any
/// version this build reads.
pub fn is_content_name(name: &str) -> bool {
    !name.contains('.') && shadow_core::hash::is_hash(name) && shadow_core::hash::checkable_version(name).is_ok()
}

/// Do these bytes have this name? Checked in the version the name says.
pub fn has_content_name(name: &str, bytes: &[u8]) -> bool {
    is_content_name(name) && shadow_core::hash::checkable_version(name).is_ok_and(|v| shadow_core::hash::digest_with(v, bytes) == name)
}

/// A zstd dictionary, named by the sha256 of its bytes.
pub struct Dictionary {
    pub id: String,
    pub bytes: Vec<u8>,
    enc: zstd::dict::EncoderDictionary<'static>,
    enc_fast: zstd::dict::EncoderDictionary<'static>,
    dec: zstd::dict::DecoderDictionary<'static>,
}

impl Dictionary {
    pub fn new(bytes: Vec<u8>) -> Dictionary {
        Dictionary {
            id: content_name(&bytes),
            enc: zstd::dict::EncoderDictionary::copy(&bytes, LEVEL),
            enc_fast: zstd::dict::EncoderDictionary::copy(&bytes, FAST_LEVEL),
            dec: zstd::dict::DecoderDictionary::copy(&bytes),
            bytes,
        }
    }
}

impl std::fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Dictionary({})", self.id)
    }
}

/// The dictionary this build writes packs with: 32 KB trained on std and the Hub codebase
/// (`cargo run --release -p shadow-bench -- dict` makes it again).
static BUILTIN: &[u8] = include_bytes!("../dict/shadow-1.zdict");

pub fn builtin_dictionary() -> Arc<Dictionary> {
    static D: OnceLock<Arc<Dictionary>> = OnceLock::new();
    D.get_or_init(|| Arc::new(Dictionary::new(BUILTIN.to_vec()))).clone()
}

/// A pack of these objects (key, body), compressed with `dict` if given. Keys must be unique.
pub fn write_pack(items: &[(String, Vec<u8>)], dict: Option<&Dictionary>) -> Result<Vec<u8>, PackError> {
    write_pack_at(items, dict, false)
}

/// write_pack, at FAST_LEVEL if `fast` (any reader reads either).
pub fn write_pack_at(items: &[(String, Vec<u8>)], dict: Option<&Dictionary>, fast: bool) -> Result<Vec<u8>, PackError> {
    let level = if fast { FAST_LEVEL } else { LEVEL };
    let mut sorted: Vec<&(String, Vec<u8>)> = items.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    if sorted.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(PackError("a pack cannot hold a key twice".into()));
    }
    let mut out = Vec::with_capacity(HEADER + items.iter().map(|(_, b)| b.len() / 4).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    match dict {
        Some(d) => {
            out.push(1);
            out.extend_from_slice(&hex::decode(shadow_core::hash::hash_hex(&d.id).expect("a versioned name")).expect("a sha256"));
        }
        None => {
            out.push(0);
            out.extend_from_slice(&[0; 32]);
        }
    }
    let io = |e: std::io::Error| PackError(e.to_string());
    let mut c = match dict {
        Some(d) => zstd::bulk::Compressor::with_prepared_dictionary(if fast { &d.enc_fast } else { &d.enc }).map_err(io)?,
        None => zstd::bulk::Compressor::new(level).map_err(io)?,
    };
    let mut blocks: Vec<(u64, u32, u32)> = vec![];
    let mut entries = Vec::with_capacity(sorted.len());
    let mut block: Vec<u8> = Vec::with_capacity(BLOCK * 2);
    let mut flush = |block: &mut Vec<u8>, out: &mut Vec<u8>, blocks: &mut Vec<(u64, u32, u32)>| -> Result<(), PackError> {
        if !block.is_empty() {
            let frame = c.compress(block).map_err(io)?;
            blocks.push((out.len() as u64, frame.len() as u32, block.len() as u32));
            out.extend_from_slice(&frame);
            block.clear();
        }
        Ok(())
    };
    for (k, body) in sorted {
        if body.len() > MAX_BODY || k.len() > u16::MAX as usize {
            return Err(PackError(format!("{k}: too large for a pack")));
        }
        entries.push((k, blocks.len() as u32, block.len() as u32, body.len() as u32));
        block.extend_from_slice(body);
        if block.len() >= BLOCK {
            flush(&mut block, &mut out, &mut blocks)?;
        }
    }
    flush(&mut block, &mut out, &mut blocks)?;
    let mut index = Vec::new();
    index.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
    for (off, len, raw) in blocks {
        index.extend_from_slice(&off.to_le_bytes());
        index.extend_from_slice(&len.to_le_bytes());
        index.extend_from_slice(&raw.to_le_bytes());
    }
    index.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (k, blk, off, len) in entries {
        index.extend_from_slice(&(k.len() as u16).to_le_bytes());
        index.extend_from_slice(k.as_bytes());
        index.extend_from_slice(&blk.to_le_bytes());
        index.extend_from_slice(&off.to_le_bytes());
        index.extend_from_slice(&len.to_le_bytes());
    }
    let frame = zstd::bulk::compress(&index, level).map_err(io)?;
    out.extend_from_slice(&frame);
    out.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    out.extend_from_slice(&(index.len() as u32).to_le_bytes());
    let sum = Sha256::digest(&out);
    out.extend_from_slice(&sum);
    Ok(out)
}

#[derive(Debug, Clone, Copy)]
struct Block {
    offset: usize,
    len: usize,
    raw: usize,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    block: usize,
    offset: usize,
    len: usize,
}

/// A pack read into memory and checked: its trailer, that every block lies inside it, and every
/// object inside its block and after the one before it. Blocks are decompressed when they are
/// needed, and the ones used last are kept (UNPACKED_BYTES).
pub struct Pack {
    /// Tells its blocks from other packs' in UNPACKED.
    number: u64,
    bytes: Vec<u8>,
    dict: Option<String>,
    blocks: Vec<Block>,
    /// The index, decompressed, and where in it each object is, in key order.
    index: Vec<u8>,
    objects: Vec<u32>,
}

impl std::fmt::Debug for Pack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pack({} objects, {} bytes)", self.len(), self.bytes.len())
    }
}

/// Reads one part after another (integers little-endian), never past the end.
pub(crate) struct Reader<'a> {
    pub(crate) b: &'a [u8],
    pub(crate) at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], PackError> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.b.len()).ok_or_else(|| bad("the index runs past its end"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    pub(crate) fn u8(&mut self) -> Result<u8, PackError> {
        Ok(self.take(1)?[0])
    }
    pub(crate) fn u16(&mut self) -> Result<u16, PackError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().expect("2 bytes")))
    }
    pub(crate) fn u32(&mut self) -> Result<u32, PackError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    pub(crate) fn u64(&mut self) -> Result<u64, PackError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }
    fn object(&mut self) -> Result<(&'a str, Entry), PackError> {
        let len = self.u16()? as usize;
        let key = std::str::from_utf8(self.take(len)?).map_err(|_| bad("a key is not UTF-8"))?;
        Ok((key, Entry { block: self.u32()? as usize, offset: self.u32()? as usize, len: self.u32()? as usize }))
    }
}

impl Pack {
    pub fn parse(bytes: Vec<u8>) -> Result<Pack, PackError> {
        if bytes.len() < HEADER + 4 + TRAILER {
            return Err(bad("too short"));
        }
        if &bytes[..4] != MAGIC {
            return Err(bad("no SHPK magic"));
        }
        if bytes[4] != VERSION {
            return Err(PackError(format!("pack version {} is newer than this build reads (1); update shadow", bytes[4])));
        }
        let body_end = bytes.len() - 32;
        if Sha256::digest(&bytes[..body_end])[..] != bytes[body_end..] {
            return Err(bad("its checksum does not match (truncated or changed)"));
        }
        let dict = match bytes[5] {
            0 => None,
            1 => Some(format!("{}_{}", pack_version().name, hex::encode(&bytes[6..HEADER]))),
            f => return Err(bad(format!("unknown flags {f}"))),
        };
        let frame_len = u32::from_le_bytes(bytes[body_end - 8..body_end - 4].try_into().expect("4 bytes")) as usize;
        let index_len = u32::from_le_bytes(bytes[body_end - 4..body_end].try_into().expect("4 bytes")) as usize;
        let index_end = body_end - 8;
        let index_at = index_end.checked_sub(frame_len).filter(|i| *i >= HEADER).ok_or_else(|| bad("the index length is wrong"))?;
        // Names are hashes, which don't get much smaller: an index that did is hostile.
        if index_len > (SMALL_INDEX + MOST_SHRUNK * frame_len).min(MAX_INDEX) {
            return Err(bad("the index is too large"));
        }
        let index = zstd::bulk::decompress(&bytes[index_at..index_end], index_len).map_err(|e| bad(format!("the index: {e}")))?;
        if index.len() != index_len {
            return Err(bad("the index length is wrong"));
        }
        let mut r = Reader { b: &index, at: 0 };
        let nblocks = r.u32()? as usize;
        let mut blocks = Vec::with_capacity(nblocks.min(1 << 16));
        let mut next = HEADER;
        for i in 0..nblocks {
            let (offset, len, raw) = (r.u64()? as usize, r.u32()? as usize, r.u32()? as usize);
            // Blocks are back to back, from the header to the index.
            if offset != next || offset.checked_add(len).is_none_or(|e| e > index_at) {
                return Err(bad(format!("block {i} lies outside the pack")));
            }
            if raw > BLOCK + MAX_BODY {
                return Err(bad(format!("block {i} says it is {raw} bytes")));
            }
            next = offset + len;
            blocks.push(Block { offset, len, raw });
        }
        if next != index_at {
            return Err(bad("bytes between the blocks and the index"));
        }
        let n = r.u32()? as usize;
        let mut objects = vec![];
        let mut last: Option<&str> = None;
        let mut free = (0, 0);
        for _ in 0..n {
            let at = r.at as u32;
            let (key, e) = r.object()?;
            if blocks.get(e.block).is_none_or(|b| e.offset.checked_add(e.len).is_none_or(|end| end > b.raw)) {
                return Err(bad(format!("{key} lies outside its block")));
            }
            if last.is_some_and(|l| l >= key) {
                return Err(bad("keys out of order"));
            }
            // So the objects are never bigger than the blocks, and one pass over the blocks reads them.
            if (e.block, e.offset) < free {
                return Err(bad(format!("{key} lies before the end of the object before it")));
            }
            free = (e.block, e.offset + e.len);
            last = Some(key);
            objects.push(at);
        }
        if r.at != r.b.len() {
            return Err(bad("bytes after the index"));
        }
        objects.shrink_to_fit();
        Ok(Pack { number: number(), bytes, dict, blocks, index, objects })
    }

    /// Bytes of every block once decompressed (what reading the whole pack costs in memory).
    pub fn raw_size(&self) -> usize {
        self.blocks.iter().map(|b| b.raw).sum()
    }

    /// The sha256 of the dictionary the frames need, if any.
    pub fn dictionary(&self) -> Option<&str> {
        self.dict.as_deref()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.objects.iter().map(|at| self.object(*at).0)
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.find(key).is_some()
    }

    /// Bytes on disk or on the wire.
    pub fn size(&self) -> usize {
        self.bytes.len()
    }

    /// Bytes in memory, without the unpacked blocks.
    pub(crate) fn in_memory(&self) -> usize {
        self.bytes.len() + self.index.len() + size_of_val(&self.objects[..]) + size_of_val(&self.blocks[..])
    }

    fn object(&self, at: u32) -> (&str, Entry) {
        Reader { b: &self.index, at: at as usize }.object().expect("parse read it")
    }

    fn find(&self, key: &str) -> Option<Entry> {
        let i = self.objects.binary_search_by(|at| self.object(*at).0.cmp(key)).ok()?;
        Some(self.object(self.objects[i]).1)
    }

    /// One object's body, decompressed with `dict` (which must be the one the pack names).
    pub fn get(&self, key: &str, dict: Option<&Dictionary>) -> Result<Option<Vec<u8>>, PackError> {
        let Some(e) = self.find(key) else { return Ok(None) };
        let id = (self.number, e.block);
        let kept = UNPACKED.lock().unwrap().get(&id).cloned();
        let block = match kept {
            Some(b) => b,
            None => {
                let b = Arc::new(self.unpack(e.block, dict)?);
                UNPACKED.lock().unwrap().put(id, b.clone(), b.len());
                b
            }
        };
        Ok(Some(block[e.offset..e.offset + e.len].to_vec()))
    }

    fn unpack(&self, i: usize, dict: Option<&Dictionary>) -> Result<Vec<u8>, PackError> {
        let b = self.blocks[i];
        let frame = &self.bytes[b.offset..b.offset + b.len];
        let io = |e: std::io::Error| PackError(format!("block {i}: {e}"));
        let out = match (self.dict.as_deref(), dict) {
            (None, _) => zstd::bulk::Decompressor::new().map_err(io)?.decompress(frame, b.raw).map_err(io)?,
            (Some(want), Some(d)) if d.id == want => {
                zstd::bulk::Decompressor::with_prepared_dictionary(&d.dec).map_err(io)?.decompress(frame, b.raw).map_err(io)?
            }
            (Some(want), _) => return Err(PackError(format!("the pack needs dictionary {want}"))),
        };
        if out.len() != b.raw {
            return Err(PackError(format!("block {i} decompressed to {} bytes, not {}", out.len(), b.raw)));
        }
        Ok(out)
    }

    /// Every object, decompressed. No block is kept for later.
    pub fn all(&self, dict: Option<&Dictionary>) -> Result<Vec<(String, Vec<u8>)>, PackError> {
        let mut out = Vec::with_capacity(self.len());
        let mut open: Option<(usize, Vec<u8>)> = None;
        for at in &self.objects {
            let (key, e) = self.object(*at);
            let block = match open.take() {
                Some((i, b)) if i == e.block => b,
                _ => self.unpack(e.block, dict)?,
            };
            out.push((key.to_string(), block[e.offset..e.offset + e.len].to_vec()));
            open = Some((e.block, block));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<(String, Vec<u8>)> {
        (0..5000).map(|i| (format!("defs/k{i:05}"), format!(r#"{{"v":1,"def":{{"kind":"fn","body":{{"k":"lit","v":{i}}}}}}}"#).into_bytes())).collect()
    }

    #[test]
    fn round_trip_with_and_without_the_dictionary() {
        let d = builtin_dictionary();
        for dict in [None, Some(d.as_ref())] {
            let bytes = write_pack(&items(), dict).unwrap();
            let p = Pack::parse(bytes).unwrap();
            assert_eq!(p.len(), 5000);
            assert!(p.blocks.len() > 1, "more than one block");
            assert_eq!(p.dictionary(), dict.map(|d| d.id.as_str()));
            for (k, b) in items() {
                assert_eq!(p.get(&k, dict).unwrap().unwrap(), b);
            }
            assert_eq!(p.get("defs/none", dict).unwrap(), None);
            assert_eq!(p.all(dict).unwrap(), items());
        }
        let p = Pack::parse(write_pack(&items(), Some(&d)).unwrap()).unwrap();
        assert!(p.get("defs/k00001", None).is_err(), "frames need the dictionary the pack names");
    }

    #[test]
    fn the_same_objects_make_the_same_pack() {
        let mut shuffled = items();
        shuffled.reverse();
        let d = builtin_dictionary();
        assert_eq!(write_pack(&items(), Some(&d)).unwrap(), write_pack(&shuffled, Some(&d)).unwrap());
        assert!(write_pack(&[("a".into(), vec![]), ("a".into(), vec![1])], None).is_err());
    }

    /// The start of a pack, with this index behind it.
    fn with_index(mut out: Vec<u8>, index: &[u8]) -> Vec<u8> {
        let f = zstd::bulk::compress(index, 3).unwrap();
        out.extend_from_slice(&f);
        out.extend_from_slice(&(f.len() as u32).to_le_bytes());
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        let sum = Sha256::digest(&out);
        out.extend_from_slice(&sum);
        out
    }

    #[test]
    fn an_index_that_got_much_smaller_is_not_unpacked() {
        let start = || [&MAGIC[..], &[VERSION, 0], &[0; 32]].concat();
        // Neither a block nor an object.
        assert!(Pack::parse(with_index(start(), &[0; 8])).unwrap().is_empty());
        let zeros = with_index(start(), &vec![0; 4 << 20]);
        assert!(zeros.len() < 1024);
        assert!(Pack::parse(zeros).unwrap_err().0.contains("the index is too large"));
    }

    #[test]
    fn damaged_packs_are_refused() {
        let bytes = write_pack(&items(), None).unwrap();
        for i in [0, 4, 5, HEADER + 3, bytes.len() / 2, bytes.len() - 40, bytes.len() - 1] {
            let mut b = bytes.clone();
            b[i] ^= 0x40;
            assert!(Pack::parse(b).is_err(), "byte {i} flipped");
        }
        assert!(Pack::parse(bytes[..bytes.len() - 1].to_vec()).is_err());
        assert!(Pack::parse(vec![]).is_err());
        // Packs whose checksum holds but whose index lies.
        let assemble = |objects: &[(&str, u32, u32, u32)], block_at: u64| {
            let frame = zstd::bulk::compress(b"abcdef", 3).unwrap();
            let mut out = MAGIC.to_vec();
            out.extend_from_slice(&[VERSION, 0]);
            out.extend_from_slice(&[0; 32]);
            out.extend_from_slice(&frame);
            out.extend_from_slice(&frame);
            let mut index = 2u32.to_le_bytes().to_vec();
            for at in [block_at, block_at + frame.len() as u64] {
                index.extend_from_slice(&at.to_le_bytes());
                index.extend_from_slice(&(frame.len() as u32).to_le_bytes());
                index.extend_from_slice(&6u32.to_le_bytes());
            }
            index.extend_from_slice(&(objects.len() as u32).to_le_bytes());
            for (key, block, offset, len) in objects {
                index.extend_from_slice(&(key.len() as u16).to_le_bytes());
                index.extend_from_slice(key.as_bytes());
                for x in [block, offset, len] {
                    index.extend_from_slice(&x.to_le_bytes());
                }
            }
            with_index(out, &index)
        };
        let start = HEADER as u64;
        let good = Pack::parse(assemble(&[("k", 0, 2, 3), ("l", 0, 5, 1), ("m", 1, 0, 6)], start)).unwrap();
        assert_eq!(good.get("k", None).unwrap().unwrap(), b"cde");
        let all: Vec<Vec<u8>> = good.all(None).unwrap().into_iter().map(|(_, b)| b).collect();
        assert_eq!(all, [b"cde".to_vec(), b"f".to_vec(), b"abcdef".to_vec()]);
        let refused = |objects: &[(&str, u32, u32, u32)], block_at: u64| Pack::parse(assemble(objects, block_at)).unwrap_err().0;
        assert!(refused(&[("k", 0, 2, 5)], start).contains("outside its block"));
        assert!(refused(&[("k", 2, 0, 1)], start).contains("outside its block"), "no such block");
        assert!(refused(&[("k", 0, 0, 1)], start + 1).contains("block 0 lies outside"), "a block out of place");
        assert!(refused(&[("k", 0, 0, 1), ("k", 0, 1, 1)], start).contains("keys out of order"));
        // Objects can't share bytes, or a small pack could stand for any number of them.
        for second in [("l", 0, 0, 6), ("l", 0, 5, 1), ("l", 0, 0, 0)] {
            assert!(refused(&[("k", 0, 1, 5), second], start).contains("before the end of the object before it"), "{second:?}");
        }
        assert!(refused(&[("k", 1, 0, 1), ("l", 0, 0, 1)], start).contains("before the end of the object before it"), "a block before");
    }
}
