// SnowRC patch to dtls 0.13.0; see vendor/dtls/SNOWRC-PATCH.md.
use crate::{content::*, error::*, record_layer::record_layer_header::*};
use aes_gcm::{
    aead::{generic_array::GenericArray, AeadInPlace},
    Aes128Gcm, KeyInit,
};
use std::io::Cursor;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
const TAG: usize = 16;
const EXPLICIT: usize = 8;
#[derive(Clone)]
pub struct CryptoGcm {
    local_gcm: Aes128Gcm,
    remote_gcm: Aes128Gcm,
    local_write_iv: [u8; 4],
    remote_write_iv: [u8; 4],
    next_nonce: Arc<AtomicU64>,
}
fn aad(h: &RecordLayerHeader, len: usize) -> [u8; 13] {
    let mut a = [0; 13];
    a[..2].copy_from_slice(&h.epoch.to_be_bytes());
    a[2..8].copy_from_slice(&h.sequence_number.to_be_bytes()[2..]);
    a[8] = h.content_type as u8;
    a[9] = h.protocol_version.major;
    a[10] = h.protocol_version.minor;
    a[11..].copy_from_slice(&(len as u16).to_be_bytes());
    a
}
impl CryptoGcm {
    pub fn new(
        local_key: &[u8],
        local_write_iv: &[u8],
        remote_key: &[u8],
        remote_write_iv: &[u8],
    ) -> Self {
        Self {
            local_gcm: Aes128Gcm::new(GenericArray::from_slice(local_key)),
            remote_gcm: Aes128Gcm::new(GenericArray::from_slice(remote_key)),
            local_write_iv: local_write_iv[..4].try_into().unwrap(),
            remote_write_iv: remote_write_iv[..4].try_into().unwrap(),
            next_nonce: Arc::new(AtomicU64::new(0)),
        }
    }
    pub fn encrypt(&self, h: &RecordLayerHeader, raw: &[u8]) -> Result<Vec<u8>> {
        if raw.len() < RECORD_LAYER_HEADER_SIZE || h.sequence_number > MAX_SEQUENCE_NUMBER {
            return Err(Error::ErrSequenceNumberOverflow);
        }
        let payload = &raw[RECORD_LAYER_HEADER_SIZE..];
        let len = payload.len() + EXPLICIT + TAG;
        if len > u16::MAX as usize {
            return Err(Error::Other("DTLS GCM record too large".into()));
        }
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&self.local_write_iv);
        // RFC 5288 explicit uint64 counter; clones share the allocation state.
        // Use the DTLS epoch/sequence as a floor, and also handle repeated or
        // concurrent calls without reusing a nonce. Exhaustion fails closed.
        let floor = (u64::from(h.epoch) << 48) | h.sequence_number;
        let mut previous = self.next_nonce.load(Ordering::Relaxed);
        let explicit = loop {
            let value = previous.max(floor);
            let next = value
                .checked_add(1)
                .ok_or(Error::ErrSequenceNumberOverflow)?;
            match self.next_nonce.compare_exchange_weak(
                previous,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break value,
                Err(actual) => previous = actual,
            }
        };
        nonce[4..].copy_from_slice(&explicit.to_be_bytes());
        let mut out = Vec::with_capacity(RECORD_LAYER_HEADER_SIZE + len);
        out.extend_from_slice(&raw[..13]);
        out.extend_from_slice(&nonce[4..]);
        out.extend_from_slice(payload);
        let tag = self
            .local_gcm
            .encrypt_in_place_detached(
                GenericArray::from_slice(&nonce),
                &aad(h, payload.len()),
                &mut out[21..],
            )
            .map_err(|e| Error::Other(e.to_string()))?;
        out.extend_from_slice(&tag);
        out[11..13].copy_from_slice(&(len as u16).to_be_bytes());
        Ok(out)
    }
    pub fn decrypt(&self, raw: &[u8]) -> Result<Vec<u8>> {
        let h = RecordLayerHeader::unmarshal(&mut Cursor::new(raw))?;
        if h.content_type == ContentType::ChangeCipherSpec {
            return Ok(raw.to_vec());
        }
        if raw.len() < 13 + EXPLICIT + TAG || usize::from(h.content_len) != raw.len() - 13 {
            return Err(Error::ErrNotEnoughRoomForNonce);
        }
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&self.remote_write_iv);
        nonce[4..].copy_from_slice(&raw[13..21]);
        let end = raw.len() - TAG;
        let payload = &raw[21..end];
        let mut out = Vec::with_capacity(13 + payload.len());
        out.extend_from_slice(&raw[..13]);
        out.extend_from_slice(payload);
        self.remote_gcm
            .decrypt_in_place_detached(
                GenericArray::from_slice(&nonce),
                &aad(&h, payload.len()),
                &mut out[13..],
                GenericArray::from_slice(&raw[end..]),
            )
            .map_err(|e| Error::Other(e.to_string()))?;
        Ok(out)
    }
}
