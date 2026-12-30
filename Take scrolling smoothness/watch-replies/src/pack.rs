//! Persistent font and language resources stored on the watch instead of in the 128 KB application image.
//! Pack 6 is the core Latin typeface used by every screen; packs 1–5 contain optional language glyphs and words.
//! Android installs the core font plus the currently selected keyboard packs and removes unselected packs.
//!
//! WRP1 (Hindi and core font): 7-byte header, 9-byte glyph records, then 2-bit bitmap data.
//! WRP2 (Italian, Arabic, German and Russian): 11-byte header, glyph records, bitmap data, then optional word data.
//! Each glyph record stores code point, advance, x/y, width/height and bitmap offset.
//!
//! Phone protocol `r1P`: 0 begin, 1 acknowledged piece, 2 finish/verify, 3 delete, 4 query, 6 progress total.
//! The watch advertises only validated packs using `r1q n (id version)*`; transfer progress counts bytes written.

use crate::font::Glyph;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed};

pub const HINDI: u8 = 1;
pub const ITALIAN: u8 = 2;
pub const ARABIC: u8 = 3;
pub const GERMAN: u8 = 4;
pub const RUSSIAN: u8 = 5;
pub const CORE_FONT: u8 = 6;
/// The keyboard language numbers: 0 English, 1 Arabic, 2 Hindi, 3 none, 4 Italian, 5 German, 6 Russian.
pub const ITALIAN_LANG: u8 = 4;
pub const GERMAN_LANG: u8 = 5;
pub const RUSSIAN_LANG: u8 = 6;
/// The largest bitmap of one glyph (bytes).
pub const GLYPH_MAX: usize = 224;
const REC: usize = 9;

// Hindi and the core typeface are `WRP1` (7-byte header); the other language packs are `WRP2` (11-byte header,
// followed by bitmap and word lengths). One glyph index is kept in RAM at a time; bitmaps and words remain in files.
const POOL_N: usize = 142;
static mut POOL: [u8; POOL_N * REC] = [0; POOL_N * REC];
static POOL_ID: AtomicU8 = AtomicU8::new(0);
// The Italian words stay in the file (read in small blocks when a suggestion is looked for): where they start and how long they are.
static WOFF: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];
static WLEN: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];
static mut SUG: [[u8; 24]; 3] = [[0; 24]; 3];
// the last look-up (the screen asks for the same suggestions several times for one key press, and file reads are slow)
static mut ASKED: [u8; 24] = [0; 24];
static mut SLEN: [u8; 3] = [0; 3];
static ASKED_LEN: AtomicU8 = AtomicU8::new(255);
static ASKED_KIND: AtomicU8 = AtomicU8::new(0);
static FOUND: AtomicU8 = AtomicU8::new(0);
static COUNT: [AtomicU8; 6] = [const { AtomicU8::new(0) }; 6];
/// The version of each pack on the watch; 0 = none.
static VERSION: [AtomicU8; 6] = [const { AtomicU8::new(0) }; 6];
/// The keyboard language in use (words from the Italian pack are only suggested on the Italian keyboard).
static LANG: AtomicU8 = AtomicU8::new(0);

pub fn set_lang(l: u8) {
    if LANG.swap(l, Relaxed) != l { ASKED_LEN.store(255, Relaxed); }
}

/// A keyboard with its own words (Italian, German, Russian) is on: no English suggestions then.
pub fn own_words() -> bool { LANG.load(Relaxed) >= ITALIAN_LANG }

fn name(id: u8) -> &'static str {
    match id {
        HINDI => "pk1",
        ITALIAN => "pk2",
        ARABIC => "pk3",
        GERMAN => "pk4",
        RUSSIAN => "pk5",
        CORE_FONT => "pk6",
        _ => "pk0",
    }
}

fn header(id: u8) -> usize { if id == HINDI || id == CORE_FONT { 7 } else { 11 } }
fn valid(id: u8) -> bool { (HINDI..=CORE_FONT).contains(&id) }
fn slot(id: u8) -> usize { (id as usize).wrapping_sub(1).min(5) }

fn clear(id: u8) {
    forget();
    if POOL_ID.load(Relaxed) == id { POOL_ID.store(0, Relaxed); }
    ASKED_LEN.store(255, Relaxed);
    COUNT[slot(id)].store(0, Relaxed);
    VERSION[slot(id)].store(0, Relaxed);
    WLEN[slot(id)].store(0, Relaxed);
}

/// Is this language's pack on the watch? English is supplied by the core font; other languages use persistent packs.
pub fn has(lang: u8) -> bool {
    match lang {
        1 => version(ARABIC) > 0,
        2 => version(HINDI) > 0,
        ITALIAN_LANG => version(ITALIAN) > 0,
        GERMAN_LANG => version(GERMAN) > 0,
        RUSSIAN_LANG => version(RUSSIAN) > 0,
        _ => true,
    }
}

/// The app is interactive only after the core typeface and both configured keyboards are verified on the watch.
pub fn ready_for(a: u8, b: u8) -> bool {
    version(CORE_FONT) > 0 && has(a) && (b == 3 || has(b))
}

static DOWNLOAD_TOTAL: AtomicUsize = AtomicUsize::new(0);
static DOWNLOAD_WRITTEN: AtomicUsize = AtomicUsize::new(0);

/// Percentage of the current resource transfer actually written to watch storage.
pub fn progress() -> u8 {
    if ready_for(crate::proto::KB1.load(Relaxed), crate::proto::KB2.load(Relaxed)) { return 100; }
    let total = DOWNLOAD_TOTAL.load(Relaxed);
    if total == 0 { return 0; }
    ((DOWNLOAD_WRITTEN.load(Relaxed).min(total) * 100 / total).min(99)) as u8
}

pub fn version(id: u8) -> u8 {
    if valid(id) { VERSION[slot(id)].load(Relaxed) } else { 0 }
}

/// The two keyboards the phone chose, with a language whose pack is missing taken out (first -> English, second -> none).
pub fn usable_kb(a: u8, b: u8) -> (u8, u8) {
    let a = if has(a) { a } else { 0 };
    let b = if b == 3 || b > RUSSIAN_LANG || !has(b) || b == a { 3 } else { b };
    (a, b)
}

#[cfg(not(test))]
mod io {
    use cmf_wp2_app::Api;
    use core::sync::atomic::{AtomicPtr, Ordering::Relaxed};
    static API: AtomicPtr<Api> = AtomicPtr::new(core::ptr::null_mut());
    pub fn init(api: &'static Api) {
        API.store(api as *const Api as *mut Api, Relaxed);
    }
    fn api() -> Option<&'static Api> {
        // SAFETY: set once from `main` with a `&'static Api`.
        unsafe { API.load(Relaxed).as_ref() }
    }
    pub fn read(id: u8, skip: usize, buf: &mut [u8]) -> bool {
        api().is_some_and(|a| a.file_read(super::name(id), skip, buf) == buf.len() as i32)
    }
    pub fn write(id: u8, data: &[u8], append: bool) -> bool {
        api().is_some_and(|a| a.file_write(super::name(id), data, append) >= 0)
    }
    pub fn delete(id: u8) {
        if let Some(a) = api() { let _ = a.file_delete(super::name(id)); }
    }
}

/// On the computer the tests read the pack from the project, as if it had been uploaded.
#[cfg(test)]
mod io {
    static HINDI: &[u8] = include_bytes!("../fonts/hindi.pack");
    static ITALIAN: &[u8] = include_bytes!("../fonts/italian.pack");
    static ARABIC: &[u8] = include_bytes!("../fonts/arabic.pack");
    static GERMAN: &[u8] = include_bytes!("../fonts/german.pack");
    static RUSSIAN: &[u8] = include_bytes!("../fonts/russian.pack");
    static CORE: &[u8] = include_bytes!("../fonts/core.pack");
    pub fn read(id: u8, skip: usize, buf: &mut [u8]) -> bool {
        match (match id { 2 => ITALIAN, 3 => ARABIC, 4 => GERMAN, 5 => RUSSIAN, 6 => CORE, _ => HINDI }).get(skip..skip + buf.len()) {
            Some(s) => { buf.copy_from_slice(s); true }
            None => false,
        }
    }
    pub fn write(_id: u8, _data: &[u8], _append: bool) -> bool { true }
    pub fn delete(_id: u8) {}
}

#[cfg(not(test))]
pub use io::init;
#[cfg(test)]
pub fn init(_: &'static cmf_wp2_app::Api) {}
#[cfg(test)]
pub fn handle(_: &cmf_wp2_app::Api, _: &[u8]) {}

/// Reads and validates a pack before advertising its version to the phone. A short/corrupt file is never reported as ready.
pub fn load(id: u8) {
    if !valid(id) { return; }
    clear(id);
    let hl = header(id);
    let mut h = [0u8; 11];
    let is_v1 = id == HINDI || id == CORE_FONT;
    if !io::read(id, 0, &mut h[..hl]) || &h[..3] != b"WRP" || h[3] != if is_v1 { b'1' } else { b'2' } || h[5] != id || h[4] == 0 {
        return;
    }
    let n = h[6] as usize;
    if n == 0 || n > POOL_N { return; }

    let (bits_len, words_len) = if is_v1 {
        (None, 0usize)
    } else {
        (Some(u16::from_le_bytes([h[7], h[8]]) as usize), u16::from_le_bytes([h[9], h[10]]) as usize)
    };
    let records_at = hl;
    let data_at = hl + n * REC;
    let mut max_bitmap_end = 0usize;
    let mut previous = None;
    // One pack index is at most POOL_N * REC = 1,278 bytes, below the SDK's
    // 2,022-byte file operation limit. Read it once instead of issuing one flash
    // operation for each of up to 142 glyphs during every app launch.
    POOL_ID.store(0, Relaxed);
    let pool = unsafe { &mut *core::ptr::addr_of_mut!(POOL) };
    if !io::read(id, records_at, &mut pool[..n * REC]) { return; }
    for i in 0..n {
        let record = &pool[i * REC..(i + 1) * REC];
        let cp = u16::from_le_bytes([record[0], record[1]]);
        if previous.is_some_and(|p| cp <= p) { return; }
        previous = Some(cp);
        let (w, h) = (record[5] as usize, record[6] as usize);
        let len = (w * h + 3) / 4;
        let off = u16::from_le_bytes([record[7], record[8]]) as usize;
        if len > GLYPH_MAX || off + len > u16::MAX as usize { return; }
        max_bitmap_end = max_bitmap_end.max(off + len);
    }
    if bits_len.is_some_and(|n| max_bitmap_end > n) { return; }
    let file_end = data_at + bits_len.unwrap_or(max_bitmap_end) + words_len;
    if file_end == 0 { return; }
    let mut last = [0u8; 1];
    if !io::read(id, file_end - 1, &mut last) { return; }

    if let Some(bits) = bits_len {
        WOFF[slot(id)].store(data_at + bits, Relaxed);
        WLEN[slot(id)].store(words_len, Relaxed);
    }
    COUNT[slot(id)].store(n as u8, Relaxed);
    VERSION[slot(id)].store(h[4], Relaxed);
    POOL_ID.store(id, Relaxed); // keep the just-validated index hot for the first screen draw
}

/// Loads the headers of every pack that is on the watch.
pub fn load_all() {
    for id in HINDI..=CORE_FONT { load(id); }
}

#[cfg(test)]
fn ensure() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(load_all);
}

fn glyph(id: u8, c: char) -> Option<Glyph> {
    #[cfg(test)]
    ensure();
    // the tests run in several threads that share the one glyph index: they take turns
    #[cfg(test)]
    let _turn = { static T: std::sync::Mutex<()> = std::sync::Mutex::new(()); T.lock().unwrap_or_else(|e| e.into_inner()) };
    let n = COUNT[slot(id)].load(Relaxed) as usize;
    if n == 0 { return None; }
    // SAFETY: one thread; the pool is only written here.
    let pool = unsafe { &mut *core::ptr::addr_of_mut!(POOL) };
    if POOL_ID.load(Relaxed) != id {
        POOL_ID.store(0, Relaxed);
        if !io::read(id, header(id), &mut pool[..n * REC]) { return None; }
        POOL_ID.store(id, Relaxed);
    }
    let rec = |i: usize| &pool[i * REC..i * REC + REC];
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let r = rec(mid);
        let rc = u16::from_le_bytes([r[0], r[1]]);
        if rc == c as u16 {
            return Some(Glyph { c, adv: r[2], x: r[3] as i8, y: r[4] as i8, w: r[5], h: r[6], off: u16::from_le_bytes([r[7], r[8]]) });
        }
        if rc < c as u16 { lo = mid + 1 } else { hi = mid }
    }
    None
}

/// The glyph of a character that is not in the app (Devanagari, accented Latin, Cyrillic) and the pack it is in, if that pack is on the watch.
pub fn glyph_for(c: char) -> Option<(Glyph, u8)> {
    // The records of the letters drawn lately are kept too. The index of letters holds one pack at a time, and a screen that shows
    // letters of two packs (the Arabic keys and a Russian label, say) read the whole index again and again on every redraw.
    #[cfg(test)]
    let _turn = { static T: std::sync::Mutex<()> = std::sync::Mutex::new(()); T.lock().unwrap_or_else(|e| e.into_inner()) };
    // SAFETY: one thread (the app's loop) uses the memory.
    let kept = unsafe { &mut *core::ptr::addr_of_mut!(KEPT) };
    if let Some(i) = (0..kept.n).find(|&i| kept.v[i].1 == c) { return Some((kept.v[i].0, kept.v[i].2)); }
    let found = glyph_for_pack(c);
    if let Some((g, id)) = found {
        if kept.n == KEPT_N { kept.n = 0; }
        kept.v[kept.n] = (g, c, id);
        kept.n += 1;
    }
    found
}

const KEPT_N: usize = 12;
struct Kept { n: usize, v: [(Glyph, char, u8); KEPT_N] }
static mut KEPT: Kept = Kept { n: 0, v: [(Glyph { c: '\0', adv: 0, x: 0, y: 0, w: 0, h: 0, off: 0 }, '\0', 0); KEPT_N] };

fn glyph_for_pack(c: char) -> Option<(Glyph, u8)> {
    let (a, b) = match c as u32 {
        0x0900..=0x097F => (HINDI, 0),
        0x00C0..=0x00FF if LANG.load(Relaxed) == GERMAN_LANG => (GERMAN, ITALIAN),
        0x00C0..=0x00FF => (ITALIAN, GERMAN),
        0x0400..=0x04FF => (RUSSIAN, 0),
        0x0600..=0x06FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => (ARABIC, 0),
        _ => return None,
    };
    glyph(a, c).map(|g| (g, a)).or_else(|| if b != 0 { glyph(b, c).map(|g| (g, b)) } else { None })
}

// The bitmaps of the letters drawn lately are kept in memory: reading each one from the file on every redraw made Arabic
// typing slow and starved the microphone while dictating. When it is full it starts over.
const KEEP_BYTES: usize = 2048;
const KEEP_N: usize = 96;
struct Keep { n: usize, used: usize, at: [(u8, u16, u16); KEEP_N], data: [u8; KEEP_BYTES] }
static mut KEEP: Keep = Keep { n: 0, used: 0, at: [(0, 0, 0); KEEP_N], data: [0; KEEP_BYTES] };

fn forget() {
    // SAFETY: one thread (the app's loop) uses the memory.
    unsafe { (*core::ptr::addr_of_mut!(KEPT)).n = 0; }
    unsafe { (*core::ptr::addr_of_mut!(KEEP)).n = 0; (*core::ptr::addr_of_mut!(KEEP)).used = 0; }
}

/// Reads one glyph's bitmap (from the file, or from the memory when it was read lately) into `buf`.
pub fn bits(id: u8, g: &Glyph, buf: &mut [u8; GLYPH_MAX]) -> bool {
    #[cfg(test)]
    ensure();
    let len = (g.w as usize * g.h as usize + 3) / 4;
    if len > GLYPH_MAX { return false; }
    #[cfg(test)]
    let _turn = { static T: std::sync::Mutex<()> = std::sync::Mutex::new(()); T.lock().unwrap_or_else(|e| e.into_inner()) };
    // SAFETY: as in `forget`.
    let k = unsafe { &mut *core::ptr::addr_of_mut!(KEEP) };
    if let Some(i) = (0..k.n).find(|&i| k.at[i].0 == id && k.at[i].1 == g.off) {
        let o = k.at[i].2 as usize;
        buf[..len].copy_from_slice(&k.data[o..o + len]);
        return true;
    }
    let base = header(id) + COUNT[slot(id)].load(Relaxed) as usize * REC;
    if !io::read(id, base + g.off as usize, &mut buf[..len]) { return false; }
    if k.n == KEEP_N || k.used + len > KEEP_BYTES { k.n = 0; k.used = 0; }
    k.data[k.used..k.used + len].copy_from_slice(&buf[..len]);
    k.at[k.n] = (id, g.off, k.used as u16);
    k.n += 1;
    k.used += len;
    true
}

/// Words from a pack's list, read from the file in blocks. `next` false: up to 3 words that continue `key`; true: the words
/// that follow the word `key`. The list is the words, a 0 byte, then lines `word=next,next,next`.
fn lookup(id: u8, next: bool, key: &[u8], out: &mut [&'static str; 3]) -> usize {
    // The tests run in several threads that share the one look-up buffer: they take turns and keep their own copy of the answer.
    #[cfg(test)]
    {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let n = lookup_now(id, next, key, out);
        for w in out[..n].iter_mut() { *w = Box::leak(w.to_string().into_boxed_str()); }
        return n;
    }
    #[cfg(not(test))]
    lookup_now(id, next, key, out)
}

fn lookup_now(id: u8, next: bool, key: &[u8], out: &mut [&'static str; 3]) -> usize {
    #[cfg(test)]
    ensure();
    let (off, len) = (WOFF[slot(id)].load(Relaxed), WLEN[slot(id)].load(Relaxed));
    if len == 0 { return 0; }
    // SAFETY: one thread; the suggestions of the last look-up are only used until the next one.
    let sug = unsafe { &mut *core::ptr::addr_of_mut!(SUG) };
    let (asked, slen) = unsafe { (&mut *core::ptr::addr_of_mut!(ASKED), &mut *core::ptr::addr_of_mut!(SLEN)) };
    // the words are lowercase: so is the key (Cyrillic too)
    let (mut lower, mut ll) = ([0u8; 48], 0);
    let Ok(text) = core::str::from_utf8(key) else { return 0; };
    for c in text.chars().flat_map(char::to_lowercase) {
        if ll + c.len_utf8() > lower.len() { return 0; }
        ll += c.encode_utf8(&mut lower[ll..]).len();
    }
    let lkey = &lower[..ll];
    let (al, kind) = (ASKED_LEN.load(Relaxed) as usize, id * 2 + next as u8);
    if key.len() <= asked.len() && ASKED_KIND.load(Relaxed) == kind {
        if al == key.len() && asked[..al] == *key {
            let n = FOUND.load(Relaxed) as usize;
            for i in 0..n { out[i] = core::str::from_utf8(&sug[i][..slen[i] as usize]).unwrap_or(""); }
            return n;
        }
        // nothing began with the shorter word, so nothing begins with a longer one
        if !next && al < key.len() && FOUND.load(Relaxed) == 0 && asked[..al] == key[..al] { return 0; }
    }
    let (mut n, mut pos, mut wl, mut sec, mut chunk, mut word) = (0usize, 0, 0, false, [0u8; 704], [0u8; 48]);
    'scan: while pos < len {
        let k = (len - pos).min(chunk.len());
        if !io::read(id, off + pos, &mut chunk[..k]) { break; }
        pos += k;
        for i in 0..=k {
            // a line ends at a new line, at the 0 byte (which starts the next-word lines) and at the end of the list
            let b = if i < k { chunk[i] } else if pos == len { b'\n' } else { break };
            if b != b'\n' && b != 0 {
                if wl < word.len() { word[wl] = b; }
                wl += 1;
                continue;
            }
            let line = &word[..wl.min(word.len())];
            if !next && !sec && wl > ll && wl <= 24 && line.starts_with(lkey) {
                sug[n][..wl].copy_from_slice(line);
                slen[n] = wl as u8;
                n += 1;
            } else if next && sec && wl > ll + 1 && wl <= word.len() && line.starts_with(lkey) && line[ll] == b'=' {
                for item in line[ll + 1..].split(|&c| c == b',').take(3) {
                    if item.len() > 24 { break; }
                    sug[n][..item.len()].copy_from_slice(item);
                    slen[n] = item.len() as u8;
                    n += 1;
                }
                break 'scan;
            }
            if n == 3 { break 'scan; }
            wl = 0;
            sec |= b == 0;
        }
    }
    for i in 0..n { out[i] = core::str::from_utf8(&sug[i][..slen[i] as usize]).unwrap_or(""); }
    if key.len() <= asked.len() {
        asked[..key.len()].copy_from_slice(key);
        ASKED_LEN.store(key.len() as u8, Relaxed);
        ASKED_KIND.store(kind, Relaxed);
        FOUND.store(n as u8, Relaxed);
    }
    n
}

/// Up to 3 words from the Arabic pack (for an Arabic fragment) or from the pack of the Italian, German or Russian keyboard that continue `frag`.
pub fn suggest(arabic: bool, frag: &[u8], out: &mut [&'static str; 3]) -> usize {
    let id = if arabic { ARABIC } else { match LANG.load(Relaxed) { ITALIAN_LANG => ITALIAN, GERMAN_LANG => GERMAN, RUSSIAN_LANG => RUSSIAN, _ => return 0 } };
    lookup(id, false, frag, out)
}

/// The Arabic words that usually follow `prev` (from the Arabic pack).
pub fn next(prev: &[u8], out: &mut [&'static str; 3]) -> usize {
    lookup(ARABIC, true, prev, out)
}

#[cfg(not(test))]
mod link {
    use super::*;
    use cmf_wp2_app::Api;
    static WRITING: AtomicU8 = AtomicU8::new(0);
    static POS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    static EXPECT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0); // the number of the next piece

    pub fn send_list(api: &Api) {
        let mut m = [b'r', b'1', b'q', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for id in HINDI..=CORE_FONT {
            if version(id) > 0 {
                let i = 4 + 2 * m[3] as usize;
                (m[i], m[i + 1]) = (id, version(id));
                m[3] += 1;
            }
        }
        let _ = api.send(&m[..4 + 2 * m[3] as usize]);
    }

    /// An `r1P` message from the phone.
    pub fn handle(api: &Api, msg: &[u8]) {
        if msg.len() < 4 { return; }
        let id = msg.get(4).copied().unwrap_or(0);
        match msg[3] {
            0 if valid(id) => {
                WRITING.store(id, Relaxed);
                POS.store(0, Relaxed);
                EXPECT.store(0, Relaxed);
                // the old pack stops being used while the new file arrives
                clear(id);
            }
            // a piece: id, its number (2 bytes), the bytes. One that came twice is skipped; one that is missing spoils the file.
            1 if valid(id) && WRITING.load(Relaxed) == id && msg.len() > 7 => {
                let (pos, seq, want) = (POS.load(Relaxed), u16::from_le_bytes([msg[5], msg[6]]) as u32, EXPECT.load(Relaxed));
                if seq < want {
                    // seen already
                } else if seq == want && io::write(id, &msg[7..], pos > 0) {
                    POS.store(pos + (msg.len() - 7) as u32, Relaxed);
                    DOWNLOAD_WRITTEN.fetch_add(msg.len() - 7, Relaxed);
                    EXPECT.store(want + 1, Relaxed);
                } else {
                    WRITING.store(0, Relaxed);
                    io::delete(id);
                }
            }
            // the end: id, the length of the whole file (4 bytes). A file that is not all there is thrown away, and the phone sends it again.
            2 if valid(id) => {
                let total = if msg.len() >= 9 { u32::from_le_bytes([msg[5], msg[6], msg[7], msg[8]]) } else { u32::MAX };
                if WRITING.swap(0, Relaxed) == id && POS.load(Relaxed) == total {
                    load(id);
                } else {
                    io::delete(id);
                    clear(id);
                }
                send_list(api);
            }
            3 if valid(id) => {
                io::delete(id);
                clear(id);
                send_list(api);
            }
            4 => send_list(api),
            // `r1P 6 <u32 total>` begins a verified resource-download progress session.
            6 if msg.len() >= 8 => {
                let total = u32::from_le_bytes([msg[4], msg[5], msg[6], msg[7]]) as usize;
                DOWNLOAD_TOTAL.store(total, Relaxed);
                DOWNLOAD_WRITTEN.store(0, Relaxed);
            }
            _ => {}
        }
    }
}
#[cfg(not(test))]
pub use link::{handle, send_list};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packs_give_glyphs_bitmaps_and_words() {
        let mut buf = [0u8; GLYPH_MAX];
        let (g, id) = glyph_for('क').expect("a glyph");
        assert!(id == HINDI && g.adv > 0 && g.w > 0 && g.h > 0 && bits(id, &g, &mut buf));
        assert!(buf[..(g.w as usize * g.h as usize + 3) / 4].iter().any(|&b| b != 0), "an empty bitmap");
        // marks have no advance
        assert_eq!(glyph_for('\u{0902}').unwrap().0.adv, 0);
        assert!(glyph_for('a').is_none() && has(2) && version(HINDI) == 1);
        // the one index in RAM is swapped when another pack's glyph is wanted
        let (g, id) = glyph_for('è').expect("an Italian glyph");
        assert!(id == ITALIAN && bits(id, &g, &mut buf) && g.adv > 0);
        let (_, id) = glyph_for('Щ').expect("a Cyrillic glyph");
        assert_eq!(id, RUSSIAN);
        let (g, id) = glyph_for('ß').expect("a German glyph");
        assert!(id == GERMAN && bits(id, &g, &mut buf));
        assert!(glyph_for('ख').is_some());
        for c in "абвгдеёжзийклмнопрстуфхцчшщъыьэюяАБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ".chars() {
            let (g, id) = glyph_for(c).unwrap_or_else(|| panic!("{c}"));
            assert!(bits(id, &g, &mut buf), "{c}");
        }
        let mut o = [""; 3];
        assert_eq!(lookup(ITALIAN, false, b"Perch", &mut o), 1);
        assert_eq!(o[0], "perché");
        assert!(lookup(RUSSIAN, false, "Пр".as_bytes(), &mut o) >= 1 && o[0].starts_with("пр"));
        assert!(lookup(GERMAN, false, "Fü".as_bytes(), &mut o) >= 1 && o[0].starts_with("fü"));
        assert_eq!(lookup(ARABIC, true, "ازيك".as_bytes(), &mut o), 2);
        assert_eq!(o[0], "عامل");
        assert_eq!((usable_kb(4, 2), usable_kb(2, 0), usable_kb(5, 6)), ((4, 2), (2, 0), (5, 6)));
        assert!(version(CORE_FONT) == 1, "the external core font must be installed for tests");
        let latin = crate::fonts::B.glyphs.iter().find(|g| g.c == 'A').expect("the core typeface must supply Latin glyph metrics");
        assert!(bits(CORE_FONT, latin, &mut buf), "the core font bitmap must be readable from its pack");
        assert!(buf[..(latin.w as usize * latin.h as usize + 3) / 4].iter().any(|&b| b != 0));
        assert!(ready_for(0, 1), "English and Arabic resources should be present in the test package");
    }
}
