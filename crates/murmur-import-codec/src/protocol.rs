//! Local binary protocol: version, bounded chunks, explicit final frame count, then EOF.
//! The receiver must ALSO reap a successful child before using any emitted bytes.
use crate::DecodeError;
use murmur_core::meetings::{MAX_CAPTURE_MS, frame_at};
use std::io::Write;

pub(crate) const MAGIC: &[u8; 8] = b"MPCM1LE\0";
pub(crate) const CHUNK: usize = 8192;

pub(crate) fn chunk(output: &mut impl Write, samples: &[i16]) -> Result<(), DecodeError> {
    for s in samples.chunks(CHUNK) {
        let mut bytes = [0; CHUNK * 2];
        for (dst, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(s) {
            dst.copy_from_slice(&sample.to_le_bytes());
        }
        output
            .write_all(&(s.len() as u32).to_le_bytes())
            .and_then(|()| output.write_all(&bytes[..s.len() * 2]))
            .map_err(|_| DecodeError::Sink)?;
    }
    Ok(())
}

pub(crate) fn read(
    mut exact: impl FnMut(&mut [u8]) -> Result<(), DecodeError>,
    mut sink: impl FnMut(&[i16]) -> Result<(), DecodeError>,
) -> Result<u64, DecodeError> {
    let mut magic = [0; 8];
    exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(DecodeError::Codec);
    }
    let mut total = 0u64;
    let mut bytes = [0u8; CHUNK * 2];
    let mut pcm = [0i16; CHUNK];
    loop {
        let mut len = [0; 4];
        exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len == u32::MAX as usize {
            let mut code = [0; 4];
            exact(&mut code)?;
            return Err(crate::peer::from_wire(u32::from_le_bytes(code)));
        }
        if len == 0 {
            let mut end = [0; 8];
            exact(&mut end)?;
            return if total > 0 && total == u64::from_le_bytes(end) {
                Ok(total)
            } else {
                Err(DecodeError::InvalidLength)
            };
        }
        if len > CHUNK || total + len as u64 > frame_at(MAX_CAPTURE_MS) {
            return Err(DecodeError::Limit);
        }
        exact(&mut bytes[..len * 2])?;
        for (dst, pair) in pcm.iter_mut().zip(bytes[..len * 2].as_chunks::<2>().0) {
            *dst = i16::from_le_bytes([pair[0], pair[1]]);
        }
        sink(&pcm[..len])?;
        total += len as u64;
    }
}
