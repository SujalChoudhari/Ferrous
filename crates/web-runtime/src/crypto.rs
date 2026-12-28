//! Web Crypto API (`crypto.getRandomValues`, `crypto.randomUUID`, `crypto.subtle`)
//! backed by `ring`.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use boa_engine::{
    Context, JsArgs, JsData, JsError, JsNativeError, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    js_string,
    object::{
        ObjectInitializer,
        builtins::{JsArrayBuffer, JsPromise, JsTypedArray},
    },
    property::Attribute,
};
use ring::{
    aead::{AES_128_GCM, AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    agreement, digest, hkdf, hmac, pbkdf2,
    rand::{SecureRandom, SystemRandom},
    signature::{
        ECDSA_P256_SHA256_FIXED, ECDSA_P256_SHA256_FIXED_SIGNING, ED25519, EcdsaKeyPair,
        Ed25519KeyPair, KeyPair, UnparsedPublicKey,
    },
};

#[derive(Clone)]
enum KeyMaterial {
    AesGcm(Vec<u8>),
    Hmac {
        alg: hmac::Algorithm,
        bytes: Vec<u8>,
    },
    EcdhP256Private,
    EcdhP256Public(Vec<u8>),  // uncompressed SEC1 point
    EcdsaP256Private(Vec<u8>),
    EcdsaP256Public(Vec<u8>),
    Ed25519Private(Vec<u8>),
    Ed25519Public(Vec<u8>),
    Hkdf(Vec<u8>),
    Pbkdf2(Vec<u8>),
}

#[derive(Clone)]
struct StoredKey {
    material: KeyMaterial,
    extractable: bool,
    alg_name: String,
    usages: Vec<String>,
}

#[derive(Clone, Default)]
struct KeyStore {
    next_id: u64,
    keys: HashMap<u64, StoredKey>,
}

type EcdhSlot = Rc<RefCell<Option<agreement::EphemeralPrivateKey>>>;

#[derive(Clone)]
struct CryptoState {
    rng: SystemRandom,
    store: Rc<RefCell<KeyStore>>,
    ecdh_keys: Rc<RefCell<HashMap<u64, EcdhSlot>>>,
}

impl Finalize for CryptoState {}
unsafe impl Trace for CryptoState {
    boa_engine::gc::empty_trace!();
}

#[derive(Clone, JsData, Trace, Finalize)]
struct KeyHandle(u64);

fn extract_bytes(val: &JsValue, context: &mut Context) -> JsResult<Vec<u8>> {
    let obj = val.as_object().ok_or_else(|| {
        JsNativeError::typ().with_message("expected ArrayBuffer or TypedArray")
    })?;
    if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
        let data = ab
            .data()
            .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
        return Ok(data.to_vec());
    }
    if let Ok(ta) = JsTypedArray::from_object(obj.clone()) {
        let byte_offset = ta.byte_offset(context)?;
        let byte_length = ta.byte_length(context)?;
        let buf_val = ta.buffer(context)?;
        let buf_obj = buf_val.as_object().ok_or_else(|| {
            JsNativeError::typ().with_message("TypedArray has no backing buffer")
        })?;
        let ab = JsArrayBuffer::from_object(buf_obj)?;
        let data = ab
            .data()
            .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
        return Ok(data[byte_offset..byte_offset + byte_length].to_vec());
    }
    Err(JsNativeError::typ()
        .with_message("expected ArrayBuffer or TypedArray")
        .into())
}

fn bytes_to_array_buffer(bytes: &[u8], context: &mut Context) -> JsResult<JsValue> {
    let ab = JsArrayBuffer::new(bytes.len(), context)?;
    if let Some(mut data) = ab.data_mut() {
        data.copy_from_slice(bytes);
    }
    Ok(ab.into())
}

fn parse_algo_name(val: &JsValue, context: &mut Context) -> JsResult<String> {
    if val.is_string() {
        return Ok(val.to_string(context)?.to_std_string_escaped());
    }
    if let Some(obj) = val.as_object() {
        let name = obj.get(js_string!("name"), context)?;
        return Ok(name.to_string(context)?.to_std_string_escaped());
    }
    Err(JsNativeError::typ()
        .with_message("algorithm must be a string or object with name")
        .into())
}

fn parse_hash_name(val: &JsValue, context: &mut Context) -> JsResult<String> {
    if let Some(obj) = val.as_object() {
        let hash_val = obj.get(js_string!("hash"), context)?;
        if !hash_val.is_undefined() {
            return parse_algo_name(&hash_val, context);
        }
    }
    Ok("SHA-256".to_string())
}

fn parse_usages(val: &JsValue, context: &mut Context) -> JsResult<Vec<String>> {
    let obj = val.as_object().ok_or_else(|| {
        JsNativeError::typ().with_message("keyUsages must be an array")
    })?;
    let len = obj.get(js_string!("length"), context)?.to_u32(context)?;
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        let item = obj.get(i, context)?;
        out.push(item.to_string(context)?.to_std_string_escaped());
    }
    Ok(out)
}

fn insert_key(
    store: &Rc<RefCell<KeyStore>>,
    key: StoredKey,
    key_type: &str,
    context: &mut Context,
) -> JsResult<JsValue> {
    let mut st = store.borrow_mut();
    st.next_id += 1;
    let id = st.next_id;
    let extractable = key.extractable;
    let alg_name = key.alg_name.clone();
    let usages = key.usages.clone();
    st.keys.insert(id, key);
    drop(st);

    let alg_obj = ObjectInitializer::new(context)
        .property(js_string!("name"), js_string!(alg_name), Attribute::READONLY)
        .build();
    let usages_arr = boa_engine::object::builtins::JsArray::from_iter(
        usages.into_iter().map(|u| JsValue::from(js_string!(u))),
        context,
    );

    let obj = ObjectInitializer::with_native_data(KeyHandle(id), context)
        .property(js_string!("type"), js_string!(key_type), Attribute::READONLY)
        .property(js_string!("extractable"), extractable, Attribute::READONLY)
        .property(js_string!("algorithm"), alg_obj, Attribute::READONLY)
        .property(js_string!("usages"), usages_arr, Attribute::READONLY)
        .build();
    Ok(obj.into())
}

fn get_key(store: &Rc<RefCell<KeyStore>>, val: &JsValue) -> JsResult<StoredKey> {
    let obj = val.as_object().ok_or_else(|| {
        JsNativeError::typ().with_message("expected CryptoKey")
    })?;
    let handle = obj
        .downcast_ref::<KeyHandle>()
        .ok_or_else(|| JsNativeError::typ().with_message("expected CryptoKey"))?;
    store
        .borrow()
        .keys
        .get(&handle.0)
        .cloned()
        .ok_or_else(|| JsNativeError::error().with_message("invalid CryptoKey").into())
}

fn resolve_or_reject<F>(context: &mut Context, f: F) -> JsResult<JsValue>
where
    F: FnOnce(&mut Context) -> JsResult<JsValue>,
{
    match f(context) {
        Ok(val) => Ok(JsPromise::resolve(val, context)?.into()),
        Err(err) => Ok(JsPromise::reject(err, context)?.into()),
    }
}

fn hmac_algo(hash: &str) -> JsResult<hmac::Algorithm> {
    match hash.to_ascii_uppercase().as_str() {
        "SHA-256" => Ok(hmac::HMAC_SHA256),
        "SHA-384" => Ok(hmac::HMAC_SHA384),
        "SHA-512" => Ok(hmac::HMAC_SHA512),
        "SHA-1" => Ok(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY),
        _ => Err(JsNativeError::error()
            .with_message(format!("unsupported HMAC hash: {hash}"))
            .into()),
    }
}

fn digest_algo(name: &str) -> JsResult<&'static digest::Algorithm> {
    match name.to_ascii_uppercase().as_str() {
        "SHA-1" => Ok(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        "SHA-256" => Ok(&digest::SHA256),
        "SHA-384" => Ok(&digest::SHA384),
        "SHA-512" => Ok(&digest::SHA512),
        _ => Err(JsNativeError::error()
            .with_message(format!("unsupported digest algorithm: {name}"))
            .into()),
    }
}

/// Register `globalThis.crypto` (`getRandomValues`, `randomUUID`, `subtle`).
pub fn register(context: &mut Context) -> JsResult<()> {
    let state = CryptoState {
        rng: SystemRandom::new(),
        store: Rc::new(RefCell::new(KeyStore::default())),
        ecdh_keys: Rc::new(RefCell::new(HashMap::new())),
    };

    let get_random_values = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, context| {
            let target = args.get_or_undefined(0);
            let obj = target.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("getRandomValues requires a TypedArray")
            })?;
            let ta = JsTypedArray::from_object(obj.clone()).map_err(|_| {
                JsNativeError::typ().with_message("getRandomValues requires an integer TypedArray")
            })?;
            let byte_offset = ta.byte_offset(context)?;
            let byte_length = ta.byte_length(context)?;
            if byte_length > 65536 {
                return Err(JsNativeError::range()
                    .with_message("getRandomValues quota exceeded (max 65536 bytes)")
                    .into());
            }
            let buf_val = ta.buffer(context)?;
            let buf_obj = buf_val.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("TypedArray has no backing buffer")
            })?;
            let ab = JsArrayBuffer::from_object(buf_obj)?;
            let mut data = ab
                .data_mut()
                .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
            st.rng
                .fill(&mut data[byte_offset..byte_offset + byte_length])
                .map_err(|_| JsNativeError::error().with_message("RNG failure"))?;
            Ok(target.clone())
        },
        state.clone(),
    );

    let random_uuid = NativeFunction::from_copy_closure_with_captures(
        |_, _, st, _| {
            let mut bytes = [0u8; 16];
            st.rng
                .fill(&mut bytes)
                .map_err(|_| JsNativeError::error().with_message("RNG failure"))?;
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            let uuid = format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                bytes[0], bytes[1], bytes[2], bytes[3],
                bytes[4], bytes[5],
                bytes[6], bytes[7],
                bytes[8], bytes[9],
                bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
            );
            Ok(JsValue::from(js_string!(uuid)))
        },
        state.clone(),
    );

    let subtle_digest = NativeFunction::from_copy_closure(|_, args, context| {
        resolve_or_reject(context, |ctx| {
            let algo = parse_algo_name(args.get_or_undefined(0), ctx)?;
            let data = extract_bytes(args.get_or_undefined(1), ctx)?;
            let d = digest::digest(digest_algo(&algo)?, &data);
            bytes_to_array_buffer(d.as_ref(), ctx)
        })
    });

    let gen_fn = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let algo_val = args.get_or_undefined(0);
                    let algo_name = parse_algo_name(algo_val, ctx)?;
                    let extractable = args.get_or_undefined(1).to_boolean();
                    let usages = parse_usages(args.get_or_undefined(2), ctx)?;

                    match algo_name.to_ascii_uppercase().as_str() {
                        "AES-GCM" => {
                            let length = algo_val
                                .as_object()
                                .and_then(|o| o.get(js_string!("length"), ctx).ok())
                                .and_then(|v| v.to_u32(ctx).ok())
                                .unwrap_or(256);
                            let byte_len = match length {
                                128 => 16,
                                256 => 32,
                                _ => {
                                    return Err(JsNativeError::error()
                                        .with_message("AES-GCM length must be 128 or 256")
                                        .into());
                                }
                            };
                            let mut raw = vec![0u8; byte_len];
                            st.rng
                                .fill(&mut raw)
                                .map_err(|_| JsNativeError::error().with_message("RNG failure"))?;
                            insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::AesGcm(raw),
                                    extractable,
                                    alg_name: "AES-GCM".to_string(),
                                    usages,
                                },
                                "secret",
                                ctx,
                            )
                        }
                        "HMAC" => {
                            let hash = parse_hash_name(algo_val, ctx)?;
                            let alg = hmac_algo(&hash)?;
                            let mut raw = vec![0u8; 32];
                            st.rng
                                .fill(&mut raw)
                                .map_err(|_| JsNativeError::error().with_message("RNG failure"))?;
                            insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::Hmac { alg, bytes: raw },
                                    extractable,
                                    alg_name: "HMAC".to_string(),
                                    usages,
                                },
                                "secret",
                                ctx,
                            )
                        }
                        "ECDH" => {
                            let priv_key = agreement::EphemeralPrivateKey::generate(
                                &agreement::ECDH_P256,
                                &st.rng,
                            )
                            .map_err(|_| JsNativeError::error().with_message("ECDH keygen failed"))?;
                            let pub_bytes = priv_key
                                .compute_public_key()
                                .map_err(|_| JsNativeError::error().with_message("ECDH pubkey failed"))?
                                .as_ref()
                                .to_vec();

                            let priv_js = insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::EcdhP256Private,
                                    extractable,
                                    alg_name: "ECDH".to_string(),
                                    usages: usages.clone(),
                                },
                                "private",
                                ctx,
                            )?;
                            let priv_id = priv_js
                                .as_object()
                                .unwrap()
                                .downcast_ref::<KeyHandle>()
                                .unwrap()
                                .0;
                            st.ecdh_keys
                                .borrow_mut()
                                .insert(priv_id, Rc::new(RefCell::new(Some(priv_key))));

                            let pub_js = insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::EcdhP256Public(pub_bytes),
                                    extractable: true,
                                    alg_name: "ECDH".to_string(),
                                    usages: Vec::new(),
                                },
                                "public",
                                ctx,
                            )?;

                            let pair = ObjectInitializer::new(ctx)
                                .property(js_string!("privateKey"), priv_js, Attribute::READONLY)
                                .property(js_string!("publicKey"), pub_js, Attribute::READONLY)
                                .build();
                            Ok(pair.into())
                        }
                        "ECDSA" => {
                            let pkcs8 = EcdsaKeyPair::generate_pkcs8(
                                &ECDSA_P256_SHA256_FIXED_SIGNING,
                                &st.rng,
                            )
                            .map_err(|_| JsNativeError::error().with_message("ECDSA keygen failed"))?;
                            let kp = EcdsaKeyPair::from_pkcs8(
                                &ECDSA_P256_SHA256_FIXED_SIGNING,
                                pkcs8.as_ref(),
                                &st.rng,
                            )
                            .map_err(|_| JsNativeError::error().with_message("ECDSA parse failed"))?;
                            let pub_bytes = kp.public_key().as_ref().to_vec();

                            let priv_js = insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::EcdsaP256Private(pkcs8.as_ref().to_vec()),
                                    extractable,
                                    alg_name: "ECDSA".to_string(),
                                    usages: usages.clone(),
                                },
                                "private",
                                ctx,
                            )?;
                            let pub_js = insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::EcdsaP256Public(pub_bytes),
                                    extractable: true,
                                    alg_name: "ECDSA".to_string(),
                                    usages: vec!["verify".to_string()],
                                },
                                "public",
                                ctx,
                            )?;
                            let pair = ObjectInitializer::new(ctx)
                                .property(js_string!("privateKey"), priv_js, Attribute::READONLY)
                                .property(js_string!("publicKey"), pub_js, Attribute::READONLY)
                                .build();
                            Ok(pair.into())
                        }
                        "ED25519" => {
                            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&st.rng)
                                .map_err(|_| JsNativeError::error().with_message("Ed25519 keygen failed"))?;
                            let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
                                .map_err(|_| JsNativeError::error().with_message("Ed25519 parse failed"))?;
                            let pub_bytes = kp.public_key().as_ref().to_vec();

                            let priv_js = insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::Ed25519Private(pkcs8.as_ref().to_vec()),
                                    extractable,
                                    alg_name: "Ed25519".to_string(),
                                    usages: usages.clone(),
                                },
                                "private",
                                ctx,
                            )?;
                            let pub_js = insert_key(
                                &st.store,
                                StoredKey {
                                    material: KeyMaterial::Ed25519Public(pub_bytes),
                                    extractable: true,
                                    alg_name: "Ed25519".to_string(),
                                    usages: vec!["verify".to_string()],
                                },
                                "public",
                                ctx,
                            )?;
                            let pair = ObjectInitializer::new(ctx)
                                .property(js_string!("privateKey"), priv_js, Attribute::READONLY)
                                .property(js_string!("publicKey"), pub_js, Attribute::READONLY)
                                .build();
                            Ok(pair.into())
                        }
                        _ => Err(JsNativeError::error()
                            .with_message(format!("unsupported generateKey algorithm: {algo_name}"))
                            .into()),
                    }
                })
            },
            state.clone(),
        );

        let subtle_import_key = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let format = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
                    let raw = extract_bytes(args.get_or_undefined(1), ctx)?;
                    let algo_val = args.get_or_undefined(2);
                    let algo_name = parse_algo_name(algo_val, ctx)?;
                    let extractable = args.get_or_undefined(3).to_boolean();
                    let usages = parse_usages(args.get_or_undefined(4), ctx)?;

                    let (material, key_type) = match (format.as_str(), algo_name.to_ascii_uppercase().as_str()) {
                        ("raw", "AES-GCM") => {
                            if raw.len() != 16 && raw.len() != 32 {
                                return Err(JsNativeError::error()
                                    .with_message("AES-GCM key must be 16 or 32 bytes")
                                    .into());
                            }
                            (KeyMaterial::AesGcm(raw), "secret")
                        }
                        ("raw", "HMAC") => {
                            let hash = parse_hash_name(algo_val, ctx)?;
                            let alg = hmac_algo(&hash)?;
                            (KeyMaterial::Hmac { alg, bytes: raw }, "secret")
                        }
                        ("raw", "HKDF") => (KeyMaterial::Hkdf(raw), "secret"),
                        ("raw", "PBKDF2") => (KeyMaterial::Pbkdf2(raw), "secret"),
                        ("raw", "ECDH") => (KeyMaterial::EcdhP256Public(raw), "public"),
                        ("raw", "ED25519") => (KeyMaterial::Ed25519Public(raw), "public"),
                        ("pkcs8", "ECDSA") => (KeyMaterial::EcdsaP256Private(raw), "private"),
                        ("pkcs8", "ED25519") => (KeyMaterial::Ed25519Private(raw), "private"),
                        _ => {
                            return Err(JsNativeError::error()
                                .with_message(format!("unsupported importKey ({format}, {algo_name})"))
                                .into());
                        }
                    };

                    insert_key(
                        &st.store,
                        StoredKey {
                            material,
                            extractable,
                            alg_name: algo_name,
                            usages,
                        },
                        key_type,
                        ctx,
                    )
                })
            },
            state.clone(),
        );

        let subtle_export_key = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let format = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
                    let key = get_key(&st.store, args.get_or_undefined(1))?;
                    if !key.extractable {
                        return Err(JsNativeError::error()
                            .with_message("key is not extractable")
                            .into());
                    }
                    let bytes = match (&format[..], &key.material) {
                        ("raw", KeyMaterial::AesGcm(b))
                        | ("raw", KeyMaterial::Hmac { bytes: b, .. })
                        | ("raw", KeyMaterial::EcdhP256Public(b))
                        | ("raw", KeyMaterial::EcdsaP256Public(b))
                        | ("raw", KeyMaterial::Ed25519Public(b))
                        | ("pkcs8", KeyMaterial::EcdsaP256Private(b))
                        | ("pkcs8", KeyMaterial::Ed25519Private(b)) => b.clone(),
                        _ => {
                            return Err(JsNativeError::error()
                                .with_message(format!("unsupported exportKey format `{format}`"))
                                .into());
                        }
                    };
                    bytes_to_array_buffer(&bytes, ctx)
                })
            },
            state.clone(),
        );

        let subtle_encrypt = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let algo_val = args.get_or_undefined(0);
                    let algo_name = parse_algo_name(algo_val, ctx)?;
                    if !algo_name.eq_ignore_ascii_case("AES-GCM") {
                        return Err(JsNativeError::error()
                            .with_message(format!("unsupported encrypt algorithm: {algo_name}"))
                            .into());
                    }
                    let key = get_key(&st.store, args.get_or_undefined(1))?;
                    let KeyMaterial::AesGcm(key_bytes) = key.material else {
                        return Err(JsNativeError::error().with_message("expected AES-GCM key").into());
                    };
                    let algo_obj = algo_val.as_object().ok_or_else(|| {
                        JsNativeError::typ().with_message("AES-GCM requires algorithm object with iv")
                    })?;
                    let iv_bytes = extract_bytes(&algo_obj.get(js_string!("iv"), ctx)?, ctx)?;
                    let aad_val = algo_obj.get(js_string!("additionalData"), ctx)?;
                    let aad_bytes = if aad_val.is_undefined() {
                        Vec::new()
                    } else {
                        extract_bytes(&aad_val, ctx)?
                    };
                    let mut plaintext = extract_bytes(args.get_or_undefined(2), ctx)?;

                    let cipher_alg = if key_bytes.len() == 16 {
                        &AES_128_GCM
                    } else {
                        &AES_256_GCM
                    };
                    let unbound = UnboundKey::new(cipher_alg, &key_bytes)
                        .map_err(|_| JsNativeError::error().with_message("invalid AES-GCM key"))?;
                    let less_safe = LessSafeKey::new(unbound);
                    let nonce = Nonce::try_assume_unique_for_key(&iv_bytes)
                        .map_err(|_| JsNativeError::error().with_message("AES-GCM iv must be 12 bytes"))?;
                    less_safe
                        .seal_in_place_append_tag(nonce, Aad::from(&aad_bytes), &mut plaintext)
                        .map_err(|_| JsNativeError::error().with_message("AES-GCM encryption failed"))?;
                    bytes_to_array_buffer(&plaintext, ctx)
                })
            },
            state.clone(),
        );

        let subtle_decrypt = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let algo_val = args.get_or_undefined(0);
                    let algo_name = parse_algo_name(algo_val, ctx)?;
                    if !algo_name.eq_ignore_ascii_case("AES-GCM") {
                        return Err(JsNativeError::error()
                            .with_message(format!("unsupported decrypt algorithm: {algo_name}"))
                            .into());
                    }
                    let key = get_key(&st.store, args.get_or_undefined(1))?;
                    let KeyMaterial::AesGcm(key_bytes) = key.material else {
                        return Err(JsNativeError::error().with_message("expected AES-GCM key").into());
                    };
                    let algo_obj = algo_val.as_object().ok_or_else(|| {
                        JsNativeError::typ().with_message("AES-GCM requires algorithm object with iv")
                    })?;
                    let iv_bytes = extract_bytes(&algo_obj.get(js_string!("iv"), ctx)?, ctx)?;
                    let aad_val = algo_obj.get(js_string!("additionalData"), ctx)?;
                    let aad_bytes = if aad_val.is_undefined() {
                        Vec::new()
                    } else {
                        extract_bytes(&aad_val, ctx)?
                    };
                    let mut ciphertext = extract_bytes(args.get_or_undefined(2), ctx)?;

                    let cipher_alg = if key_bytes.len() == 16 {
                        &AES_128_GCM
                    } else {
                        &AES_256_GCM
                    };
                    let unbound = UnboundKey::new(cipher_alg, &key_bytes)
                        .map_err(|_| JsNativeError::error().with_message("invalid AES-GCM key"))?;
                    let less_safe = LessSafeKey::new(unbound);
                    let nonce = Nonce::try_assume_unique_for_key(&iv_bytes)
                        .map_err(|_| JsNativeError::error().with_message("AES-GCM iv must be 12 bytes"))?;
                    let pt = less_safe
                        .open_in_place(nonce, Aad::from(&aad_bytes), &mut ciphertext)
                        .map_err(|_| JsNativeError::error().with_message("AES-GCM decryption failed"))?;
                    bytes_to_array_buffer(pt, ctx)
                })
            },
            state.clone(),
        );

        let subtle_sign = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let key = get_key(&st.store, args.get_or_undefined(1))?;
                    let data = extract_bytes(args.get_or_undefined(2), ctx)?;
                    match key.material {
                        KeyMaterial::Hmac { alg, bytes } => {
                            let k = hmac::Key::new(alg, &bytes);
                            let tag = hmac::sign(&k, &data);
                            bytes_to_array_buffer(tag.as_ref(), ctx)
                        }
                        KeyMaterial::EcdsaP256Private(pkcs8) => {
                            let kp = EcdsaKeyPair::from_pkcs8(
                                &ECDSA_P256_SHA256_FIXED_SIGNING,
                                &pkcs8,
                                &st.rng,
                            )
                            .map_err(|_| JsNativeError::error().with_message("invalid ECDSA key"))?;
                            let sig = kp
                                .sign(&st.rng, &data)
                                .map_err(|_| JsNativeError::error().with_message("ECDSA sign failed"))?;
                            bytes_to_array_buffer(sig.as_ref(), ctx)
                        }
                        KeyMaterial::Ed25519Private(pkcs8) => {
                            let kp = Ed25519KeyPair::from_pkcs8(&pkcs8)
                                .map_err(|_| JsNativeError::error().with_message("invalid Ed25519 key"))?;
                            let sig = kp.sign(&data);
                            bytes_to_array_buffer(sig.as_ref(), ctx)
                        }
                        _ => Err(JsNativeError::error()
                            .with_message("key does not support sign")
                            .into()),
                    }
                })
            },
            state.clone(),
        );

        let subtle_verify = NativeFunction::from_copy_closure_with_captures(
            |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let key = get_key(&st.store, args.get_or_undefined(1))?;
                    let sig = extract_bytes(args.get_or_undefined(2), ctx)?;
                    let data = extract_bytes(args.get_or_undefined(3), ctx)?;
                    let valid = match key.material {
                        KeyMaterial::Hmac { alg, bytes } => {
                            let k = hmac::Key::new(alg, &bytes);
                            hmac::verify(&k, &data, &sig).is_ok()
                        }
                        KeyMaterial::EcdsaP256Public(pub_bytes) => {
                            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pub_bytes)
                                .verify(&data, &sig)
                                .is_ok()
                        }
                        KeyMaterial::Ed25519Public(pub_bytes) => {
                            UnparsedPublicKey::new(&ED25519, &pub_bytes)
                                .verify(&data, &sig)
                                .is_ok()
                        }
                        _ => {
                            return Err(JsNativeError::error()
                                .with_message("key does not support verify")
                                .into());
                        }
                    };
                    Ok(JsValue::from(valid))
                })
            },
            state.clone(),
        );

        let derive_bits_impl = |algo_val: &JsValue,
                              base_key_val: &JsValue,
                              length_bits: usize,
                              st: &CryptoState,
                              ctx: &mut Context|
                              -> JsResult<Vec<u8>> {
            let algo_name = parse_algo_name(algo_val, ctx)?;
            let base_key = get_key(&st.store, base_key_val)?;
            let byte_len = length_bits / 8;

            match algo_name.to_ascii_uppercase().as_str() {
                "ECDH" => {
                    let priv_id = base_key_val
                        .as_object()
                        .and_then(|o| o.downcast_ref::<KeyHandle>().map(|h| h.0))
                        .ok_or_else(|| JsNativeError::typ().with_message("expected CryptoKey"))?;
                    let slot = st
                        .ecdh_keys
                        .borrow()
                        .get(&priv_id)
                        .cloned()
                        .ok_or_else(|| {
                            JsNativeError::error().with_message("ECDH private key unavailable")
                        })?;
                        let priv_key = slot
                            .borrow_mut()
                            .take()
                            .ok_or_else(|| JsNativeError::error().with_message("ECDH key already consumed"))?;
                        let algo_obj = algo_val.as_object().ok_or_else(|| {
                            JsNativeError::typ().with_message("ECDH requires public key in algorithm")
                        })?;
                        let pub_key_val = algo_obj.get(js_string!("public"), ctx)?;
                        let pub_key = get_key(&st.store, &pub_key_val)?;
                        let KeyMaterial::EcdhP256Public(pub_bytes) = pub_key.material else {
                            return Err(JsNativeError::error().with_message("expected ECDH public key").into());
                        };
                        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &pub_bytes);
                        let shared = agreement::agree_ephemeral(priv_key, &peer, |secret| {
                            Ok::<Vec<u8>, JsError>(secret[..byte_len.min(secret.len())].to_vec())
                        })
                        .map_err(|_| JsNativeError::error().with_message("ECDH agreement failed"))??;
                        Ok(shared)
                    }
                    "HKDF" => {
                        let KeyMaterial::Hkdf(ikm) = base_key.material else {
                            return Err(JsNativeError::error().with_message("expected HKDF key").into());
                        };
                        let algo_obj = algo_val.as_object().ok_or_else(|| {
                            JsNativeError::typ().with_message("HKDF requires algorithm object")
                        })?;
                        let hash = parse_hash_name(algo_val, ctx)?;
                        let hkdf_alg = match hash.to_ascii_uppercase().as_str() {
                            "SHA-256" => hkdf::HKDF_SHA256,
                            "SHA-384" => hkdf::HKDF_SHA384,
                            "SHA-512" => hkdf::HKDF_SHA512,
                            _ => {
                                return Err(JsNativeError::error()
                                    .with_message(format!("unsupported HKDF hash: {hash}"))
                                    .into());
                            }
                        };
                        let salt_bytes = extract_bytes(&algo_obj.get(js_string!("salt"), ctx)?, ctx)?;
                        let info_bytes = extract_bytes(&algo_obj.get(js_string!("info"), ctx)?, ctx)?;
                        let salt = hkdf::Salt::new(hkdf_alg, &salt_bytes);
                        let prk = salt.extract(&ikm);
                        let info_slice = [info_bytes.as_slice()];
                        struct Len(usize);
                        impl hkdf::KeyType for Len {
                            fn len(&self) -> usize {
                                self.0
                            }
                        }
                        let okm = prk
                            .expand(&info_slice, Len(byte_len))
                            .map_err(|_| JsNativeError::error().with_message("HKDF expand failed"))?;
                        let mut out = vec![0u8; byte_len];
                        okm.fill(&mut out)
                            .map_err(|_| JsNativeError::error().with_message("HKDF fill failed"))?;
                        Ok(out)
                    }
                    "PBKDF2" => {
                        let KeyMaterial::Pbkdf2(pw) = base_key.material else {
                            return Err(JsNativeError::error().with_message("expected PBKDF2 key").into());
                        };
                        let algo_obj = algo_val.as_object().ok_or_else(|| {
                            JsNativeError::typ().with_message("PBKDF2 requires algorithm object")
                        })?;
                        let hash = parse_hash_name(algo_val, ctx)?;
                        let pbkdf2_alg = match hash.to_ascii_uppercase().as_str() {
                            "SHA-256" => pbkdf2::PBKDF2_HMAC_SHA256,
                            "SHA-384" => pbkdf2::PBKDF2_HMAC_SHA384,
                            "SHA-512" => pbkdf2::PBKDF2_HMAC_SHA512,
                            _ => {
                                return Err(JsNativeError::error()
                                    .with_message(format!("unsupported PBKDF2 hash: {hash}"))
                                    .into());
                            }
                        };
                        let salt_bytes = extract_bytes(&algo_obj.get(js_string!("salt"), ctx)?, ctx)?;
                        let iterations = algo_obj
                            .get(js_string!("iterations"), ctx)?
                            .to_u32(ctx)?;
                        let nonzero = std::num::NonZeroU32::new(iterations).ok_or_else(|| {
                            JsNativeError::range().with_message("PBKDF2 iterations must be > 0")
                        })?;
                        let mut out = vec![0u8; byte_len];
                        pbkdf2::derive(pbkdf2_alg, nonzero, &salt_bytes, &pw, &mut out);
                        Ok(out)
                    }
                    _ => Err(JsNativeError::error()
                        .with_message(format!("unsupported derive algorithm: {algo_name}"))
                        .into()),
                }
        };

        let derive_bits_fn = NativeFunction::from_copy_closure_with_captures(
            move |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let length_bits = args.get_or_undefined(2).to_u32(ctx)? as usize;
                    let bytes = derive_bits_impl(
                        args.get_or_undefined(0),
                        args.get_or_undefined(1),
                        length_bits,
                        st,
                        ctx,
                    )?;
                    bytes_to_array_buffer(&bytes, ctx)
                })
            },
            state.clone(),
        );

        let derive_key_fn = NativeFunction::from_copy_closure_with_captures(
            move |_, args, st, context| {
                resolve_or_reject(context, |ctx| {
                    let derived_algo = args.get_or_undefined(2);
                    let derived_name = parse_algo_name(derived_algo, ctx)?;
                    let extractable = args.get_or_undefined(3).to_boolean();
                    let usages = parse_usages(args.get_or_undefined(4), ctx)?;

                    let length_bits = derived_algo
                        .as_object()
                        .and_then(|o| o.get(js_string!("length"), ctx).ok())
                        .and_then(|v| v.to_u32(ctx).ok())
                        .unwrap_or(256) as usize;

                    let raw = derive_bits_impl(
                        args.get_or_undefined(0),
                        args.get_or_undefined(1),
                        length_bits,
                        st,
                        ctx,
                    )?;

                        let material = match derived_name.to_ascii_uppercase().as_str() {
                            "AES-GCM" => KeyMaterial::AesGcm(raw),
                            "HMAC" => {
                                let hash = parse_hash_name(derived_algo, ctx)?;
                                KeyMaterial::Hmac {
                                    alg: hmac_algo(&hash)?,
                                    bytes: raw,
                                }
                            }
                            _ => {
                                return Err(JsNativeError::error()
                                    .with_message(format!("unsupported derived key algorithm: {derived_name}"))
                                    .into());
                            }
                        };

                        insert_key(
                            &st.store,
                            StoredKey {
                                material,
                                extractable,
                                alg_name: derived_name,
                                usages,
                            },
                            "secret",
                            ctx,
                        )
                })
            },
            state.clone(),
        );

        let subtle = ObjectInitializer::new(context)
            .function(subtle_digest, js_string!("digest"), 2)
            .function(gen_fn, js_string!("generateKey"), 3)
            .function(subtle_import_key, js_string!("importKey"), 5)
            .function(subtle_export_key, js_string!("exportKey"), 2)
            .function(subtle_encrypt, js_string!("encrypt"), 3)
            .function(subtle_decrypt, js_string!("decrypt"), 3)
            .function(subtle_sign, js_string!("sign"), 3)
            .function(subtle_verify, js_string!("verify"), 4)
            .function(derive_bits_fn, js_string!("deriveBits"), 3)
            .function(derive_key_fn, js_string!("deriveKey"), 5)
            .build();

        let crypto = ObjectInitializer::new(context)
            .function(get_random_values, js_string!("getRandomValues"), 1)
            .function(random_uuid, js_string!("randomUUID"), 0)
            .property(js_string!("subtle"), subtle, Attribute::READONLY)
            .build();

        context.register_global_property(
            js_string!("crypto"),
            crypto,
            Attribute::WRITABLE | Attribute::CONFIGURABLE,
        )?;
        Ok(())
}
