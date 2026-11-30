use aes_gcm::{Aes128Gcm, KeyInit, aead::AeadInPlace};
use rand::Rng;
use webrtc::dtls::{
    content::ContentType, crypto::crypto_gcm::CryptoGcm, record_layer::record_layer_header::*,
};

fn record(sequence: u64, payload: &[u8]) -> (RecordLayerHeader, Vec<u8>) {
    let h = RecordLayerHeader {
        content_type: ContentType::ApplicationData,
        protocol_version: PROTOCOL_VERSION1_2,
        epoch: 1,
        sequence_number: sequence,
        content_len: payload.len() as u16,
    };
    let mut raw = Vec::new();
    h.marshal(&mut raw).unwrap();
    raw.extend_from_slice(payload);
    (h, raw)
}
fn baseline(h: &RecordLayerHeader, raw: &[u8], cipher: &Aes128Gcm) -> Vec<u8> {
    // Upstream dtls 0.13.0 allocation/nonce strategy, retained only for tests.
    let payload = &raw[13..];
    let mut nonce = vec![0u8; 12];
    nonce[..4].copy_from_slice(&[1, 2, 3, 4]);
    rand::rng().fill(&mut nonce[4..]);
    let mut aad = Vec::new();
    aad.extend_from_slice(&h.epoch.to_be_bytes());
    aad.extend_from_slice(&h.sequence_number.to_be_bytes()[2..]);
    aad.push(h.content_type as u8);
    aad.extend_from_slice(&[0xfe, 0xfd]);
    aad.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    let mut buffer = Vec::new();
    buffer.extend_from_slice(payload);
    cipher
        .encrypt_in_place(aes_gcm::Nonce::from_slice(&nonce), &aad, &mut buffer)
        .unwrap();
    let mut out = Vec::with_capacity(13 + nonce.len() + buffer.len());
    out.extend_from_slice(&raw[..13]);
    out.extend_from_slice(&nonce[4..]);
    out.extend_from_slice(&buffer);
    let len = (out.len() - 13) as u16;
    out[11..13].copy_from_slice(&len.to_be_bytes());
    out
}
fn peers() -> (CryptoGcm, CryptoGcm) {
    (
        CryptoGcm::new(&[7; 16], &[1, 2, 3, 4], &[8; 16], &[5, 6, 7, 8]),
        CryptoGcm::new(&[8; 16], &[5, 6, 7, 8], &[7; 16], &[1, 2, 3, 4]),
    )
}
#[test]
fn gcm_interoperates_with_standard_nonce_format_and_authenticates_every_record() {
    let (sender, receiver) = peers();
    let cipher = Aes128Gcm::new_from_slice(&[7; 16]).unwrap();
    for size in [0, 1, 32, 1200, 12288] {
        let payload = vec![42; size];
        let (h, raw) = record(size as u64, &payload);
        let encrypted = sender.encrypt(&h, &raw).unwrap();
        assert_eq!(&receiver.decrypt(&encrypted).unwrap()[13..], payload);
        assert_eq!(
            &receiver.decrypt(&baseline(&h, &raw, &cipher)).unwrap()[13..],
            payload
        );
        // Independent standard AEAD decryptor accepts the optimized ciphertext.
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&[1, 2, 3, 4]);
        nonce[4..].copy_from_slice(&encrypted[13..21]);
        let mut aad = raw[3..11].to_vec();
        aad.extend_from_slice(&raw[..3]);
        aad.extend_from_slice(&(size as u16).to_be_bytes());
        let mut body = encrypted[21..].to_vec();
        cipher
            .decrypt_in_place(aes_gcm::Nonce::from_slice(&nonce), &aad, &mut body)
            .unwrap();
        assert_eq!(body, payload);
        for index in [3, 5, 13, encrypted.len() - 1] {
            let mut damaged = encrypted.clone();
            damaged[index] ^= 1;
            assert!(receiver.decrypt(&damaged).is_err());
        }
        for length in 0..encrypted.len() {
            assert!(receiver.decrypt(&encrypted[..length]).is_err());
        }
    }
    let (h, raw) = record(1, b"reverse");
    let encrypted = receiver.encrypt(&h, &raw).unwrap();
    assert_eq!(&sender.decrypt(&encrypted).unwrap()[13..], b"reverse");
}
#[test]
fn nonce_allocation_is_unique_across_clones_repeated_headers_and_epoch_changes() {
    let (sender, receiver) = peers();
    let clone = sender.clone();
    let (h, raw) = record(1, b"same header");
    let a = sender.encrypt(&h, &raw).unwrap();
    let b = clone.encrypt(&h, &raw).unwrap();
    assert_ne!(a[13..21], b[13..21]);
    assert!(receiver.decrypt(&a).is_ok() && receiver.decrypt(&b).is_ok());
    let mut overflow = h;
    overflow.sequence_number = MAX_SEQUENCE_NUMBER + 1;
    assert!(sender.encrypt(&overflow, &raw).is_err());
    overflow.sequence_number = MAX_SEQUENCE_NUMBER;
    overflow.epoch = u16::MAX;
    assert!(sender.encrypt(&overflow, &raw).is_err());
    let nonces = std::thread::scope(|scope| {
        (0..8)
            .map(|_| {
                let copy = sender.clone();
                let raw = &raw;
                let h = &h;
                scope.spawn(move || {
                    (0..256)
                        .map(|_| copy.encrypt(h, raw).unwrap()[13..21].to_vec())
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
    });
    assert_eq!(nonces.len(), 2048);
    let (exhausted, reader) = peers();
    let mut boundary = h;
    boundary.epoch = u16::MAX;
    boundary.sequence_number = MAX_SEQUENCE_NUMBER - 1;
    let mut final_raw = Vec::new();
    boundary.marshal(&mut final_raw).unwrap();
    final_raw.extend_from_slice(b"same header");
    let final_record = exhausted.encrypt(&boundary, &final_raw).unwrap();
    assert!(reader.decrypt(&final_record).is_ok());
    assert!(
        exhausted.encrypt(&h, &raw).is_err(),
        "an exhausted key state must not wrap its nonce counter"
    );
}

#[test]
fn both_cpu_profiles_allow_only_full_tag_ephemeral_aead_suites() {
    use webrtc::dtls::cipher_suite::{CipherSuiteId::*, snowrc_cipher_suite_ids};
    for hardware in [false, true] {
        let ids = snowrc_cipher_suite_ids(hardware);
        assert_eq!(
            ids[0],
            if hardware {
                Tls_Ecdhe_Ecdsa_With_Aes_128_Gcm_Sha256
            } else {
                Tls_Ecdhe_Ecdsa_With_ChaCha20_Poly1305_Sha256
            }
        );
        for id in ids {
            assert!(matches!(
                id,
                Tls_Ecdhe_Ecdsa_With_Aes_128_Gcm_Sha256
                    | Tls_Ecdhe_Rsa_With_Aes_128_Gcm_Sha256
                    | Tls_Ecdhe_Ecdsa_With_ChaCha20_Poly1305_Sha256
                    | Tls_Ecdhe_Rsa_With_ChaCha20_Poly1305_Sha256
            ));
        }
    }
}

#[tokio::test]
async fn forged_sdp_certificate_fingerprint_cannot_open_a_data_channel() -> anyhow::Result<()> {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    use webrtc::{
        api::APIBuilder,
        dtls_transport::dtls_transport_state::RTCDtlsTransportState,
        peer_connection::{
            configuration::RTCConfiguration, sdp::session_description::RTCSessionDescription,
        },
    };
    async fn local(
        peer: &webrtc::peer_connection::RTCPeerConnection,
        description: RTCSessionDescription,
    ) -> anyhow::Result<String> {
        let mut ready = peer.gathering_complete_promise().await;
        peer.set_local_description(description).await?;
        tokio::time::timeout(Duration::from_secs(5), ready.recv()).await?;
        Ok(peer.local_description().await.unwrap().sdp)
    }
    let a = APIBuilder::new()
        .build()
        .new_peer_connection(RTCConfiguration::default())
        .await?;
    let b = APIBuilder::new()
        .build()
        .new_peer_connection(RTCConfiguration::default())
        .await?;
    let opened = Arc::new(AtomicBool::new(false));
    let observed = opened.clone();
    let channel = a.create_data_channel("fingerprint-negative", None).await?;
    channel.on_open(Box::new(move || {
        observed.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }));
    let offer = local(&a, a.create_offer(None).await?).await?;
    let forged = offer
        .lines()
        .map(|line| {
            if line.starts_with("a=fingerprint:") {
                format!("a=fingerprint:sha-256 {}", ["00"; 32].join(":"))
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    b.set_remote_description(RTCSessionDescription::offer(forged)?)
        .await?;
    let answer = local(&b, b.create_answer(None).await?).await?;
    a.set_remote_description(RTCSessionDescription::answer(answer)?)
        .await?;
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if b.dtls_transport().state() == RTCDtlsTransportState::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    a.close().await?;
    b.close().await?;
    result?;
    assert!(!opened.load(Ordering::SeqCst));
    Ok(())
}
#[test]
#[ignore = "release-only microbenchmark; synthetic records, no sensors or network"]
fn benchmark_gcm_records() {
    use std::{hint::black_box, time::Instant};
    let (sender, _) = peers();
    let cipher = Aes128Gcm::new_from_slice(&[7; 16]).unwrap();
    for size in [1200, 12288] {
        let payload = vec![31; size];
        let loops = 30000;
        let start = Instant::now();
        for n in 0..loops {
            let (h, raw) = record(n, &payload);
            black_box(baseline(&h, &raw, &cipher));
        }
        let old = start.elapsed();
        let start = Instant::now();
        for n in 0..loops {
            let (h, raw) = record(n, &payload);
            black_box(sender.encrypt(&h, &raw).unwrap());
        }
        let new = start.elapsed();
        eprintln!(
            "AES-GCM {size} bytes: upstream={old:?}, optimized={new:?}, ratio={:.3}",
            new.as_secs_f64() / old.as_secs_f64()
        );
    }
}
