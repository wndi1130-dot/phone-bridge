use pb_proto::{
    crypto::{self, SessionCipher},
    op, read_raw_frame, shm, write_raw_frame, Channel, ClientHello, IncrementalFrameReader,
    Message, ServerHello, FLAG_AUTH_PAIRED, STATUS_OK,
};
use std::hint::black_box;
use std::io::{self, Cursor, Read};
use std::time::{Duration, Instant};

struct ChunkedReader<'a> {
    data: &'a [u8],
    pos: usize,
    chunk_size: usize,
}

impl<'a> ChunkedReader<'a> {
    fn new(data: &'a [u8], chunk_size: usize) -> Self {
        Self {
            data,
            pos: 0,
            chunk_size,
        }
    }
}

impl Read for ChunkedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let take = self
            .chunk_size
            .min(buf.len())
            .min(self.data.len() - self.pos);
        buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
        self.pos += take;
        Ok(take)
    }
}

fn mb_per_sec(total_bytes: usize, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs <= 0.0 {
        0.0
    } else {
        (total_bytes as f64) / (1024.0 * 1024.0) / secs
    }
}

fn us_per_op(elapsed: Duration, iters: usize) -> f64 {
    (elapsed.as_secs_f64() * 1_000_000.0) / (iters as f64)
}

fn bench_aead_payload(label: &str, payload_len: usize, iters: usize) -> io::Result<()> {
    let secret = crypto::random_bytes::<32>();
    let cn = crypto::random_bytes::<32>();
    let sn = crypto::random_bytes::<32>();
    let mut tx = SessionCipher::derive(&secret, &cn, &sn, false);
    let mut rx = SessionCipher::derive(&secret, &cn, &sn, true);

    let payload: Vec<u8> = (0..payload_len)
        .map(|i| (i.wrapping_mul(31) ^ 0x5A) as u8)
        .collect();

    // Warmup
    for _ in 0..8 {
        let sealed = tx.seal(black_box(&payload))?;
        let opened = rx.open(black_box(&sealed))?;
        black_box(opened);
    }

    // Measure seal + open separately using a pre-allocated ring of frames to keep RAM bounded
    let mut seal_dur = Duration::ZERO;
    let mut open_dur = Duration::ZERO;
    let batch = 64usize.min(iters).max(1);
    let mut sealed_batch: Vec<Vec<u8>> = Vec::with_capacity(batch);

    let mut done = 0usize;
    while done < iters {
        let n = (iters - done).min(batch);
        sealed_batch.clear();

        let t0 = Instant::now();
        for _ in 0..n {
            sealed_batch.push(tx.seal(black_box(&payload))?);
        }
        seal_dur += t0.elapsed();

        let t1 = Instant::now();
        for frame in &sealed_batch {
            let pt = rx.open(black_box(frame))?;
            debug_assert_eq!(pt.len(), payload_len);
            black_box(pt);
        }
        open_dur += t1.elapsed();

        done += n;
    }

    let total_bytes = payload_len * iters;
    let rt_dur = seal_dur + open_dur;
    println!(
        "{:<8} | {:>6} iters | seal: {:>8.2} us ({:>8.1} MiB/s) | open: {:>8.2} us ({:>8.1} MiB/s) | roundtrip: {:>8.2} us ({:>8.1} MiB/s)",
        label,
        iters,
        us_per_op(seal_dur, iters),
        mb_per_sec(total_bytes, seal_dur),
        us_per_op(open_dur, iters),
        mb_per_sec(total_bytes, open_dur),
        us_per_op(rt_dur, iters),
        mb_per_sec(total_bytes, rt_dur),
    );
    Ok(())
}

fn bench_kdf_and_handshake() -> io::Result<()> {
    // 1. Pairing KDF (PBKDF2-HMAC-SHA256, 60,000 rounds)
    let _ = black_box(crypto::pairing_key_from_code("482913")); // warmup
    let kdf_iters = 10usize;
    let mut kdf_samples_ms = Vec::with_capacity(kdf_iters);
    for i in 0..kdf_iters {
        let code = format!("{:06}", 482_913 + i);
        let t0 = Instant::now();
        let key = crypto::pairing_key_from_code(black_box(&code));
        let dt = t0.elapsed();
        black_box(key);
        kdf_samples_ms.push(dt.as_secs_f64() * 1_000.0);
    }
    kdf_samples_ms.sort_by(|a, b| a.total_cmp(b));
    let kdf_mean: f64 = kdf_samples_ms.iter().sum::<f64>() / (kdf_samples_ms.len() as f64);
    let kdf_median = kdf_samples_ms[kdf_samples_ms.len() / 2];
    let kdf_min = kdf_samples_ms[0];
    let kdf_max = kdf_samples_ms[kdf_samples_ms.len() - 1];
    println!(
        "PBKDF2-HMAC-SHA256 (60,000 rounds) | {:>2} runs   | mean: {:>7.2} ms | median: {:>7.2} ms | min..max: {:.2}..{:.2} ms",
        kdf_iters, kdf_mean, kdf_median, kdf_min, kdf_max
    );

    // 2. Pairing secret AES-256-GCM wrap + unwrap
    let pair_key = crypto::pairing_key_from_code("482913");
    let sn = crypto::random_bytes::<32>();
    let sec = crypto::random_bytes::<32>();
    let wrap_iters = 20_000usize;
    let t0 = Instant::now();
    for _ in 0..wrap_iters {
        let ct =
            crypto::encrypt_pairing_secret(black_box(&pair_key), black_box(&sn), black_box(&sec))?;
        let pt =
            crypto::decrypt_pairing_secret(black_box(&pair_key), black_box(&sn), black_box(&ct))?;
        black_box(pt);
    }
    let wrap_dur = t0.elapsed();
    println!(
        "Pairing secret wrap+unwrap (32 B)  | {:>6} iters | {:>7.2} us/op ({:>10.0} ops/sec)",
        wrap_iters,
        us_per_op(wrap_dur, wrap_iters),
        (wrap_iters as f64) / wrap_dur.as_secs_f64()
    );

    // 3. HKDF-SHA256 SessionCipher::derive (4 directional keys/IVs + 2 AES-256 key schedules)
    let cn = crypto::random_bytes::<32>();
    let derive_iters = 20_000usize;
    let t0 = Instant::now();
    for _ in 0..derive_iters {
        let c = SessionCipher::derive(black_box(&sec), black_box(&cn), black_box(&sn), true);
        black_box(c);
    }
    let derive_dur = t0.elapsed();
    println!(
        "HKDF-SHA256 SessionCipher::derive  | {:>6} iters | {:>7.2} us/op ({:>10.0} ops/sec)",
        derive_iters,
        us_per_op(derive_dur, derive_iters),
        (derive_iters as f64) / derive_dur.as_secs_f64()
    );

    // 4. Full paired mutual-auth handshake (wire encode/decode + dual HMAC-SHA256 + dual HKDF derive)
    let hs_iters = 10_000usize;
    let t0 = Instant::now();
    for i in 0..hs_iters {
        let mut client_nonce = cn;
        client_nonce[0] = (i & 0xFF) as u8;
        let mut server_nonce = sn;
        server_nonce[0] = ((i >> 8) & 0xFF) as u8;

        // Client -> Server: ClientHello
        let ch = ClientHello {
            flags: FLAG_AUTH_PAIRED,
            client_nonce,
            device_id: "android-bench-01".into(),
            device_name: "BenchPhone".into(),
            transport_hint: shm::TRANSPORT_USB as u8,
        };
        let ch_wire = ch.encode();
        let ch_dec = ClientHello::decode(black_box(&ch_wire))?;

        // Server -> Client: ServerHello with HMAC-SHA256
        let server_mac = crypto::hmac_sha256(
            &sec,
            &[
                b"PB01-SERVER",
                &ch_dec.client_nonce,
                &server_nonce,
                ch_dec.device_id.as_bytes(),
            ],
        );
        let sh = ServerHello {
            status: STATUS_OK,
            server_nonce,
            server_mac,
            server_name: "BENCH-PC".into(),
            encrypted_new_secret: None,
        };
        let sh_wire = sh.encode();
        let sh_dec = ServerHello::decode(black_box(&sh_wire))?;

        // Client verifies server MAC & sends ClientAuth MAC
        let srv_ok = crypto::verify_hmac(
            &sec,
            &[
                b"PB01-SERVER",
                &client_nonce,
                &sh_dec.server_nonce,
                ch.device_id.as_bytes(),
            ],
            &sh_dec.server_mac,
        );
        if !srv_ok {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "server mac mismatch",
            ));
        }
        let client_mac = crypto::hmac_sha256(
            &sec,
            &[
                b"PB01-CLIENT",
                &sh_dec.server_nonce,
                &client_nonce,
                ch.device_id.as_bytes(),
            ],
        );

        // Server verifies client MAC & both sides derive directional AES-256-GCM session ciphers
        let cli_ok = crypto::verify_hmac(
            &sec,
            &[
                b"PB01-CLIENT",
                &server_nonce,
                &ch_dec.client_nonce,
                ch_dec.device_id.as_bytes(),
            ],
            &client_mac,
        );
        if !cli_ok {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "client mac mismatch",
            ));
        }
        let cli_cipher = SessionCipher::derive(&sec, &client_nonce, &sh_dec.server_nonce, false);
        let srv_cipher = SessionCipher::derive(&sec, &ch_dec.client_nonce, &server_nonce, true);
        black_box((cli_cipher, srv_cipher));
    }
    let hs_dur = t0.elapsed();
    println!(
        "Full Paired Handshake (both sides) | {:>6} iters | {:>7.2} us/op ({:>10.0} handshakes/sec)",
        hs_iters,
        us_per_op(hs_dur, hs_iters),
        (hs_iters as f64) / hs_dur.as_secs_f64()
    );
    Ok(())
}

fn bench_framing() -> io::Result<()> {
    // 1. Small clipboard message (128 B) - encode + write_raw_frame + read_raw_frame + decode
    let small_body = vec![0x41u8; 128];
    let small_iters = 100_000usize;
    let mut wire = Vec::with_capacity(256);

    let t0 = Instant::now();
    for i in 0..small_iters {
        wire.clear();
        let msg = Message::new(
            Channel::Clipboard,
            op::CLIP_TEXT,
            i as u32,
            small_body.clone(),
        );
        let encoded = msg.encode();
        write_raw_frame(&mut wire, &encoded)?;
        let mut cursor = Cursor::new(&wire);
        let raw = read_raw_frame(&mut cursor)?;
        let dec = Message::decode(black_box(&raw))?;
        black_box(dec);
    }
    let small_dur = t0.elapsed();
    let small_fps = (small_iters as f64) / small_dur.as_secs_f64();
    println!(
        "Raw frame + Msg (128 B clip)     | {:>6} iters | {:>10.0} frames/sec | {:>8.1} MiB/s | {:>6.3} us/frame",
        small_iters,
        small_fps,
        mb_per_sec((128 + 10) * small_iters, small_dur),
        us_per_op(small_dur, small_iters)
    );

    // 2. Streaming chunk (64 KiB) - encode + write_raw_frame + read_raw_frame + decode
    let chunk_len = 64 * 1024;
    let chunk_body = vec![0xABu8; chunk_len];
    let chunk_iters = 10_000usize;
    let mut chunk_wire = Vec::with_capacity(chunk_len + 32);

    let t0 = Instant::now();
    for i in 0..chunk_iters {
        chunk_wire.clear();
        let msg = Message::new(
            Channel::PhotoStream,
            op::PHOTO_STREAM_CHUNK,
            i as u32,
            chunk_body.clone(),
        );
        let encoded = msg.encode();
        write_raw_frame(&mut chunk_wire, &encoded)?;
        let mut cursor = Cursor::new(&chunk_wire);
        let raw = read_raw_frame(&mut cursor)?;
        let dec = Message::decode(black_box(&raw))?;
        black_box(dec);
    }
    let chunk_dur = t0.elapsed();
    let chunk_fps = (chunk_iters as f64) / chunk_dur.as_secs_f64();
    println!(
        "Raw frame + Msg (64 KiB stream)  | {:>6} iters | {:>10.0} frames/sec | {:>8.1} MiB/s | {:>6.2} us/frame",
        chunk_iters,
        chunk_fps,
        mb_per_sec((chunk_len + 10) * chunk_iters, chunk_dur),
        us_per_op(chunk_dur, chunk_iters)
    );

    // 3. IncrementalFrameReader with 4 KiB fragmented socket reads (Bluetooth/Wi-Fi partial reads)
    let mut single_frame = Vec::with_capacity(chunk_len + 32);
    let sample_msg = Message::new(Channel::PhotoStream, op::PHOTO_STREAM_CHUNK, 1, chunk_body);
    write_raw_frame(&mut single_frame, &sample_msg.encode())?;

    let frag_iters = 10_000usize;
    let mut reader = IncrementalFrameReader::new();
    let mut progress_events = 0usize;

    let t0 = Instant::now();
    for _ in 0..frag_iters {
        let mut flaky = ChunkedReader::new(&single_frame, 4096);
        let raw = reader.read_frame(&mut flaky, || progress_events += 1)?;
        let dec = Message::decode(black_box(&raw))?;
        black_box(dec);
    }
    let frag_dur = t0.elapsed();
    let frag_fps = (frag_iters as f64) / frag_dur.as_secs_f64();
    println!(
        "IncrementalReader (64 KiB/4K rd) | {:>6} iters | {:>10.0} frames/sec | {:>8.1} MiB/s | {:>6.2} us/frame (reads={})",
        frag_iters,
        frag_fps,
        mb_per_sec((chunk_len + 10) * frag_iters, frag_dur),
        us_per_op(frag_dur, frag_iters),
        progress_events
    );
    Ok(())
}

fn verify_security_invariants() -> io::Result<()> {
    let secret = crypto::random_bytes::<32>();
    let cn = crypto::random_bytes::<32>();
    let sn = crypto::random_bytes::<32>();
    let mut tx = SessionCipher::derive(&secret, &cn, &sn, false);
    let mut rx = SessionCipher::derive(&secret, &cn, &sn, true);

    let f1 = tx.seal(b"frame-1")?;
    let pt1 = rx.open(&f1)?;
    if pt1 != b"frame-1" {
        return Err(io::Error::other("plaintext mismatch"));
    }
    let replay_rejected = rx.open(&f1).is_err();

    let mut f2 = tx.seal(b"frame-2")?;
    let last = f2.len() - 1;
    f2[last] ^= 0x80;
    let tamper_rejected = rx.open(&f2).is_err();

    let f3 = tx.seal(b"frame-3")?;
    let recovery_ok = rx.open(&f3)? == b"frame-3";

    println!(
        "Security sanity: replay_rejected={} | tamper_rejected={} | post_tamper_recovery={}",
        replay_rejected, tamper_rejected, recovery_ok
    );
    if !replay_rejected || !tamper_rejected || !recovery_ok {
        return Err(io::Error::other("security invariant failed"));
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("==========================================================================================");
    println!(" PhoneBridge PB01 Protocol & Cryptography Benchmark (release, single-thread)");
    println!("==========================================================================================");
    println!("\n[1] AES-256-GCM AEAD (SessionCipher::seal / open with 96-bit nonce + seq AAD)");
    bench_aead_payload("1 KiB", 1024, 20_000)?;
    bench_aead_payload("64 KiB", 64 * 1024, 4_000)?;
    bench_aead_payload("1 MiB", 1024 * 1024, 400)?;

    println!("\n[2] Key Derivation & Mutual-Authentication Handshake");
    bench_kdf_and_handshake()?;

    println!("\n[3] Wire Framing & Message Codec");
    bench_framing()?;

    println!("\n[4] Cryptographic Invariants");
    verify_security_invariants()?;
    Ok(())
}
