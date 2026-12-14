//! Synthetic files only. Exercise the embedded loader and session initializer,
//! including its repeated file opens. No decoding or production pins here.
use super::*;
use std::{fs, io::Seek, sync::LazyLock};

// GGUF v3, two eight-channel SenseVoice blocks and zero F32 tensors. Only
// the shape and metadata required by transcribe.cpp 0.4.1 matter for loading.
fn sensevoice(variant: &str) -> (Vec<u8>, String) {
    fn string(out: &mut Vec<u8>, text: &str) {
        out.extend(text.len().to_le_bytes());
        out.extend(text.as_bytes());
    }
    let mut bytes = b"GGUF\x03\0\0\0".to_vec();
    bytes.resize(24, 0);
    let mut fields = 0u64;
    let mut key = |name: &str, ty: u32, value: &[u8]| {
        fields += 1;
        string(&mut bytes, name);
        bytes.extend(ty.to_le_bytes());
        bytes.extend(value);
    };
    for (name, value) in [
        ("general.architecture", "sensevoice"),
        ("stt.variant", variant),
        ("tokenizer.ggml.model", "bpe"),
        ("stt.sensevoice.encoder.attention_type", "sanm"),
        ("stt.frontend.type", "kaldi_fbank_lfr"),
        ("stt.frontend.window", "hamming"),
        ("stt.frontend.normalize", "per_feature"),
        ("stt.frontend.fbank_style", "kaldi_htk"),
    ] {
        let mut text = Vec::new();
        string(&mut text, value);
        key(name, 8, &text);
    }
    let mut tokens = 8u32.to_le_bytes().to_vec();
    tokens.extend(2u64.to_le_bytes());
    string(&mut tokens, "<unk>");
    string(&mut tokens, "x");
    key("tokenizer.ggml.tokens", 9, &tokens);
    key("stt.frontend.dither", 6, &0f32.to_le_bytes());
    for (name, value) in [
        ("encoder.n_blocks", 2u32),
        ("encoder.tp_blocks", 0),
        ("encoder.d_model", 8),
        ("encoder.d_input", 8),
        ("encoder.n_heads", 1),
        ("encoder.d_ff", 8),
        ("encoder.kernel_size", 3),
        ("encoder.sanm_shift", 0),
        ("special.lang_auto", 0),
        ("special.lang_zh", 1),
        ("special.lang_en", 2),
        ("special.lang_yue", 3),
        ("special.lang_ja", 4),
        ("special.lang_ko", 5),
        ("special.lang_nospeech", 6),
        ("special.withitn", 7),
        ("special.woitn", 8),
    ] {
        key(&format!("stt.sensevoice.{name}"), 4, &value.to_le_bytes());
    }
    for (name, value) in [
        ("num_mels", 8u32),
        ("sample_rate", 16000),
        ("n_fft", 512),
        ("win_length", 400),
        ("hop_length", 160),
        ("lfr_m", 1),
        ("lfr_n", 1),
    ] {
        key(&format!("stt.frontend.{name}"), 4, &value.to_le_bytes());
    }
    let mut count = 0u64;
    let mut offset = 0usize;
    let mut tensor = |name: &str, shape: &[usize]| {
        count += 1;
        string(&mut bytes, name);
        bytes.extend((shape.len() as u32).to_le_bytes());
        for dim in shape {
            bytes.extend(dim.to_le_bytes());
        }
        bytes.extend(0u32.to_le_bytes()); // GGML_TYPE_F32
        bytes.extend(offset.to_le_bytes());
        offset += (4 * shape.iter().product::<usize>()).next_multiple_of(32);
    };
    tensor("frontend.cmvn.shift", &[8]);
    tensor("frontend.cmvn.scale", &[8]);
    tensor("enc.embed.weight", &[8, 16]);
    for block in ["enc.encoders0.0", "enc.encoders.0"] {
        for layer in [
            "norm_attn",
            "norm_ffn",
            "attn.out",
            "ffn.fc1",
            "ffn.fc2",
            "attn.qkv",
        ] {
            let out = if layer == "attn.qkv" { 24 } else { 8 };
            let dims = [8, out];
            let rank = if layer.starts_with("norm") { 1 } else { 2 };
            tensor(&format!("{block}.{layer}.weight"), &dims[..rank]);
            tensor(&format!("{block}.{layer}.bias"), &[out]);
        }
        tensor(&format!("{block}.attn.fsmn.weight"), &[3, 1, 8]);
    }
    for group in ["enc.after_norm", "enc.tp_norm"] {
        tensor(&format!("{group}.weight"), &[8]);
        tensor(&format!("{group}.bias"), &[8]);
    }
    tensor("ctc.head.weight", &[8, 2]);
    tensor("ctc.head.bias", &[2]);
    bytes[8..16].copy_from_slice(&count.to_le_bytes());
    bytes[16..24].copy_from_slice(&fields.to_le_bytes());
    bytes.resize(bytes.len().next_multiple_of(32) + offset, 0);
    let hash = hex(ring::digest::digest(&SHA256, &bytes).as_ref());
    (bytes, hash)
}

fn pair(root: &Path, same: bool) -> (Model, Asset, Asset) {
    static SMALL: LazyLock<(Vec<u8>, String)> = LazyLock::new(|| sensevoice("sensevoice-small"));
    static OTHER: LazyLock<(Vec<u8>, String)> = LazyLock::new(|| sensevoice("sensevoice-other"));
    let model = candidate(Some(root), &GGUF_MODELS[0]).unwrap();
    let write = |dir: &Path, data: &'static (Vec<u8>, String)| {
        let name = GGUF_MODELS[0].assets[0].name;
        fs::create_dir(dir).unwrap();
        fs::write(dir.join(name), &data.0).unwrap();
        Asset {
            name,
            url: "",
            bytes: data.0.len() as u64,
            sha256: &data.1,
        }
    };
    let a = write(&model.directory, &SMALL);
    let b = write(&root.join("other"), if same { &SMALL } else { &OTHER });
    (model, a, b)
}

#[test]
fn gguf_native_reference_reopens_the_verified_inode_at_byte_zero() {
    let root = tempfile::tempdir().unwrap();
    let (model, pin, _) = pair(root.path(), true);
    let cache = Mutex::new(History::new());
    let mut a = Weight::inspect(&model.encoder, &pin, &cache).unwrap();
    a.verify(engine).unwrap();
    assert_eq!(a.file.stream_position().unwrap(), pin.bytes);
    a.load(|| {
        fixture::swap(&model);
        assert_ne!(model.encoder.metadata().unwrap().ino(), a.metadata.ino());
        let mut first = fs::File::open(&a.reference).unwrap();
        let mut second = fs::File::open(&a.reference).unwrap();
        for reader in [&mut first, &mut second] {
            assert!(same_weight(&reader.metadata().unwrap(), &a.metadata));
            assert_eq!(reader.stream_position().unwrap(), 0);
            let mut magic = [0; 4];
            reader.read_exact(&mut magic).unwrap();
            assert_eq!(&magic, b"GGUF");
        }
        assert_eq!(first.stream_position().unwrap(), 4);
        let result = a.native_open(model.kind, "zh");
        fixture::swap(&model);
        result
    })
    .unwrap();
    // Identical bytes do not let A's success satisfy a later failure of B.
    fixture::swap(&model);
    let inspect = || Weight::inspect(&model.encoder, &pin, &cache).unwrap();
    let mut b = inspect();
    b.verify(engine).unwrap();
    let failure = b
        .load(|| {
            fixture::swap(&model);
            b.native_open(ModelKind::GgufWhisper, "").map(drop)
        })
        .unwrap_err();
    assert_eq!(failure.reason, LOAD);
    let mut restored = inspect();
    restored.verify(engine).unwrap();
    restored
        .refresh(|| panic!("A inherited B's retry"))
        .unwrap();
    fixture::swap(&model);
    let mut retry = inspect();
    retry.verify(engine).unwrap();
    let mut reopened = false;
    retry
        .refresh(|| {
            reopened = true;
            retry.native_open(model.kind, "zh").map(drop)
        })
        .unwrap();
    assert!(reopened);
    assert_eq!(retry.cached(), Ok(Some(())));
}

#[test]
fn gguf_native_load_and_retry_follow_the_verified_file_during_a_swap() {
    let root = tempfile::tempdir().unwrap();
    let (model, small, other) = pair(root.path(), false);
    let cache = Mutex::new(History::new());
    let inspect = |pin| Weight::inspect(&model.encoder, pin, &cache).unwrap();
    let mut a = inspect(&small);
    // Ordinary load, then a real rejection by the bridge's architecture check.
    checked_open(&mut a, &model, "zh").unwrap();
    assert_eq!(
        a.load(|| a.native_open(ModelKind::GgufWhisper, "").map(drop))
            .unwrap_err()
            .reason,
        LOAD
    );
    let mut retry = inspect(&small);
    retry.verify(engine).unwrap();
    retry
        .refresh(|| {
            fixture::swap(&model);
            // B is a loadable GGUF with a different variant. Opening by name fails.
            let mut b = inspect(&other);
            assert_ne!(b.metadata.ino(), retry.metadata.ino());
            assert_eq!(
                checked_open(&mut b, &model, "")
                    .map(drop)
                    .unwrap_err()
                    .reason,
                LOAD
            );
            let result = retry.native_open(model.kind, "").map(drop);
            fixture::swap(&model);
            result
        })
        .unwrap();
    assert_eq!(a.cached(), Ok(Some(())));
    fixture::swap(&model);
    let mut still_failed = inspect(&other);
    still_failed.verify(engine).unwrap();
    assert_eq!(
        still_failed.refresh(|| {
            fixture::swap(&model);
            let result = still_failed.native_open(model.kind, "").map(drop);
            // The working replacement disappears before the ordinary path check.
            fixture::swap(&model);
            result
        }),
        Err(LOAD)
    );
    assert_eq!(still_failed.cached(), Err(LOAD));
    let mut b = inspect(&other);
    b.verify(engine).unwrap();
    let mut reopened = false;
    assert_eq!(
        b.refresh(|| {
            reopened = true;
            fixture::swap(&model);
            // Leave the working A at the catalog path through the post-load check.
            b.native_open(model.kind, "").map(drop)
        }),
        Err(LOAD)
    );
    assert!(reopened);
    let mut restored = inspect(&small);
    restored.verify(engine).unwrap();
    restored
        .refresh(|| panic!("A inherited B's failure"))
        .unwrap();
    assert_eq!(restored.cached(), Ok(Some(())));
    fixture::swap(&model);
    let mut failed = inspect(&other);
    failed.verify(engine).unwrap();
    assert_eq!(
        failed.refresh(|| failed.native_open(model.kind, "").map(drop)),
        Err(LOAD)
    );
}

#[test]
fn gguf_reference_rejects_unresolved_or_wrong_identity_and_recovers() {
    let root = tempfile::tempdir().unwrap();
    let (model, pin, _) = pair(root.path(), true);
    let cache = Mutex::new(History::new());
    let inspect = || Weight::inspect(&model.encoder, &pin, &cache).unwrap();
    fixture::swap(&model);
    let wrong = inspect().reference;
    fixture::swap(&model);
    for reference in [root.path().join("missing"), wrong] {
        let mut a = inspect();
        a.reference = reference.clone();
        assert_eq!(a.cached(), Err(REFERENCE));
        assert_eq!(
            a.verify(|| panic!("engine initialized"))
                .unwrap_err()
                .reason,
            REFERENCE
        );
        assert_eq!(a.file.stream_position().unwrap(), 0);
        let mut valid = inspect();
        valid.verify(engine).unwrap();
        valid.reference = reference;
        assert_eq!(valid.refresh(|| panic!("unverified retry")), Err(REFERENCE));
        let denied = valid
            .load::<()>(|| panic!("opened by mutable path"))
            .unwrap_err();
        assert_eq!(denied.reason, REFERENCE);
        assert_eq!(inspect().cached(), Err(REFERENCE));
        let mut recovered = inspect();
        checked_open(&mut recovered, &model, "zh").unwrap();
        assert_eq!(recovered.cached(), Ok(Some(())));
    }
}
