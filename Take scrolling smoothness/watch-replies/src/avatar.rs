//! Contact pictures. The phone compresses each chat's 64 x 64 picture (DCT blocks + an adaptive range coder, same
//! scheme as the music app's cover art) to well under a kilobyte and sends it as `r1V` pieces; once a picture is
//! fully received it is decoded once into a plain 64 x 64 RGB565 file (`av0` ...), which is what `draw` reads, at
//! any size, a row at a time, exactly as before - only the wire format and the receive step changed.
//!
//! `r1G id hash(4) q(2) total(2)`: a new picture for chat `id` is about to arrive: `hash` identifies it (so the
//! watch can tell the phone "I already have this one"), `q` is the quantiser it was compressed with, `total` is
//! its compressed length in bytes. `r1V id n bytes`: piece `n` (bits 0..6; bit 7 marks the last one) of that
//! picture, up to 123 bytes each. `r1V id 0xFF`: this chat has no picture (any it had is forgotten). Replies
//! (`r1vK` / `r1vN`) echo the announced four-byte hash so Android can match a delayed acknowledgement exactly.

use cmf_wp2_ui::Surface;

/// Side of the stored (decoded) picture, and its size in bytes.
const SIDE: i32 = 64;
const ROW: usize = SIDE as usize * 2;
const BYTES: u32 = (SIDE * SIDE * 2) as u32;
const FILE_WRITE_CHUNK: usize = cmf_wp2_app::FILE_CHUNK;

/// Apply the SDK's bounded-write contract consistently in production and in the host tests.
fn write_chunks(data: &[u8], append: bool, mut write: impl FnMut(&[u8], bool) -> bool) -> bool {
    for (index, part) in data.chunks(FILE_WRITE_CHUNK).enumerate() {
        if !write(part, append || index != 0) { return false; }
    }
    true
}

const NAMES: [&str; 16] = ["av0", "av1", "av2", "av3", "av4", "av5", "av6", "av7", "av8", "av9", "av10", "av11", "av12", "av13", "av14", "av15"];

#[cfg(not(test))]
mod io {
    use super::write_chunks;
    use cmf_wp2_app::Api;
    use core::sync::atomic::{AtomicPtr, Ordering::Relaxed};
    static API: AtomicPtr<Api> = AtomicPtr::new(core::ptr::null_mut());
    pub fn init(api: &'static Api) {
        API.store(api as *const Api as *mut Api, Relaxed);
    }
    pub fn api() -> Option<&'static Api> {
        // SAFETY: set once from `main` with a `&'static Api`.
        unsafe { API.load(Relaxed).as_ref() }
    }
    pub fn read(name: &str, skip: usize, buf: &mut [u8]) -> bool {
        api().is_some_and(|a| a.file_read(name, skip, buf) == buf.len() as i32)
    }
    pub fn write(name: &str, data: &[u8], append: bool) -> bool {
        let Some(a) = api() else { return false; };
        // The SDK FILE record is 2048 bytes, with 6 bytes of record header and up to
        // 20 bytes for the name. A single file_write therefore accepts at most
        // FILE_CHUNK (2022) bytes. Avatars are 8192 bytes when decoded to RGB565.
        // Replace on the first chunk, append the remainder, and remove a partial
        // file if any chunk fails so it can never be mistaken for a complete image.
        let ok = write_chunks(data, append, |part, should_append| {
            a.file_write(name, part, should_append) >= 0
        });
        if !ok && !append {
            let _ = a.file_delete(name);
        }
        ok
    }
}

/// The tests have no watch: a real in-memory store, so a `handle()`/`draw()` round trip in a test is genuine.
#[cfg(test)]
mod io {
    use super::{write_chunks, FILE_WRITE_CHUNK};
    use std::collections::HashMap;
    use std::sync::Mutex;
    static FILES: Mutex<Option<HashMap<std::string::String, std::vec::Vec<u8>>>> = Mutex::new(None);
    fn with<R>(f: impl FnOnce(&mut HashMap<std::string::String, std::vec::Vec<u8>>) -> R) -> R {
        let mut g = FILES.lock().unwrap_or_else(|e| e.into_inner());
        f(g.get_or_insert_with(HashMap::new))
    }
    pub fn read(name: &str, skip: usize, buf: &mut [u8]) -> bool {
        with(|f| match f.get(name) {
            Some(v) if v.len() >= skip + buf.len() => { buf.copy_from_slice(&v[skip..skip + buf.len()]); true }
            _ => false,
        })
    }
    // Mirror the real SDK FILE record limit (2048 - 6 - 20 = 2022 bytes).
    pub fn write(name: &str, data: &[u8], append: bool) -> bool {
        with(|f| {
            let v = f.entry(name.to_string()).or_default();
            write_chunks(data, append, |part, should_append| {
                if part.len() > FILE_WRITE_CHUNK { return false; }
                if !should_append { v.clear(); }
                v.extend_from_slice(part);
                true
            })
        })
    }
    pub fn file_len(name: &str) -> Option<usize> {
        with(|f| f.get(name).map(|v| v.len()))
    }
}

/// Called once when the app starts: remembers the API and reloads which pictures the watch already holds.
#[cfg(not(test))]
pub fn init(api: &'static cmf_wp2_app::Api) {
    io::init(api);
    let mut b = [0u8; IDX_LEN];
    if io::read(IDX_FILE, 0, &mut b) {
        apply_index(&b);
        validate_stored_pictures();
    }
}
#[cfg(test)]
pub fn init(_: &'static cmf_wp2_app::Api) {}

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};

// ---- what the watch keeps between runs ----
//
// Each picture file (`av0` ...) stays on the watch after the app closes, already decoded to plain RGB565. A small
// index file (`avx`) says which of them are complete, as the phone's fingerprint (a 32-bit hash of the *compressed*
// bytes) of each picture. When the app starts it reports the index to the phone (`index_msg`), and the phone then
// sends only the pictures that are new or have changed.

const IDX_FILE: &str = "avx";
const IDX_LEN: usize = 4 + 16 * 4;
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU32 = AtomicU32::new(0);
/// Fingerprint of the complete picture in each slot; 0 = none, or not known (the phone then sends it again).
static HASH: [AtomicU32; 16] = [ZERO; 16];
/// What the phone announced (`r1G`) for the picture now arriving in each slot: fingerprint, quantiser, length.
static PEND_HASH: [AtomicU32; 16] = [ZERO; 16];
static PEND_Q: [AtomicU32; 16] = [ZERO; 16];
static PEND_LEN: [AtomicU32; 16] = [ZERO; 16];
/// Slots with a received `r1G`; prevents an unrelated/bare piece from echoing an old slot hash.
static PEND_VALID: AtomicU32 = AtomicU32::new(0);
/// A reply for the phone waiting to be sent (see `take_reply`): kind << 16 | chat id << 8 | piece, or 0.
static REPLY: AtomicU32 = AtomicU32::new(0);
/// Fingerprint for the transfer that produced REPLY, so delayed K/NAK replies can be matched exactly.
static REPLY_HASH: AtomicU32 = AtomicU32::new(0);
/// True once the phone has been told about a gap in the pieces, until a piece is accepted again (one report per gap).
static NAKED: AtomicBool = AtomicBool::new(false);

fn save_index() {
    let mut b = [0u8; IDX_LEN];
    b[..4].copy_from_slice(b"AVX1");
    for i in 0..16 {
        b[4 + 4 * i..8 + 4 * i].copy_from_slice(&HASH[i].load(Relaxed).to_le_bytes());
    }
    let _ = io::write(IDX_FILE, &b, false);
}

fn apply_index(b: &[u8]) {
    if b.len() < IDX_LEN || &b[..4] != b"AVX1" {
        return;
    }
    for i in 0..16 {
        let h = u32::from_le_bytes([b[4 + 4 * i], b[5 + 4 * i], b[6 + 4 * i], b[7 + 4 * i]]);
        HASH[i].store(h, Relaxed);
        if h != 0 {
            HAVE.fetch_or(1 << i, Relaxed);
        } else {
            HAVE.fetch_and(!(1 << i), Relaxed);
        }
    }
}

/// The persistent index and image files are written separately. Refuse an index entry whose decoded 64x64 RGB565
/// file is missing or truncated; otherwise the phone would believe the watch has a picture that draw() cannot read.
fn validate_stored_pictures() {
    let mut first = [0u8; ROW];
    let mut last = [0u8; ROW];
    let mut changed = false;
    for i in 0..16 {
        if HASH[i].load(Relaxed) == 0 { continue; }
        let complete = io::read(NAMES[i], 0, &mut first)
            && io::read(NAMES[i], BYTES as usize - ROW, &mut last);
        if !complete {
            HASH[i].store(0, Relaxed);
            HAVE.fetch_and(!(1 << i), Relaxed);
            changed = true;
        }
    }
    if changed { save_index(); }
}

/// `r1vI` + the 16 fingerprints (little endian), sent to the phone right after hello: what the watch already holds.
pub fn index_msg() -> [u8; 4 + 16 * 4] {
    let mut m = [0u8; 4 + 16 * 4];
    m[..4].copy_from_slice(b"r1vI");
    for i in 0..16 {
        m[4 + 4 * i..8 + 4 * i].copy_from_slice(&HASH[i].load(Relaxed).to_le_bytes());
    }
    m
}

fn pending_hash(slot: usize) -> u32 {
    if PEND_VALID.load(Relaxed) & (1 << slot) != 0 { PEND_HASH[slot].load(Relaxed) } else { 0 }
}

fn reply(kind: u8, id: u8, piece: u8, hash: u32) {
    REPLY_HASH.store(hash, Relaxed);
    REPLY.store((kind as u32) << 16 | (id as u32) << 8 | piece as u32, Relaxed);
}

/// A message for the phone about the picture that just arrived or went wrong. It includes the picture hash so a
/// delayed acknowledgement cannot be mistaken for a newer transfer to the same chat slot. Take it after every `handle`.
pub fn take_reply() -> Option<[u8; 10]> {
    let v = REPLY.swap(0, Relaxed);
    (v != 0).then(|| {
        let hash = REPLY_HASH.swap(0, Relaxed).to_le_bytes();
        [b'r', b'1', b'v', (v >> 16) as u8, (v >> 8) as u8, v as u8, hash[0], hash[1], hash[2], hash[3]]
    })
}

// ---- receiving a picture ----
//
// Incoming pieces are just the compressed bytes, kept in `CBUF` (small - a few hundred bytes to ~1.5 KB at the
// quantiser the phone uses) until the last one arrives; only then is anything decoded or written to flash, once,
// as plain RGB565 in the file `draw` already knows how to read.

/// Generous headroom over what the phone is expected to send (around 1.5 KB at its normal quality).
const MAX_COMP: usize = 2200;
static mut CBUF: [u8; MAX_COMP] = [0; MAX_COMP];

/// Which chats (by id) have a picture on the watch.
static HAVE: AtomicU32 = AtomicU32::new(0);
/// The chat whose picture is arriving, the piece expected next, and the compressed bytes received so far.
static WRITING: AtomicU8 = AtomicU8::new(0);
static EXPECT: AtomicU8 = AtomicU8::new(0);
static POS: AtomicU32 = AtomicU32::new(0);

fn bit(id: u8) -> u32 { 1 << (id & 15) }

pub fn has(id: u8) -> bool { HAVE.load(Relaxed) & bit(id) != 0 }

/// An `r1V` (a piece) or `r1G` (what's about to arrive) message from the phone; true when the picture of some chat
/// changed (the screen is drawn again). Anything the phone should hear back is left for `take_reply`.
pub fn handle(msg: &[u8]) -> bool {
    if msg.len() >= 12 && msg[2] == b'G' {
        let slot = (msg[3] & 15) as usize;
        PEND_HASH[slot].store(u32::from_le_bytes([msg[4], msg[5], msg[6], msg[7]]), Relaxed);
        PEND_Q[slot].store(u16::from_le_bytes([msg[8], msg[9]]) as u32, Relaxed);
        PEND_LEN[slot].store(u16::from_le_bytes([msg[10], msg[11]]) as u32, Relaxed);
        PEND_VALID.fetch_or(1 << slot, Relaxed);
        return false;
    }
    if msg.len() < 5 { return false; }
    let (id, n) = (msg[3], msg[4]);
    let slot = (id & 15) as usize;
    if n == 0xFF {
        HAVE.fetch_and(!bit(id), Relaxed);
        PEND_VALID.fetch_and(!bit(id), Relaxed);
        if WRITING.load(Relaxed) == id {
            WRITING.store(0, Relaxed);
            EXPECT.store(0, Relaxed);
            POS.store(0, Relaxed);
            NAKED.store(false, Relaxed);
        }
        if HASH[slot].swap(0, Relaxed) != 0 { save_index(); }
        return true;
    }
    let (idx, last) = (n & 0x7F, n & 0x80 != 0);
    if idx == 0 {
        // a new picture starts: the old one is not used while it arrives, and is not kept in the index either
        HAVE.fetch_and(!bit(id), Relaxed);
        if HASH[slot].swap(0, Relaxed) != 0 { save_index(); }
        (WRITING.store(id, Relaxed), EXPECT.store(0, Relaxed), POS.store(0, Relaxed));
        NAKED.store(false, Relaxed);
    }
    let writing = WRITING.load(Relaxed) == id;
    let expect = if writing { EXPECT.load(Relaxed) } else { 0 };
    if !writing || idx != expect {
        // A piece ahead of the one expected means one was lost: tell the phone once where to start again. A piece
        // that came twice (idx before the expected one) is just ignored.
        if (!writing || idx > expect) && !NAKED.swap(true, Relaxed) {
            reply(b'N', id, expect, pending_hash(slot));
        }
        return false;
    }
    NAKED.store(false, Relaxed);
    let data = &msg[5..];
    let at = POS.load(Relaxed) as usize;
    if at + data.len() > MAX_COMP {
        WRITING.store(0, Relaxed);
        reply(b'N', id, 0, pending_hash(slot));
        PEND_VALID.fetch_and(!bit(id), Relaxed);
        return false;
    }
    // SAFETY: the app has one thread (the tests that use this take a lock).
    unsafe { (&mut *core::ptr::addr_of_mut!(CBUF))[at..at + data.len()].copy_from_slice(data) };
    let pos = (at + data.len()) as u32;
    POS.store(pos, Relaxed);
    EXPECT.store(idx.wrapping_add(1), Relaxed);
    if !last {
        return false;
    }
    WRITING.store(0, Relaxed);
    if pos != PEND_LEN[slot].load(Relaxed) {
        reply(b'N', id, 0, pending_hash(slot)); // the wrong size: start again
        PEND_VALID.fetch_and(!bit(id), Relaxed);
        return false;
    }
    // SAFETY: as above.
    let compressed = unsafe { &(&*core::ptr::addr_of!(CBUF))[..pos as usize] };
    if !codec::decode_to_file(compressed, PEND_Q[slot].load(Relaxed) as i32, NAMES[slot]) {
        reply(b'N', id, 0, pending_hash(slot)); // corrupt transfer: start again
        PEND_VALID.fetch_and(!bit(id), Relaxed);
        return false;
    }
    HAVE.fetch_or(bit(id), Relaxed);
    let h = PEND_HASH[slot].load(Relaxed);
    HASH[slot].store(h, Relaxed);
    if h != 0 { save_index(); }
    reply(b'K', id, 0, h);
    PEND_VALID.fetch_and(!bit(id), Relaxed);
    true
}

/// 8-bit red, green, blue of dot `x` of a row of RGB565 dots.
fn rgb(row: &[u8], x: usize) -> (i32, i32, i32) {
    let c = row[2 * x] as i32 | (row[2 * x + 1] as i32) << 8;
    let (r, g, b) = ((c >> 11) & 31, (c >> 5) & 63, c & 31);
    ((r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2))
}

fn isqrt(n: i32) -> i32 {
    if n <= 0 { return 0; }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x { x = y; y = (x + n / x) / 2; }
    x
}

fn pack565(r: i32, g: i32, b: i32) -> u16 {
    (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3)
}

fn unpack565(c: u16) -> (i32, i32, i32) {
    let (r, g, b) = ((c >> 11) as i32 & 31, (c >> 5) as i32 & 63, c as i32 & 31);
    ((r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2))
}

/// Unpacks a compressed picture (DCT blocks + range coder, same scheme as the music app's cover art) straight into
/// a 64 x 64 RGB565 file. Runs once, right when a transfer finishes - `draw` never sees compressed bytes.
mod codec {
    use super::{io, pack565, BYTES, ROW};

    const SIDE: usize = 64;
    const GW: usize = SIDE / 16;
    const GH: usize = SIDE / 16;
    const MAX_BLOCKS: usize = 6 * GW * GH;
    const LEVEL_MAX: i32 = 2047;
    const HALF: u16 = 1024;

    const BASIS: [[i32; 8]; 8] = [
        [1448, 1448, 1448, 1448, 1448, 1448, 1448, 1448],
        [2009, 1703, 1138, 400, -400, -1138, -1703, -2009],
        [1892, 784, -784, -1892, -1892, -784, 784, 1892],
        [1703, -400, -2009, -1138, 1138, 2009, 400, -1703],
        [1448, -1448, -1448, 1448, 1448, -1448, -1448, 1448],
        [1138, -2009, 400, 1703, -1703, -400, 2009, -1138],
        [784, -1892, 1892, -784, -784, 1892, -1892, 784],
        [400, -1138, 1703, -2009, 2009, -1703, 1138, -400],
    ];
    const ZIGZAG: [u8; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14,
        21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53,
        60, 61, 54, 47, 55, 62, 63,
    ];

    fn band(p: usize) -> usize {
        match p { 0..=2 => 0, 3..=5 => 1, 6..=9 => 2, 10..=14 => 3, 15..=21 => 4, 22..=35 => 5, _ => 6 }
    }
    fn step(q: i32, chroma: bool, f: usize) -> i32 {
        let w = match (f, chroma) {
            (0, false) => 10, (0, true) => 12,
            (f, false) => 16 + 3 * f as i32, (f, true) => 14 + 4 * f as i32,
        };
        ((q * w + 8) / 16).max(1)
    }
    fn predict(left: Option<i32>, top: Option<i32>, corner: i32) -> i32 {
        match (left, top) {
            (None, None) => 0,
            (Some(l), None) => l,
            (None, Some(t)) => t,
            (Some(l), Some(t)) => {
                let (hi, lo) = (l.max(t), l.min(t));
                if corner >= hi { lo } else if corner <= lo { hi } else { l + t - corner }
            }
        }
    }
    fn plane(c: usize) -> (usize, usize) {
        match c { 0 => (0, 2 * GW), 1 => (4 * GW * GH, GW), _ => (5 * GW * GH, GW) }
    }
    fn group_blocks(gx: usize, gy: usize) -> [(usize, usize, usize); 6] {
        [(0, 2 * gx, 2 * gy), (0, 2 * gx + 1, 2 * gy), (0, 2 * gx, 2 * gy + 1), (0, 2 * gx + 1, 2 * gy + 1), (1, gx, gy), (2, gx, gy)]
    }

    struct Coder<'a> { data: &'a [u8], at: usize, range: u32, code: u32 }
    impl<'a> Coder<'a> {
        fn new(data: &'a [u8]) -> Coder<'a> {
            let mut c = Coder { data, at: 0, range: u32::MAX, code: 0 };
            for _ in 0..4 { c.code = (c.code << 8) | c.byte(); }
            c
        }
        fn byte(&mut self) -> u32 { let v = self.data.get(self.at).copied().unwrap_or(0); self.at += 1; v as u32 }
        fn whole(&self) -> bool { self.at <= self.data.len() }
        fn refill(&mut self) { while self.range < 1 << 24 { self.range <<= 8; self.code = (self.code << 8) | self.byte(); } }
        fn bit(&mut self, p: &mut u16) -> bool {
            let bound = (self.range >> 11) * *p as u32;
            let one = self.code >= bound;
            if one { self.code -= bound; self.range -= bound; *p -= *p >> 4; } else { self.range = bound; *p += (2048 - *p) >> 4; }
            self.refill(); one
        }
        fn flat(&mut self) -> bool { self.range >>= 1; let one = self.code >= self.range; if one { self.code -= self.range; } self.refill(); one }
        fn number(&mut self, p: &mut [u16]) -> i32 {
            let mut n = 0;
            while n < 12 && self.bit(&mut p[n.min(11)]) { n += 1; }
            let mut v = 1i32;
            for _ in 0..n { v = (v << 1) | self.flat() as i32; }
            v - 1
        }
    }

    struct Work {
        dc: [i16; MAX_BLOCKS], dc_zero: [u16; 2], dc_mag: [u16; 24], more: [u16; 128], nonzero: [u16; 128],
        one: [u16; 14], mag: [u16; 24], block: [i32; 64], pixels: [u8; 64],
    }
    impl Work {
        const fn fresh() -> Work {
            Work {
                dc: [0; MAX_BLOCKS], dc_zero: [HALF; 2], dc_mag: [HALF; 24], more: [HALF; 128], nonzero: [HALF; 128],
                one: [HALF; 14], mag: [HALF; 24], block: [0; 64], pixels: [0; 64],
            }
        }
    }
    // No allocator here (the firmware is `no_std`): the decode workspace and the raw-pixel output both live in
    // the app's image, same as the other big buffers in this file, and are reset at the top of every decode.
    // Zero to start with (so it costs no flash space, unlike `Work::fresh()`'s non-zero fields) - `decode_to_file`
    // overwrites it with the real starting values before it is ever read.
    static mut WORK: Work = Work {
        dc: [0; MAX_BLOCKS], dc_zero: [0; 2], dc_mag: [0; 24], more: [0; 128], nonzero: [0; 128],
        one: [0; 14], mag: [0; 24], block: [0; 64], pixels: [0; 64],
    };
    static mut RAW: [u8; BYTES as usize] = [0; BYTES as usize];

    fn transform(w: &mut Work) {
        let mut t = [0i32; 64];
        for x in 0..8 { for v in 0..8 {
            let mut sum = 0i32;
            for u in 0..8 { sum += BASIS[u][x] * w.block[u * 8 + v]; }
            t[x * 8 + v] = (sum + 64) >> 7;
        } }
        for x in 0..8 { for y in 0..8 {
            let mut sum = 0i32;
            for v in 0..8 { sum += t[x * 8 + v] * BASIS[v][y]; }
            w.pixels[x * 8 + y] = (((sum + (1 << 16)) >> 17) + 128).clamp(0, 255) as u8;
        } }
    }

    /// Decodes `data` (compressed at quantiser `q`) and writes the result straight to `name` as 64 x 64 RGB565.
    /// False on any sign the stream doesn't match what was announced (ran past the end): the caller asks again.
    pub fn decode_to_file(data: &[u8], q: i32, name: &str) -> bool {
        // SAFETY: `handle()` only ever calls this for one transfer at a time, on the app's single thread
        // (the tests that reach it serialise through `LOCK`, same as the other shared buffers in this file).
        let w = unsafe { &mut *core::ptr::addr_of_mut!(WORK) };
        *w = Work::fresh();
        let mut c = Coder::new(data);
        // one group at a time: decode its 4 Y + 1 Cb + 1 Cr blocks, then pack that 16 x 16 region straight to RGB565
        let raw = unsafe { &mut *core::ptr::addr_of_mut!(RAW) };
        for gy in 0..GH { for gx in 0..GW {
            let mut y_px = [[0u8; 16]; 16];
            let mut cb_px = [[0u8; 8]; 8];
            let mut cr_px = [[0u8; 8]; 8];
            for (n, (p, bx, by)) in group_blocks(gx, gy).into_iter().enumerate() {
                let k = (p > 0) as usize;
                let (first, across) = plane(p);
                let at = first + by * across + bx;
                let mut diff = 0;
                if c.bit(&mut w.dc_zero[k]) {
                    let negative = c.flat();
                    diff = c.number(&mut w.dc_mag[k * 12..k * 12 + 12]) + 1;
                    if negative { diff = -diff; }
                }
                let left = (bx > 0).then(|| w.dc[at - 1] as i32);
                let top = (by > 0).then(|| w.dc[at - across] as i32);
                let corner = if bx > 0 && by > 0 { w.dc[at - across - 1] as i32 } else { 0 };
                let dc_level = (predict(left, top, corner) + diff).clamp(-LEVEL_MAX, LEVEL_MAX);
                w.dc[at] = dc_level as i16;
                w.block = [0; 64];
                w.block[0] = dc_level * step(q, p > 0, 0);
                let mut i = 1usize;
                let mut ask = true;
                while i < 64 {
                    if ask && !c.bit(&mut w.more[k * 64 + i]) { break; }
                    if i < 63 && !c.bit(&mut w.nonzero[k * 64 + i]) { i += 1; ask = false; continue; }
                    let negative = c.flat();
                    let mut v = 1;
                    if c.bit(&mut w.one[k * 7 + band(i)]) { v = (c.number(&mut w.mag[k * 12..k * 12 + 12]) + 2).min(LEVEL_MAX); }
                    if negative { v = -v; }
                    let z = ZIGZAG[i] as usize;
                    w.block[z] = (v * step(q, p > 0, z / 8 + z % 8)).clamp(-2048, 2048);
                    i += 1;
                    ask = true;
                }
                if !c.whole() { return false; }
                transform(w);
                match p {
                    0 => { let (ox, oy) = (if n == 1 || n == 3 { 8 } else { 0 }, if n >= 2 { 8 } else { 0 }); for yy in 0..8 { for xx in 0..8 { y_px[oy + yy][ox + xx] = w.pixels[xx * 8 + yy]; } } }
                    1 => { for yy in 0..8 { for xx in 0..8 { cb_px[yy][xx] = w.pixels[xx * 8 + yy]; } } }
                    _ => { for yy in 0..8 { for xx in 0..8 { cr_px[yy][xx] = w.pixels[xx * 8 + yy]; } } }
                }
            }
            // pack this group's 16 x 16 region (nearest-neighbour chroma upsampling) straight into the raw image
            for yy in 0..16 { for xx in 0..16 {
                let yv = y_px[yy][xx] as i32;
                let cb = cb_px[yy / 2][xx / 2] as i32 - 128;
                let cr = cr_px[yy / 2][xx / 2] as i32 - 128;
                let r = (yv + ((91881 * cr + 32768) >> 16)).clamp(0, 255);
                let g = (yv - ((22554 * cb + 46802 * cr + 32768) >> 16)).clamp(0, 255);
                let b = (yv + ((116130 * cb + 32768) >> 16)).clamp(0, 255);
                let v = pack565(r, g, b);
                let gxp = gx * 16 + xx;
                let gyp = gy * 16 + yy;
                let at = gyp * ROW + gxp * 2;
                raw[at] = v as u8;
                raw[at + 1] = (v >> 8) as u8;
            } }
        } }
        if !c.whole() { return false; }
        // The SDK file API has a 2022-byte per-call limit. io::write splits this
        // 8192-byte RGB565 image into bounded writes and appends the later chunks.
        io::write(name, raw, false)
    }
}

/// Rows of the picture read from its file at once (a file read is slow: 8 rows per read, not 1).
const WIN: usize = 8;
const MAX_D: i32 = 96;

// The buffers live in the app's image (the watch copies a picture row from there in one go: `Api::pixels` wants its pixels
// in the app block, not on the stack) and cost 1.2 KB. The tests run on several threads, so they use their own.
#[cfg(not(test))]
static mut ROW_PX: [u16; MAX_D as usize] = [0; MAX_D as usize];
#[cfg(not(test))]
static mut WINDOW: [u8; WIN * ROW] = [0; WIN * ROW];

/// Puts one row of finished dots on the screen at (`x`, `y`).
#[cfg(not(test))]
fn blit(_s: &mut impl Surface, x: i32, y: i32, row: &[u16]) {
    if let Some(a) = io::api() {
        let _ = a.pixels(row, x as i16, y as i16, row.len() as u16, 1);
    }
}

#[cfg(test)]
fn blit(s: &mut impl Surface, x: i32, y: i32, row: &[u16]) {
    let (mut start, mut at) = (0, 0);
    while at <= row.len() {
        if at == row.len() || row[at] != row[start] {
            s.rect(x + start as i32, y, (at - start) as i32, 1, row[start]);
            start = at;
        }
        at += 1;
    }
}

/// Draws chat `id`'s picture as a smooth circle of diameter `d` centred on (`cx`, `cy`); false when it has none.
/// The picture is scaled with bilinear filtering and the circle's edge is anti-aliased against what is behind it:
/// black above row `edge_y`, `below` from that row down (the card's colour). One row at a time goes to the screen.
pub fn draw(s: &mut impl Surface, id: u8, cx: i32, cy: i32, d: i32, edge_y: i32, below: u16) -> bool {
    #[cfg(not(test))]
    {
        // SAFETY: the app has one thread; nothing else touches these.
        let (out, win) = unsafe { (&mut *core::ptr::addr_of_mut!(ROW_PX), &mut *core::ptr::addr_of_mut!(WINDOW)) };
        draw_with(s, id, cx, cy, d, edge_y, below, out, win)
    }
    #[cfg(test)]
    {
        let (mut out, mut win) = ([0u16; MAX_D as usize], [0u8; WIN * ROW]);
        draw_with(s, id, cx, cy, d, edge_y, below, &mut out, &mut win)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_with(s: &mut impl Surface, id: u8, cx: i32, cy: i32, d: i32, edge_y: i32, below: u16, out: &mut [u16; MAX_D as usize], win: &mut [u8; WIN * ROW]) -> bool {
    if !has(id) || !(8..=MAX_D).contains(&d) { return false; }
    let name = NAMES[(id & 15) as usize];
    let (x0, y0) = (cx - d / 2, cy - d / 2);
    let side = SIDE as i32;
    let mut base = -100i32; // the first picture row in `win`
    let (br, bg, bb) = unpack565(below);
    for dy in 0..d {
        // the two source rows this output row sits between (in 1/256 of a source row)
        let py = (((2 * dy + 1) * side * 256) / (2 * d) - 128).clamp(0, (side - 1) * 256);
        let (sy, wy) = (py >> 8, py & 255);
        let sy1 = (sy + 1).min(side - 1);
        if sy < base || sy1 >= base + WIN as i32 {
            base = sy;
            let n = (WIN as i32).min(side - base) as usize;
            if !io::read(name, base as usize * ROW, &mut win[..n * ROW]) { return true; }
        }
        let r0 = &win[(sy - base) as usize * ROW..][..ROW];
        let r1 = &win[(sy1 - base) as usize * ROW..][..ROW];
        let v = 2 * dy + 1 - d;
        let (back_r, back_g, back_b) = if y0 + dy >= edge_y { (br, bg, bb) } else { (0, 0, 0) };
        let (mut lo, mut hi) = (d, -1);
        for dx in 0..d {
            let h = 2 * dx + 1 - d;
            let d2 = h * h + v * v;
            let cover = if d2 <= (d - 2) * (d - 2) { 256 } else if d2 > (d + 2) * (d + 2) { 0 } else { ((d - isqrt(d2) + 1) * 128).clamp(0, 256) };
            if cover == 0 { continue; }
            let px = (((2 * dx + 1) * side * 256) / (2 * d) - 128).clamp(0, (side - 1) * 256);
            let (sx, wx) = (px >> 8, px & 255);
            let sx1 = (sx + 1).min(side - 1) as usize;
            let sx = sx as usize;
            let (a, b2, c2, d2c) = (rgb(r0, sx), rgb(r0, sx1), rgb(r1, sx), rgb(r1, sx1));
            let mix = |p: i32, q: i32, r: i32, t: i32| {
                let top = p * (256 - wx) + q * wx;
                let bot = r * (256 - wx) + t * wx;
                (top * (256 - wy) + bot * wy) >> 16
            };
            let (mut r, mut g, mut b) = (mix(a.0, b2.0, c2.0, d2c.0), mix(a.1, b2.1, c2.1, d2c.1), mix(a.2, b2.2, c2.2, d2c.2));
            if cover < 256 {
                r = (r * cover + back_r * (256 - cover)) >> 8;
                g = (g * cover + back_g * (256 - cover)) >> 8;
                b = (b * cover + back_b * (256 - cover)) >> 8;
            }
            out[dx as usize] = pack565(r, g, b);
            lo = lo.min(dx);
            hi = hi.max(dx);
        }
        if hi >= lo {
            blit(s, x0 + lo, y0 + dy, &out[lo as usize..=hi as usize]);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use cmf_wp2_ui::{Fb, SIZE};
    use std::sync::Mutex;

    /// The picture state is shared by the whole app, so the tests that receive pictures take turns.
    static LOCK: Mutex<()> = Mutex::new(());

    fn piece(id: u8, n: u8, len: usize) -> std::vec::Vec<u8> {
        let mut v = std::vec![b'r', b'1', b'V', id, n];
        v.extend(std::iter::repeat(7u8).take(len));
        v
    }
    fn piece_bytes(id: u8, n: u8, data: &[u8]) -> std::vec::Vec<u8> {
        let mut v = std::vec![b'r', b'1', b'V', id, n];
        v.extend_from_slice(data);
        v
    }
    fn announce(id: u8, h: u32, q: u16, total: u16) -> std::vec::Vec<u8> {
        let mut v = std::vec![b'r', b'1', b'G', id];
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&q.to_le_bytes());
        v.extend_from_slice(&total.to_le_bytes());
        v
    }
    /// A plain 64 x 64 grey picture (Y=160, flat chroma), compressed at q=24: 11 bytes, one piece.
    const FLAT_GREY: [u8; 11] = [188, 31, 252, 0, 0, 0, 0, 0, 0, 0, 0];
    /// The RGB565 value every dot of that picture decodes to.
    const FLAT_GREY_PIXEL: u16 = 0xA514;

    #[test]
    fn pieces_make_a_picture_that_draws_as_a_circle() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_reply();
        handle(&announce(3, 0x1111_2222, 24, FLAT_GREY.len() as u16));
        assert!(handle(&piece_bytes(3, 0x80, &FLAT_GREY))); // one piece, and it's the last one
        assert!(has(3));
        assert_eq!(io::file_len(NAMES[3]), Some(BYTES as usize), "the decoded 8192-byte image must be persisted across multiple SDK-sized writes");
        assert_eq!(take_reply(), Some(*b"r1vK\x03\x00\x22\x22\x11\x11"));
        let mut px = std::vec![0u16; (SIZE * SIZE) as usize];
        let mut fb = Fb::new(&mut px);
        assert!(draw(&mut fb, 3, 200, 200, 56, i32::MAX, 0));
        assert_eq!(fb.at(200, 200), FLAT_GREY_PIXEL);
        assert!(fb.at(173, 173) == 0 && fb.at(227, 227) == 0 && fb.at(200, 171) == 0, "not a circle");
        assert!(handle(&[b'r', b'1', b'V', 3, 0xFF]) && !has(3));
        // a missing piece spoils it, and the phone is told where to start again (once)
        let _ = take_reply();
        handle(&announce(4, 0, 24, 300));
        handle(&piece(4, 0, 123));
        assert!(!handle(&piece(4, 2, 123)) && !has(4));
        assert_eq!(take_reply(), Some(*b"r1vN\x04\x01\0\0\0\0"));
        assert!(!handle(&piece(4, 3, 123)));
        assert_eq!(take_reply(), None, "one report per gap");
        // the missing piece arrives, and the picture goes on from there
        assert!(!handle(&piece(4, 1, 123)));
        assert!(!handle(&piece(4, 2, 123)));
    }

    #[test]
    fn a_repeated_piece_is_ignored_quietly() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_reply();
        handle(&announce(5, 0, 24, 300));
        handle(&piece(5, 0, 123));
        handle(&piece(5, 1, 123));
        assert!(!handle(&piece(5, 1, 123)));
        assert_eq!(take_reply(), None);
        // a piece of a picture that never started: start again from the first
        assert!(!handle(&piece(6, 9, 123)));
        assert_eq!(take_reply(), Some(*b"r1vN\x06\x00\0\0\0\0"));
    }

    #[test]
    fn a_picture_that_falls_short_of_its_announced_length_is_refused() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_reply();
        // announced as 300 bytes, but the "last" piece only adds up to 123
        handle(&announce(7, 0, 24, 300));
        assert!(!handle(&piece(7, 0 | 0x80, 123)) && !has(7));
        assert_eq!(take_reply(), Some(*b"r1vN\x07\x00\0\0\0\0"));
    }

    #[test]
    fn a_picture_that_fails_to_decode_is_refused() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_reply();
        // right length, but not a real compressed picture: the length check passes, the decode doesn't
        let junk = [7u8; FLAT_GREY.len()];
        handle(&announce(8, 0, 24, junk.len() as u16));
        assert!(!handle(&piece_bytes(8, 0x80, &junk)) && !has(8));
        assert_eq!(take_reply(), Some(*b"r1vN\x08\x00\0\0\0\0"));
    }

    #[test]
    fn the_index_survives_a_restart() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_reply();
        handle(&announce(9, 0xABCD_1234, 24, FLAT_GREY.len() as u16));
        assert!(handle(&piece_bytes(9, 0x80, &FLAT_GREY)));
        assert!(has(9));
        let m = index_msg();
        assert_eq!(&m[..4], b"r1vI");
        assert_eq!(&m[4 + 9 * 4..8 + 9 * 4], &0xABCD_1234u32.to_le_bytes());
        // what the index file would hold, read back by a fresh start
        let mut file = std::vec![0u8; IDX_LEN];
        file[..4].copy_from_slice(b"AVX1");
        file[4..].copy_from_slice(&m[4..]);
        HAVE.store(0, Relaxed);
        for h in HASH.iter() { h.store(0, Relaxed); }
        apply_index(&file);
        validate_stored_pictures();
        assert!(has(9) && !has(8));
        assert_eq!(HASH[9].load(Relaxed), 0xABCD_1234);
        // a file that is not an index is not believed
        apply_index(&[0u8; IDX_LEN]);
        assert!(has(9));
        // a new picture for the slot takes it out of the index until it is complete (split across two pieces here)
        handle(&announce(9, 77, 24, FLAT_GREY.len() as u16));
        handle(&piece_bytes(9, 0, &FLAT_GREY[..5]));
        assert!(!has(9) && HASH[9].load(Relaxed) == 0);
        assert_eq!(&index_msg()[4 + 36..8 + 36], &[0, 0, 0, 0]);
        assert!(handle(&piece_bytes(9, 1 | 0x80, &FLAT_GREY[5..])));
        assert_eq!(HASH[9].load(Relaxed), 77);
        // removing the picture clears its fingerprint too
        assert!(handle(&[b'r', b'1', b'V', 9, 0xFF]));
        assert_eq!(HASH[9].load(Relaxed), 0);
        let _ = take_reply();
    }
    #[test]
    fn an_index_entry_with_a_missing_picture_file_is_discarded() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_reply();
        let mut file = std::vec![0u8; IDX_LEN];
        file[..4].copy_from_slice(b"AVX1");
        file[4 + 15 * 4..8 + 15 * 4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        // A short leftover file must not be mistaken for a valid 64x64 image.
        let _ = io::write(NAMES[15], &[0u8; ROW], false);
        apply_index(&file);
        assert!(has(15));
        validate_stored_pictures();
        assert!(!has(15));
        assert_eq!(HASH[15].load(Relaxed), 0);
    }

}
