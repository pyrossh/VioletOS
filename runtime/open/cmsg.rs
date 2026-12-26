//! Linux `struct cmsghdr` codec for `SOL_SOCKET` / `SCM_RIGHTS` FD passing.
//!
//! A header is 16 bytes (`cmsg_len`, level, type) and messages are 8-byte
//! aligned. Pure: unit-tested on the host.
use alloc::vec::Vec;

pub const SOL_SOCKET: u32 = 1;
pub const SCM_RIGHTS: u32 = 1;
pub const SCM_MAX_FD: usize = 253;

pub const EINVAL: i32 = -22;
pub const EOPNOTSUPP: i32 = -95;

/// struct cmsghdr: cmsg_len (8), cmsg_level (4), cmsg_type (4).
const HEADER: usize = 16;

/// Parse all `SCM_RIGHTS` file descriptors from a `msg_control` byte buffer.
pub fn decode_rights(control: &[u8]) -> Result<Vec<i32>, i32> {
    let mut fds = Vec::new();
    let mut pos = 0usize;
    while pos + HEADER <= control.len() {
        let cmsg_len = u64::from_le_bytes(control[pos..pos + 8].try_into().unwrap()) as usize;
        let level = u32::from_le_bytes(control[pos + 8..pos + 12].try_into().unwrap());
        let kind = u32::from_le_bytes(control[pos + 12..pos + 16].try_into().unwrap());
        if cmsg_len < HEADER || cmsg_len > control.len() - pos {
            return Err(EINVAL);
        }
        if level != SOL_SOCKET || kind != SCM_RIGHTS {
            return Err(EOPNOTSUPP);
        }
        let payload = &control[pos + HEADER..pos + cmsg_len];
        if payload.len() % 4 != 0 || fds.len() + payload.len() / 4 > SCM_MAX_FD {
            return Err(EINVAL);
        }
        for raw in payload.chunks_exact(4) {
            fds.push(i32::from_le_bytes(raw.try_into().unwrap()));
        }
        pos += cmsg_len.next_multiple_of(8);
    }
    Ok(fds)
}

/// Maximum number of FDs that fit into a `msg_control` buffer of `capacity` bytes.
pub fn max_fds(capacity: usize) -> usize {
    capacity.saturating_sub(HEADER) / 4
}

/// Encode `fds` as a single `SOL_SOCKET` / `SCM_RIGHTS` control message.
/// Returns the encoded bytes (empty if `fds` is empty).
pub fn encode_rights(fds: &[i32]) -> Vec<u8> {
    if fds.is_empty() {
        return Vec::new();
    }
    let cmsg_len = HEADER + fds.len() * 4;
    let mut out = alloc::vec![0u8; cmsg_len.next_multiple_of(8)];
    out[..8].copy_from_slice(&(cmsg_len as u64).to_le_bytes());
    out[8..12].copy_from_slice(&SOL_SOCKET.to_le_bytes());
    out[12..16].copy_from_slice(&SCM_RIGHTS.to_le_bytes());
    for (k, &fd) in fds.iter().enumerate() {
        let at = HEADER + k * 4;
        out[at..at + 4].copy_from_slice(&fd.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_round_trip() {
        let encoded = encode_rights(&[3, 7, 11]);
        // One header, three descriptors, padded: as CMSG_LEN and CMSG_SPACE say.
        assert_eq!((encoded.len(), encoded[0]), (32, 28));
        assert_eq!(decode_rights(&encoded), Ok(alloc::vec![3, 7, 11]));
        assert_eq!(max_fds(encoded.len()), 4);
    }

    #[test]
    fn rejects_bad_level_and_truncated_header() {
        let mut buf = encode_rights(&[5]);
        buf[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(decode_rights(&buf), Err(EOPNOTSUPP));
        let mut short = encode_rights(&[5]);
        short[..8].copy_from_slice(&8u64.to_le_bytes());
        assert_eq!(decode_rights(&short), Err(EINVAL));
        // Longer than the buffer, by a little and by more than it can hold.
        for len in [32u64, u64::MAX, u64::MAX - 7] {
            short[..8].copy_from_slice(&len.to_le_bytes());
            assert_eq!(decode_rights(&short), Err(EINVAL));
        }
    }

    #[test]
    fn unpadded_exact_capacity_still_decodes() {
        for cap in 0..=64usize {
            let fds: Vec<i32> = (0..max_fds(cap) as i32).collect();
            let encoded = encode_rights(&fds);
            let len = encoded.len().min(cap);
            assert_eq!(decode_rights(&encoded[..len]), Ok(fds));
        }
    }
}
