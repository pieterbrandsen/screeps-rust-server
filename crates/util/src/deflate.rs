//! Zero-dependency CRC32, Adler-32, RFC 1951 DEFLATE/INFLATE,
//! RFC 1950 zlib, and RFC 1952 gzip.

use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// CRC32 (ISO 3309 / IEEE 802.3, polynomial 0xEDB88320)
// ---------------------------------------------------------------------------

fn crc32_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb88320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            t[i as usize] = c;
        }
        t
    })
}

pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

pub fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    let table = crc32_table();
    let mut c = !crc;
    for &b in data {
        c = table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

// ---------------------------------------------------------------------------
// Adler-32 (RFC 1950)
// ---------------------------------------------------------------------------

pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

// ---------------------------------------------------------------------------
// DEFLATE compressor (LZ77 hash-chain + fixed Huffman, stored fallback)
// ---------------------------------------------------------------------------

const LEN_BASES: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASES: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, val: u32, count: u32) {
        self.buf |= (val as u64) << self.bits;
        self.bits += count;
        if self.bits >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.bits -= 32;
        }
    }

    #[inline]
    fn write_huff_msb(&mut self, code: u32, len: u32) {
        // DEFLATE Huffman codes are emitted MSB-first within LSB-first bitstream.
        let rev = code.reverse_bits() >> (32 - len);
        self.write_bits(rev, len);
    }

    fn flush_align(&mut self) {
        while self.bits > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits = self.bits.saturating_sub(8);
        }
    }
}

#[inline]
fn write_fixed_lit(bw: &mut BitWriter, sym: u32) {
    if sym <= 143 {
        bw.write_huff_msb(0x30 + sym, 8);
    } else if sym <= 255 {
        bw.write_huff_msb(0x190 + (sym - 144), 9);
    } else if sym <= 279 {
        bw.write_huff_msb(sym - 256, 7);
    } else {
        bw.write_huff_msb(0xc0 + (sym - 280), 8);
    }
}

/// The code of every match length.
const LEN_CODES: [u8; 259] = {
    let mut codes = [0; 259];
    let mut length = 3;
    while length < codes.len() {
        let mut i = 0;
        while length >= LEN_BASES[i] as usize + (1 << LEN_EXTRA[i]) {
            i += 1;
        }
        codes[length] = i as u8;
        length += 1;
    }
    codes
};

/// The code of a distance: two for every power of two.
#[inline]
fn dist_code(dist: usize) -> usize {
    let d = dist - 1;
    if d < 4 {
        return d;
    }
    let log = d.ilog2() as usize;
    2 * log + (d >> (log - 1) & 1)
}

#[inline]
fn write_len_dist(bw: &mut BitWriter, length: usize, dist: usize) {
    let li = LEN_CODES[length] as usize;
    write_fixed_lit(bw, 257 + li as u32);
    let lextra = LEN_EXTRA[li] as u32;
    if lextra > 0 {
        bw.write_bits((length - LEN_BASES[li] as usize) as u32, lextra);
    }

    let di = dist_code(dist);
    bw.write_huff_msb(di as u32, 5);
    let dextra = DIST_EXTRA[di] as u32;
    if dextra > 0 {
        bw.write_bits((dist - DIST_BASES[di] as usize) as u32, dextra);
    }
}

/// Raw DEFLATE compression (RFC 1951).
pub fn deflate_compress(input: &[u8]) -> Vec<u8> {
    if input.is_empty() {
        // Empty fixed-Huffman final block (BFINAL=1, BTYPE=01, EOB=0000000).
        return vec![0x03, 0x00];
    }

    const HASH_BITS: usize = 15;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    const WINDOW: usize = 32768;

    let mut bw = BitWriter::new(input.len() / 2 + 16);
    bw.write_bits(1, 1); // BFINAL = 1
    bw.write_bits(1, 2); // BTYPE = 01 (fixed Huffman)

    let mut head = vec![u32::MAX; HASH_SIZE];
    let hash3 = |pos: usize| -> usize {
        let v = (input[pos] as u32)
            | ((input[pos + 1] as u32) << 8)
            | ((input[pos + 2] as u32) << 16);
        ((v.wrapping_mul(2654435761)) >> (32 - HASH_BITS)) as usize
    };

    let mut i = 0usize;
    let n = input.len();
    while i < n {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if i + 3 <= n {
            let h = hash3(i);
            let prev = head[h];
            head[h] = i as u32;
            if prev != u32::MAX {
                let p = prev as usize;
                let dist = i - p;
                if dist > 0 && dist <= WINDOW {
                    let max_len = (n - i).min(258);
                    let mut len = 0usize;
                    let word = |at: usize| u64::from_le_bytes(input[at..at + 8].try_into().unwrap());
                    while len + 8 <= max_len {
                        let differs = word(p + len) ^ word(i + len);
                        if differs != 0 {
                            len += differs.trailing_zeros() as usize / 8;
                            break;
                        }
                        len += 8;
                    }
                    while len < max_len && input[p + len] == input[i + len] {
                        len += 1;
                    }
                    if len >= 3 {
                        best_len = len;
                        best_dist = dist;
                    }
                }
            }
        }
        if best_len >= 3 {
            write_len_dist(&mut bw, best_len, best_dist);
            let end = (i + best_len).min(n.saturating_sub(2));
            for j in (i + 1)..end {
                let h = hash3(j);
                head[h] = j as u32;
            }
            i += best_len;
        } else {
            write_fixed_lit(&mut bw, input[i] as u32);
            i += 1;
        }
    }
    write_fixed_lit(&mut bw, 256); // End of block
    bw.flush_align();

    // If compressed output expanded beyond stored-block encoding, emit stored blocks.
    let stored_len = 5 * ((n + 65534) / 65535).max(1) + n;
    if bw.out.len() > stored_len {
        let mut s = Vec::with_capacity(stored_len);
        let mut off = 0;
        while off < n {
            let chunk_len = (n - off).min(65535);
            let is_last = off + chunk_len == n;
            s.push(if is_last { 1 } else { 0 });
            let l = chunk_len as u16;
            s.extend_from_slice(&l.to_le_bytes());
            s.extend_from_slice(&(!l).to_le_bytes());
            s.extend_from_slice(&input[off..off + chunk_len]);
            off += chunk_len;
        }
        return s;
    }
    bw.out
}

/// zlib wrapper (RFC 1950): header + raw deflate + Adler-32.
pub fn zlib_compress(input: &[u8]) -> Vec<u8> {
    let deflated = deflate_compress(input);
    let mut out = Vec::with_capacity(2 + deflated.len() + 4);
    out.push(0x78); // CMF: deflate, 32K window
    out.push(0x9c); // FLG: default compression, check bits valid (0x789c % 31 == 0)
    out.extend_from_slice(&deflated);
    out.extend_from_slice(&adler32(input).to_be_bytes());
    out
}

/// gzip wrapper (RFC 1952): header + raw deflate + CRC32 + ISIZE.
pub fn gzip_compress(input: &[u8]) -> Vec<u8> {
    let deflated = deflate_compress(input);
    let mut out = Vec::with_capacity(10 + deflated.len() + 8);
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff]);
    out.extend_from_slice(&deflated);
    out.extend_from_slice(&crc32(input).to_le_bytes());
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// DEFLATE decompressor (stored + fixed + dynamic Huffman)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeflateError(pub &'static str);

impl std::fmt::Display for DeflateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DeflateError {}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    fn fill(&mut self, n: u32) {
        while self.bits < n && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, DeflateError> {
        if n == 0 {
            return Ok(0);
        }
        self.fill(n);
        if self.bits < n {
            return Err(DeflateError("unexpected EOF in deflate stream"));
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.bits -= n;
        Ok(v)
    }

    fn align_byte(&mut self) {
        let drop = self.bits % 8;
        self.buf >>= drop;
        self.bits -= drop;
    }

    fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>, DeflateError> {
        self.align_byte();
        let mut out = Vec::with_capacity(n);
        while out.len() < n && self.bits >= 8 {
            out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
        let rem = n - out.len();
        if self.pos + rem > self.data.len() {
            return Err(DeflateError("unexpected EOF in stored block"));
        }
        out.extend_from_slice(&self.data[self.pos..self.pos + rem]);
        self.pos += rem;
        Ok(out)
    }
}

struct HuffTable {
    max_bits: u32,
    // Fast lookup table indexed by LSB-first reversed code bits: (sym << 4) | len, 0 = invalid
    counts: [u32; 16],
    symbols: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, DeflateError> {
        let mut counts = [0u32; 16];
        let mut max_bits = 0u32;
        for &l in lengths {
            if l > 15 {
                return Err(DeflateError("huffman code length > 15"));
            }
            if l > 0 {
                counts[l as usize] += 1;
                if (l as u32) > max_bits {
                    max_bits = l as u32;
                }
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..=15 {
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut symbols = vec![0u16; total];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let idx = offsets[l as usize];
                symbols[idx] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Self {
            max_bits,
            counts,
            symbols,
        })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, DeflateError> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for len in 1..=self.max_bits {
            code |= br.read_bits(1)?;
            let count = self.counts[len as usize];
            if code < first + count {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(DeflateError("invalid huffman code"))
    }
}

fn fixed_lit_table() -> HuffTable {
    let mut lens = [0u8; 288];
    for l in &mut lens[0..=143] {
        *l = 8;
    }
    for l in &mut lens[144..=255] {
        *l = 9;
    }
    for l in &mut lens[256..=279] {
        *l = 7;
    }
    for l in &mut lens[280..=287] {
        *l = 8;
    }
    HuffTable::from_lengths(&lens).unwrap()
}

fn fixed_dist_table() -> HuffTable {
    HuffTable::from_lengths(&[5u8; 32]).unwrap()
}

fn inflate_huff(
    br: &mut BitReader<'_>,
    lit_t: &HuffTable,
    dist_t: &HuffTable,
    out: &mut Vec<u8>,
) -> Result<(), DeflateError> {
    loop {
        let sym = lit_t.decode(br)? as usize;
        if sym < 256 {
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else if sym <= 285 {
            let li = sym - 257;
            let len = LEN_BASES[li] as usize + br.read_bits(LEN_EXTRA[li] as u32)? as usize;
            let di = dist_t.decode(br)? as usize;
            if di >= 30 {
                return Err(DeflateError("invalid distance symbol"));
            }
            let dist = DIST_BASES[di] as usize + br.read_bits(DIST_EXTRA[di] as u32)? as usize;
            if dist == 0 || dist > out.len() {
                return Err(DeflateError("invalid back-reference distance"));
            }
            for _ in 0..len {
                let b = out[out.len() - dist];
                out.push(b);
            }
        } else {
            return Err(DeflateError("invalid literal/length symbol"));
        }
    }
}

/// Raw DEFLATE decompression (RFC 1951).
pub fn deflate_decompress(input: &[u8]) -> Result<Vec<u8>, DeflateError> {
    let mut br = BitReader::new(input);
    let mut out = Vec::with_capacity(input.len() * 2);
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let hdr = br.read_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]);
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len != !nlen {
                    return Err(DeflateError("stored block length mismatch"));
                }
                let data = br.read_bytes(len as usize)?;
                out.extend_from_slice(&data);
            }
            1 => {
                let lt = fixed_lit_table();
                let dt = fixed_dist_table();
                inflate_huff(&mut br, &lt, &dt, &mut out)?;
            }
            2 => {
                const CL_ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let hlit = br.read_bits(5)? as usize + 257;
                let hdist = br.read_bits(5)? as usize + 1;
                let hclen = br.read_bits(4)? as usize + 4;
                if hlit > 286 || hdist > 30 {
                    return Err(DeflateError("invalid dynamic huffman header"));
                }
                let mut cl_lens = [0u8; 19];
                for i in 0..hclen {
                    cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                }
                let cl_table = HuffTable::from_lengths(&cl_lens)?;
                let total = hlit + hdist;
                let mut lens = Vec::with_capacity(total);
                while lens.len() < total {
                    let sym = cl_table.decode(&mut br)?;
                    match sym {
                        0..=15 => lens.push(sym as u8),
                        16 => {
                            let prev = *lens
                                .last()
                                .ok_or(DeflateError("repeat with no previous length"))?;
                            let count = br.read_bits(2)? as usize + 3;
                            for _ in 0..count {
                                lens.push(prev);
                            }
                        }
                        17 => {
                            let count = br.read_bits(3)? as usize + 3;
                            lens.resize(lens.len() + count, 0);
                        }
                        18 => {
                            let count = br.read_bits(7)? as usize + 11;
                            lens.resize(lens.len() + count, 0);
                        }
                        _ => return Err(DeflateError("invalid code-length symbol")),
                    }
                }
                if lens.len() != total {
                    return Err(DeflateError("dynamic code lengths overrun"));
                }
                let lt = HuffTable::from_lengths(&lens[..hlit])?;
                let dt = HuffTable::from_lengths(&lens[hlit..])?;
                inflate_huff(&mut br, &lt, &dt, &mut out)?;
            }
            _ => return Err(DeflateError("reserved deflate block type")),
        }
        if bfinal != 0 {
            break;
        }
    }
    Ok(out)
}

pub fn zlib_decompress(input: &[u8]) -> Result<Vec<u8>, DeflateError> {
    if input.len() < 6 {
        return Err(DeflateError("zlib stream too short"));
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0f) != 8 || (((cmf as u16) << 8) | flg as u16) % 31 != 0 {
        return Err(DeflateError("invalid zlib header"));
    }
    let out = deflate_decompress(&input[2..input.len() - 4])?;
    let expected = u32::from_be_bytes(input[input.len() - 4..].try_into().unwrap());
    if adler32(&out) != expected {
        return Err(DeflateError("zlib adler32 mismatch"));
    }
    Ok(out)
}

pub fn gzip_decompress(input: &[u8]) -> Result<Vec<u8>, DeflateError> {
    if input.len() < 18 || input[0] != 0x1f || input[1] != 0x8b || input[2] != 0x08 {
        return Err(DeflateError("invalid gzip header"));
    }
    let flg = input[3];
    let mut off = 10;
    if flg & 0x04 != 0 {
        if off + 2 > input.len() {
            return Err(DeflateError("truncated gzip FEXTRA"));
        }
        let xlen = u16::from_le_bytes([input[off], input[off + 1]]) as usize;
        off += 2 + xlen;
    }
    if flg & 0x08 != 0 {
        while off < input.len() && input[off] != 0 {
            off += 1;
        }
        off += 1;
    }
    if flg & 0x10 != 0 {
        while off < input.len() && input[off] != 0 {
            off += 1;
        }
        off += 1;
    }
    if flg & 0x02 != 0 {
        off += 2;
    }
    if off + 8 > input.len() {
        return Err(DeflateError("truncated gzip stream"));
    }
    let out = deflate_decompress(&input[off..input.len() - 8])?;
    let expected_crc = u32::from_le_bytes(input[input.len() - 8..input.len() - 4].try_into().unwrap());
    let expected_size = u32::from_le_bytes(input[input.len() - 4..].try_into().unwrap());
    if crc32(&out) != expected_crc {
        return Err(DeflateError("gzip crc32 mismatch"));
    }
    if out.len() as u32 != expected_size {
        return Err(DeflateError("gzip size mismatch"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_and_adler32_vectors() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e60398);
    }

    #[test]
    fn roundtrip_deflate_zlib_gzip() {
        let samples: [&[u8]; 4] = [
            b"",
            b"hello",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog!",
        ];
        for s in samples {
            assert_eq!(deflate_decompress(&deflate_compress(s)).unwrap(), s);
            assert_eq!(zlib_decompress(&zlib_compress(s)).unwrap(), s);
            assert_eq!(gzip_decompress(&gzip_compress(s)).unwrap(), s);
        }
    }
}
