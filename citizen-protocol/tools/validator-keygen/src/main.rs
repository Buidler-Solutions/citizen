use citizen_pqsign::{HybridSigningKey, SlhDsaSigningKey};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use rand_core::OsRng as DalekOsRng;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scheme {
    Ed25519,
    HybridEd25519MlDsa65,
    SlhDsa128s,
}

impl Scheme {
    fn label(&self) -> &'static str {
        match self {
            Scheme::Ed25519 => "ed25519",
            Scheme::HybridEd25519MlDsa65 => "hybrid-ed25519-mldsa65",
            Scheme::SlhDsa128s => "slhdsa-128s",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "ed25519" => Ok(Scheme::Ed25519),
            "hybrid-ed25519-mldsa65" => Ok(Scheme::HybridEd25519MlDsa65),
            "slhdsa-128s" => Ok(Scheme::SlhDsa128s),
            other => Err(format!(
                "unsupported scheme '{other}'; expected ed25519, hybrid-ed25519-mldsa65, or slhdsa-128s\n\n{}",
                usage_text()
            )),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    validator_id: String,
    output_json: Option<PathBuf>,
    scheme: Scheme,
}

#[derive(Debug)]
struct HybridKeys {
    mldsa_signing_key_hex: String,
    mldsa_public_key_hex: String,
    hybrid_public_key_hex: String,
    hybrid_did: String,
}

#[derive(Debug)]
struct SlhDsaKeys {
    signing_key_hex: String,
    public_key_hex: String,
}

#[derive(Debug)]
struct GeneratedKeys {
    validator_id: String,
    scheme: Scheme,
    public_key_hex: String,
    signing_key_hex: String,
    hybrid: Option<HybridKeys>,
    slhdsa: Option<SlhDsaKeys>,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("sign-manifest") {
        args.next();
        let options = parse_manifest_args(args)?;
        return run_sign_manifest(&options);
    }

    let options = parse_args(args)?;
    let generated = generate_keys(&options.validator_id, options.scheme);

    if let Some(output_path) = options.output_json {
        write_output_json(&output_path, &generated)?;
        println!("Wrote keypair JSON to {}", output_path.display());
    }

    print_summary(&generated);
    Ok(())
}

fn parse_args<I>(args: I) -> Result<Options, String>
where
    I: IntoIterator<Item = String>,
{
    let mut validator_id: Option<String> = None;
    let mut output_json: Option<PathBuf> = None;
    let mut scheme = Scheme::Ed25519;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--validator-id" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --validator-id".to_string())?;
                validator_id = Some(value);
            }
            "--output-json" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --output-json".to_string())?;
                output_json = Some(PathBuf::from(value));
            }
            "--scheme" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --scheme".to_string())?;
                scheme = Scheme::parse(&value)?;
            }
            "-h" | "--help" => {
                print_usage();
                process::exit(0);
            }
            _ => {
                return Err(format!("unknown argument '{arg}'\n\n{}", usage_text()));
            }
        }
    }

    let validator_id =
        validator_id.ok_or_else(|| format!("--validator-id is required\n\n{}", usage_text()))?;

    Ok(Options {
        validator_id,
        output_json,
        scheme,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ManifestOptions {
    payload: PathBuf,
    scheme: Scheme,
    signing_key_hex: String,
    mldsa_signing_key_hex: Option<String>,
}

fn parse_manifest_args<I>(args: I) -> Result<ManifestOptions, String>
where
    I: IntoIterator<Item = String>,
{
    let mut payload: Option<PathBuf> = None;
    let mut scheme = Scheme::Ed25519;
    let mut signing_key_hex: Option<String> = None;
    let mut mldsa_signing_key_hex: Option<String> = None;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--payload" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --payload".to_string())?;
                payload = Some(PathBuf::from(value));
            }
            "--scheme" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --scheme".to_string())?;
                scheme = Scheme::parse(&value)?;
            }
            "--signing-key-hex" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --signing-key-hex".to_string())?;
                signing_key_hex = Some(value);
            }
            "--mldsa-signing-key-hex" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "missing value for --mldsa-signing-key-hex".to_string())?;
                mldsa_signing_key_hex = Some(value);
            }
            "-h" | "--help" => {
                print_usage();
                process::exit(0);
            }
            _ => {
                return Err(format!("unknown argument '{arg}'\n\n{}", usage_text()));
            }
        }
    }

    Ok(ManifestOptions {
        payload: payload
            .ok_or_else(|| format!("--payload is required for sign-manifest\n\n{}", usage_text()))?,
        scheme,
        signing_key_hex: signing_key_hex.ok_or_else(|| {
            format!(
                "--signing-key-hex is required for sign-manifest\n\n{}",
                usage_text()
            )
        })?,
        mldsa_signing_key_hex,
    })
}

fn decode_ed25519_seed(seed_hex: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(seed_hex)
        .map_err(|err| format!("invalid ed25519 signing key hex: {err}"))?;
    let seed: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "ed25519 signing key must be 32 bytes of hex".to_string())?;
    Ok(seed)
}

/// Prints one `ManifestSignature` object, ready to append to a signed manifest:
///
/// ```text
/// {"key_id":"<hex>","algorithm":"<scheme>","signature":"<sig>"}
/// ```
fn run_sign_manifest(options: &ManifestOptions) -> Result<(), String> {
    let signature = build_manifest_signature(options)?;
    let encoded = serde_json::to_string(&signature)
        .map_err(|err| format!("failed to serialize manifest signature: {err}"))?;
    println!("{encoded}");
    Ok(())
}

fn build_manifest_signature(options: &ManifestOptions) -> Result<serde_json::Value, String> {
    let raw = fs::read_to_string(&options.payload).map_err(|err| {
        format!(
            "failed to read payload {}: {err}",
            options.payload.display()
        )
    })?;
    let payload: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|err| format!("payload is not valid JSON: {err}"))?;
    let canonical = citizen_crypto::canonical_json(&payload).into_bytes();

    let signature = match options.scheme {
        Scheme::Ed25519 => {
            let seed = decode_ed25519_seed(&options.signing_key_hex)?;
            let signing_key = SigningKey::from_bytes(&seed);
            serde_json::json!({
                "key_id": hex::encode(signing_key.verifying_key().to_bytes()),
                "algorithm": options.scheme.label(),
                "signature": hex::encode(signing_key.sign(&canonical).to_bytes()),
            })
        }
        Scheme::HybridEd25519MlDsa65 => {
            let mldsa_signing_key_hex = options.mldsa_signing_key_hex.as_deref().ok_or_else(|| {
                format!(
                    "hybrid sign-manifest requires --mldsa-signing-key-hex\n\n{}",
                    usage_text()
                )
            })?;
            let key = HybridSigningKey::from_seeds(
                &options.signing_key_hex,
                mldsa_signing_key_hex,
            )
            .map_err(|err| format!("invalid hybrid signing key: {err}"))?;
            serde_json::json!({
                "key_id": key.verifying_key().public_key_hex(),
                "algorithm": options.scheme.label(),
                "signature": citizen_pqsign::sign_hybrid(
                    &key,
                    citizen_pqsign::MANIFEST_SIGNING_DOMAIN,
                    &canonical,
                ),
            })
        }
        Scheme::SlhDsa128s => {
            return Err(format!(
                "slhdsa-128s signs checkpoint anchors, not admission manifests\n\n{}",
                usage_text()
            ));
        }
    };

    Ok(signature)
}

fn generate_keys(validator_id: &str, scheme: Scheme) -> GeneratedKeys {
    match scheme {
        Scheme::Ed25519 => {
            let mut rng = DalekOsRng;
            let signing_key = SigningKey::generate(&mut rng);
            let verifying_key: VerifyingKey = signing_key.verifying_key();
            GeneratedKeys {
                validator_id: validator_id.to_string(),
                scheme,
                public_key_hex: hex::encode(verifying_key.to_bytes()),
                signing_key_hex: hex::encode(signing_key.to_bytes()),
                hybrid: None,
                slhdsa: None,
            }
        }
        Scheme::HybridEd25519MlDsa65 => {
            let key = HybridSigningKey::generate();
            let verifying_key = key.verifying_key();
            GeneratedKeys {
                validator_id: validator_id.to_string(),
                scheme,
                public_key_hex: verifying_key.ed25519_public_key_hex(),
                signing_key_hex: key.ed25519_seed_hex(),
                hybrid: Some(HybridKeys {
                    mldsa_signing_key_hex: key.mldsa_seed_hex(),
                    mldsa_public_key_hex: verifying_key.mldsa_public_key_hex(),
                    hybrid_public_key_hex: verifying_key.public_key_hex(),
                    hybrid_did: verifying_key.to_did(),
                }),
                slhdsa: None,
            }
        }
        Scheme::SlhDsa128s => {
            let key = SlhDsaSigningKey::generate();
            let verifying_key = key.verifying_key();
            GeneratedKeys {
                validator_id: validator_id.to_string(),
                scheme,
                public_key_hex: verifying_key.public_key_hex(),
                signing_key_hex: key.seed_hex(),
                hybrid: None,
                slhdsa: Some(SlhDsaKeys {
                    signing_key_hex: key.seed_hex(),
                    public_key_hex: verifying_key.public_key_hex(),
                }),
            }
        }
    }
}

fn write_output_json(path: &Path, keys: &GeneratedKeys) -> Result<(), String> {
    let mut payload = serde_json::Map::new();
    payload.insert(
        "validator_id".to_string(),
        serde_json::Value::String(keys.validator_id.clone()),
    );
    payload.insert(
        "signing_scheme".to_string(),
        serde_json::Value::String(keys.scheme.label().to_string()),
    );
    payload.insert(
        "public_key_hex".to_string(),
        serde_json::Value::String(keys.public_key_hex.clone()),
    );
    payload.insert(
        "signing_key_hex".to_string(),
        serde_json::Value::String(keys.signing_key_hex.clone()),
    );
    if let Some(hybrid) = &keys.hybrid {
        payload.insert(
            "mldsa_signing_key_hex".to_string(),
            serde_json::Value::String(hybrid.mldsa_signing_key_hex.clone()),
        );
        payload.insert(
            "mldsa_public_key_hex".to_string(),
            serde_json::Value::String(hybrid.mldsa_public_key_hex.clone()),
        );
        payload.insert(
            "hybrid_public_key_hex".to_string(),
            serde_json::Value::String(hybrid.hybrid_public_key_hex.clone()),
        );
        payload.insert(
            "hybrid_did".to_string(),
            serde_json::Value::String(hybrid.hybrid_did.clone()),
        );
    }
    if let Some(slhdsa) = &keys.slhdsa {
        payload.insert(
            "slhdsa_signing_key_hex".to_string(),
            serde_json::Value::String(slhdsa.signing_key_hex.clone()),
        );
        payload.insert(
            "slhdsa_public_key_hex".to_string(),
            serde_json::Value::String(slhdsa.public_key_hex.clone()),
        );
    }
    let payload = serde_json::Value::Object(payload);

    let bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|err| format!("failed to serialize output JSON: {err}"))?;

    fs::write(path, bytes).map_err(|err| format!("failed to write {}: {err}", path.display()))?;
    set_owner_only_permissions(path)?;
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let mut perms = fs::metadata(path)
        .map_err(|err| format!("failed to read file metadata for {}: {err}", path.display()))?
        .permissions();
    perms.set_mode(0o600);
    fs::set_permissions(path, perms).map_err(|err| {
        format!(
            "failed to set file permissions on {}: {err}",
            path.display()
        )
    })
}

#[cfg(not(unix))]
fn set_owner_only_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn print_summary(keys: &GeneratedKeys) {
    println!("validator_id={}", keys.validator_id);
    println!("signing_scheme={}", keys.scheme.label());
    println!("public_key_hex={}", keys.public_key_hex);
    println!("signing_key_hex={}", keys.signing_key_hex);
    if let Some(hybrid) = &keys.hybrid {
        println!("mldsa_signing_key_hex={}", hybrid.mldsa_signing_key_hex);
        println!("mldsa_public_key_hex={}", hybrid.mldsa_public_key_hex);
        println!("hybrid_public_key_hex={}", hybrid.hybrid_public_key_hex);
        println!("hybrid_did={}", hybrid.hybrid_did);
    }
    if let Some(slhdsa) = &keys.slhdsa {
        println!("slhdsa_signing_key_hex={}", slhdsa.signing_key_hex);
        println!("slhdsa_public_key_hex={}", slhdsa.public_key_hex);
    }
    println!();
    println!("Node config snippet:");
    println!("validator_id = \"{}\"", keys.validator_id);
    println!("signing_scheme = \"{}\"", keys.scheme.label());
    println!("signing_key_hex = \"{}\"", keys.signing_key_hex);
    if let Some(hybrid) = &keys.hybrid {
        println!("mldsa_signing_key_hex = \"{}\"", hybrid.mldsa_signing_key_hex);
    }
    eprintln!("warning: keep signing_key_hex secret and never commit it");
}

fn print_usage() {
    println!("{}", usage_text());
}

fn usage_text() -> &'static str {
    "Usage (key generation):\n\
     \x20 cargo run -p citizen-validator-keygen -- --validator-id <ID> [--scheme <SCHEME>] [--output-json <PATH>]\n\
\n\
Usage (manifest signing):\n\
     \x20 cargo run -p citizen-validator-keygen -- sign-manifest --payload <PAYLOAD_JSON> \\\n\
     \x20     [--scheme <SCHEME>] --signing-key-hex <ED25519_SEED_HEX> [--mldsa-signing-key-hex <HEX>]\n\
\n\
Options:\n\
  --validator-id <ID>    Validator identifier to tag in output\n\
  --scheme <SCHEME>      ed25519 (default), hybrid-ed25519-mldsa65, or slhdsa-128s (checkpoint anchors)\n\
  --output-json <PATH>   Optional JSON output file (written with 0600 permissions on Unix)\n\
  --payload <PATH>       Manifest payload JSON to sign (sign-manifest mode)\n\
  --signing-key-hex <HEX>\n\
                         Ed25519 seed hex: signing key for keygen output, manifest signer in sign-manifest mode\n\
  --mldsa-signing-key-hex <HEX>\n\
                         ML-DSA-65 seed hex, required for hybrid manifest signatures\n\
  -h, --help             Show this help text"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_requires_validator_id() {
        let err = parse_args(Vec::<String>::new()).expect_err("validator-id should be required");
        assert!(err.contains("--validator-id is required"));
    }

    #[test]
    fn parse_args_supports_output_json() {
        let options = parse_args(vec![
            "--validator-id".to_string(),
            "validator-alpha".to_string(),
            "--output-json".to_string(),
            "./keys.json".to_string(),
        ])
        .expect("args should parse");

        assert_eq!(
            options,
            Options {
                validator_id: "validator-alpha".to_string(),
                output_json: Some(PathBuf::from("./keys.json")),
                scheme: Scheme::Ed25519,
            }
        );
    }

    #[test]
    fn parse_args_supports_hybrid_scheme() {
        let options = parse_args(vec![
            "--validator-id".to_string(),
            "validator-alpha".to_string(),
            "--scheme".to_string(),
            "hybrid-ed25519-mldsa65".to_string(),
        ])
        .expect("hybrid scheme should parse");
        assert_eq!(options.scheme, Scheme::HybridEd25519MlDsa65);
    }

    #[test]
    fn parse_args_rejects_unknown_scheme() {
        let err = parse_args(vec![
            "--validator-id".to_string(),
            "validator-alpha".to_string(),
            "--scheme".to_string(),
            "rsa-3072".to_string(),
        ])
        .expect_err("unknown scheme must fail");
        assert!(err.contains("unsupported scheme"));
    }

    #[test]
    fn generates_hybrid_keys_with_did_and_mldsa_material() {
        let keys = generate_keys("validator-alpha", Scheme::HybridEd25519MlDsa65);
        assert_eq!(keys.scheme, Scheme::HybridEd25519MlDsa65);
        assert_eq!(keys.public_key_hex.len(), 64);
        assert_eq!(keys.signing_key_hex.len(), 64);
        let hybrid = keys.hybrid.expect("hybrid material");
        assert_eq!(hybrid.mldsa_signing_key_hex.len(), 64);
        assert_eq!(hybrid.mldsa_public_key_hex.len(), 1952 * 2);
        assert_eq!(hybrid.hybrid_public_key_hex.len(), (32 + 1952) * 2);
        assert!(hybrid
            .hybrid_did
            .starts_with("did:key:hybrid-ed25519-mldsa65:"));
    }

    #[test]
    fn parse_args_supports_slhdsa_scheme() {
        let options = parse_args(vec![
            "--validator-id".to_string(),
            "anchor-1".to_string(),
            "--scheme".to_string(),
            "slhdsa-128s".to_string(),
        ])
        .expect("slhdsa scheme should parse");
        assert_eq!(options.scheme, Scheme::SlhDsa128s);
    }

    #[test]
    fn generates_slhdsa_checkpoint_anchor_keys() {
        let keys = generate_keys("anchor-1", Scheme::SlhDsa128s);
        assert_eq!(keys.scheme, Scheme::SlhDsa128s);
        assert!(keys.hybrid.is_none());
        assert_eq!(keys.public_key_hex.len(), 64);
        assert_eq!(keys.signing_key_hex.len(), 96);
        let slhdsa = keys.slhdsa.expect("slhdsa material");
        assert_eq!(slhdsa.public_key_hex, keys.public_key_hex);
        assert_eq!(slhdsa.signing_key_hex, keys.signing_key_hex);
    }

    #[test]
    fn generates_ed25519_keys_by_default() {
        let keys = generate_keys("validator-alpha", Scheme::Ed25519);
        assert_eq!(keys.scheme, Scheme::Ed25519);
        assert!(keys.hybrid.is_none());
        assert_eq!(keys.public_key_hex.len(), 64);
    }

    fn temp_payload(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "citizen-manifest-payload-{name}-{}.json",
            std::process::id()
        ));
        let payload = serde_json::json!({
            "network_id": "citizen-localnet",
            "genesis_hash": "genesis",
            "boot_nodes": [],
            "validator_allowlist": [],
            "issued_at": 100,
            "version": 1,
            "manifest_id": "manifest",
        });
        fs::write(&path, payload.to_string()).expect("write payload");
        path
    }

    fn canonical_payload(path: &Path) -> Vec<u8> {
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).expect("read payload"))
                .expect("payload json");
        citizen_crypto::canonical_json(&value).into_bytes()
    }

    #[test]
    fn sign_manifest_emits_verifiable_ed25519_signature() {
        let payload = temp_payload("ed25519");
        let options = ManifestOptions {
            payload: payload.clone(),
            scheme: Scheme::Ed25519,
            signing_key_hex: hex::encode([7u8; 32]),
            mldsa_signing_key_hex: None,
        };

        let signature = build_manifest_signature(&options).expect("signature");
        assert_eq!(signature["algorithm"], "ed25519");
        let key_id = signature["key_id"].as_str().expect("key id");
        let verifying_key = citizen_crypto::parse_verifying_key(key_id).expect("verifying key");
        let signature_bytes =
            hex::decode(signature["signature"].as_str().expect("signature hex")).expect("hex");
        let parsed = ed25519_dalek::Signature::from_slice(&signature_bytes).expect("signature");
        assert!(citizen_crypto::verify_signature(
            &verifying_key,
            &canonical_payload(&payload),
            &parsed
        ));
    }

    #[test]
    fn sign_manifest_emits_hybrid_signature_for_manifest_domain() {
        let payload = temp_payload("hybrid");
        let options = ManifestOptions {
            payload: payload.clone(),
            scheme: Scheme::HybridEd25519MlDsa65,
            signing_key_hex: hex::encode([9u8; 32]),
            mldsa_signing_key_hex: Some(hex::encode([11u8; 32])),
        };

        let signature = build_manifest_signature(&options).expect("signature");
        assert_eq!(signature["algorithm"], "hybrid-ed25519-mldsa65");
        let verifying_key = citizen_pqsign::HybridVerifyingKey::from_public_key_hex(
            signature["key_id"].as_str().expect("key id"),
        )
        .expect("hybrid verifying key");
        let signature_text = signature["signature"].as_str().expect("signature");
        let canonical = canonical_payload(&payload);

        citizen_pqsign::verify_hybrid(
            &verifying_key,
            citizen_pqsign::MANIFEST_SIGNING_DOMAIN,
            &canonical,
            signature_text,
        )
        .expect("manifest domain must verify");
        assert!(citizen_pqsign::verify_hybrid(
            &verifying_key,
            citizen_pqsign::PREVOTE_SIGNING_DOMAIN,
            &canonical,
            signature_text,
        )
        .is_err());
    }

    #[test]
    fn sign_manifest_requires_mldsa_seed_for_hybrid() {
        let options = ManifestOptions {
            payload: temp_payload("hybrid-missing"),
            scheme: Scheme::HybridEd25519MlDsa65,
            signing_key_hex: hex::encode([9u8; 32]),
            mldsa_signing_key_hex: None,
        };

        let err = build_manifest_signature(&options).expect_err("mldsa seed is required");
        assert!(err.contains("--mldsa-signing-key-hex"));
    }

    #[test]
    fn parse_manifest_args_requires_payload_and_signing_key() {
        let err = parse_manifest_args(Vec::<String>::new()).expect_err("payload required");
        assert!(err.contains("--payload is required"));

        let err = parse_manifest_args(vec!["--payload".to_string(), "p.json".to_string()])
            .expect_err("signing key required");
        assert!(err.contains("--signing-key-hex is required"));
    }
}
