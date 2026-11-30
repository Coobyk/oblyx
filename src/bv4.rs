use anyhow::{Result, bail};

const BV4_CHUNK: usize = 64 * 1024;
const HASH_BITS: u32 = 12;
const HASH_SIZE: usize = 1 << HASH_BITS;

fn lz4_block(src: &[u8], expected: usize, out: &mut Vec<u8>) -> Result<()> {
    let start = out.len();
    out.reserve(expected);
    let mut pos = 0;
    while pos < src.len() {
        let token = src[pos];
        pos += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop {
                let b = *src
                    .get(pos)
                    .ok_or_else(|| anyhow::anyhow!("lz4: literal eof"))?;
                pos += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        let lit_end = pos + lit;
        if lit_end > src.len() {
            bail!("lz4: literal out of bounds");
        }
        out.extend_from_slice(&src[pos..lit_end]);
        pos = lit_end;
        if pos >= src.len() {
            break;
        }
        if pos + 2 > src.len() {
            bail!("lz4: offset eof");
        }
        let offset = (src[pos] as usize) | ((src[pos + 1] as usize) << 8);
        pos += 2;
        if offset == 0 {
            bail!("lz4: zero offset");
        }
        let mut mlen = (token & 0x0f) as usize;
        if mlen == 15 {
            loop {
                let b = *src
                    .get(pos)
                    .ok_or_else(|| anyhow::anyhow!("lz4: match eof"))?;
                pos += 1;
                mlen += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        mlen += 4;
        let sidx = out
            .len()
            .checked_sub(offset)
            .ok_or_else(|| anyhow::anyhow!("lz4: offset before output"))?;
        if offset >= mlen {
            let base = out.len();
            out.resize(base + mlen, 0);
            out.copy_within(sidx..sidx + mlen, base);
        } else {
            let base = out.len();
            out.resize(base + mlen, 0);
            for i in 0..mlen {
                let b = out[sidx + i];
                out[base + i] = b;
            }
        }
    }
    if out.len() - start != expected {
        bail!("lz4 size mismatch {} != {}", out.len() - start, expected);
    }
    Ok(())
}

fn hash4(src: &[u8], pos: usize) -> usize {
    let v = u32::from_le_bytes(src[pos..pos + 4].try_into().unwrap());
    (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

fn push_len(out: &mut Vec<u8>, mut len: usize) {
    while len >= 255 {
        out.push(255);
        len -= 255;
    }
    out.push(len as u8);
}

fn emit_literals(out: &mut Vec<u8>, literals: &[u8]) {
    let token = (literals.len().min(15) as u8) << 4;
    out.push(token);
    if literals.len() >= 15 {
        push_len(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
}

fn emit_sequence(out: &mut Vec<u8>, literals: &[u8], offset: usize, match_len: usize) {
    let match_token = match_len - 4;
    let token = ((literals.len().min(15) as u8) << 4) | (match_token.min(15) as u8);
    out.push(token);
    if literals.len() >= 15 {
        push_len(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
    out.extend_from_slice(&(offset as u16).to_le_bytes());
    if match_token >= 15 {
        push_len(out, match_token - 15);
    }
}

fn compress_lz4_block(src: &[u8]) -> Vec<u8> {
    let len = src.len();
    let mut out = Vec::with_capacity(len / 2 + 16);
    if len < 13 {
        emit_literals(&mut out, src);
        return out;
    }

    let mut table = vec![u32::MAX; HASH_SIZE];
    let mut anchor = 0;
    let mut pos = 0;
    let max_end = len - 5;
    while pos + 12 <= len {
        let h = hash4(src, pos);
        let candidate = table[h] as usize;
        table[h] = pos as u32;
        if candidate != u32::MAX as usize && candidate < pos {
            let offset = pos - candidate;
            if offset <= u16::MAX as usize && src[candidate..candidate + 4] == src[pos..pos + 4] {
                let mut end = pos + 4;
                while end < max_end && src[end - offset] == src[end] {
                    end += 1;
                }
                let match_len = end - pos;
                if match_len >= 4 {
                    emit_sequence(&mut out, &src[anchor..pos], offset, match_len);
                    if pos + 2 + 4 <= len {
                        table[hash4(src, pos + 2)] = (pos + 2) as u32;
                    }
                    pos = end;
                    anchor = end;
                    continue;
                }
            }
        }
        pos += 1;
    }
    emit_literals(&mut out, &src[anchor..]);
    out
}

pub fn decompress_bv4(blob: &[u8]) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut pos = 0;
    loop {
        if pos + 4 > blob.len() {
            bail!("truncated bv4 stream");
        }
        let magic = &blob[pos..pos + 4];
        if magic == b"bv4$" {
            if pos + 4 != blob.len() {
                bail!("trailing bytes after bv4$");
            }
            return Ok(out);
        }
        match magic {
            b"bv41" => {
                if pos + 12 > blob.len() {
                    bail!("truncated bv41 header");
                }
                let raw_len =
                    u32::from_le_bytes(blob[pos + 4..pos + 8].try_into().unwrap()) as usize;
                let comp_len =
                    u32::from_le_bytes(blob[pos + 8..pos + 12].try_into().unwrap()) as usize;
                let end = pos
                    .checked_add(12)
                    .and_then(|p| p.checked_add(comp_len))
                    .filter(|&e| e <= blob.len())
                    .ok_or_else(|| anyhow::anyhow!("truncated bv41 block"))?;
                lz4_block(&blob[pos + 12..end], raw_len, &mut out)?;
                pos = end;
            }
            b"bv4-" => {
                if pos + 8 > blob.len() {
                    bail!("truncated bv4- header");
                }
                let raw_len =
                    u32::from_le_bytes(blob[pos + 4..pos + 8].try_into().unwrap()) as usize;
                let end = pos
                    .checked_add(8)
                    .and_then(|p| p.checked_add(raw_len))
                    .filter(|&e| e <= blob.len())
                    .ok_or_else(|| anyhow::anyhow!("truncated bv4- block"))?;
                out.extend_from_slice(&blob[pos + 8..end]);
                pos = end;
            }
            _ => bail!("not a bv4 block: {magic:?}"),
        }
    }
}

/// Compress data as Apple `bv41` LZ4 blocks, chunked to at most 64 KiB of
/// uncompressed input per block and terminated by a `bv4$` end marker.
pub fn compress_bv4(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 16);
    for chunk in data.chunks(BV4_CHUNK) {
        let comp = compress_lz4_block(chunk);
        out.extend_from_slice(b"bv41");
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&comp);
    }
    out.extend_from_slice(b"bv4$");
    out
}

/// Compress data as a stored (uncompressed) Apple bv4 block: `bv4-` magic +
/// one u32 LE payload length + raw payload, terminated by a `bv4$` end marker.
pub fn compress_bv4_stored(data: &[u8]) -> Vec<u8> {
    let len = data.len() as u32;
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(b"bv4-");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(b"bv4$");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(data: &[u8]) {
        assert_eq!(decompress_bv4(&compress_bv4(data)).unwrap(), data);
    }

    #[test]
    fn bv41_roundtrips() {
        roundtrip(&[]);
        roundtrip(&[42]);
        roundtrip(b"short input!");
        let tpl_like: Vec<u8> = (0..200).map(|i| (i * 37 % 251) as u8).collect();
        roundtrip(&tpl_like);
        let repetitive = b"abcdefghabcdefghabcdefghabcdefgh".repeat(300);
        roundtrip(&repetitive);
        let mut randomish = Vec::new();
        let mut x = 0x1234_5678u32;
        while randomish.len() < 150_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            randomish.extend_from_slice(&x.to_le_bytes());
        }
        roundtrip(&randomish);
    }

    #[test]
    fn bv41_chunks_large_input() {
        let data = vec![7u8; BV4_CHUNK * 2 + 1];
        let encoded = compress_bv4(&data);
        assert!(encoded.starts_with(b"bv41"));
        assert!(encoded.ends_with(b"bv4$"));
        let mut pos = 0;
        let mut blocks = 0;
        while &encoded[pos..pos + 4] != b"bv4$" {
            assert_eq!(&encoded[pos..pos + 4], b"bv41");
            let comp_len =
                u32::from_le_bytes(encoded[pos + 8..pos + 12].try_into().unwrap()) as usize;
            pos += 12 + comp_len;
            blocks += 1;
        }
        assert_eq!(blocks, 3);
        assert_eq!(decompress_bv4(&encoded).unwrap(), data);
    }

    #[test]
    fn stored_layout_is_apple_single_length_form() {
        let data = b"stored payload";
        let encoded = compress_bv4_stored(data);
        assert_eq!(&encoded[..4], b"bv4-");
        assert_eq!(
            u32::from_le_bytes(encoded[4..8].try_into().unwrap()) as usize,
            data.len()
        );
        assert_eq!(&encoded[8..8 + data.len()], data);
        assert_eq!(&encoded[8 + data.len()..], b"bv4$");
        assert_eq!(decompress_bv4(&encoded).unwrap(), data);
    }

    #[test]
    fn decodes_standard_bv41_block() {
        // Literal-only LZ4 block for b"abc": token 0x30 + three literals.
        let blob = [
            b"bv41".as_slice(),
            &3u32.to_le_bytes(),
            &4u32.to_le_bytes(),
            &[0x30, b'a', b'b', b'c'],
            b"bv4$",
        ]
        .concat();
        assert_eq!(decompress_bv4(&blob).unwrap(), b"abc");
    }

    #[test]
    fn bv41_match_may_reference_previous_block_output() {
        let blob = [
            b"bv4-".as_slice(),
            &4u32.to_le_bytes(),
            b"abcd",
            b"bv41",
            &4u32.to_le_bytes(),
            &3u32.to_le_bytes(),
            &[0x00, 4, 0],
            b"bv4$",
        ]
        .concat();
        assert_eq!(decompress_bv4(&blob).unwrap(), b"abcdabcd");
    }
}
