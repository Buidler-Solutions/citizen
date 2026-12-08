use citizen_pqsign::HybridSigningKey;
use ed25519_dalek::{SigningKey, VerifyingKey};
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
}

impl Scheme {
    fn label(&self) -> &'static str {
        match self {
            Scheme::Ed25519 => "ed25519",
            Scheme::HybridEd25519MlDsa65 => "hybrid-ed25519-mldsa65",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "ed25519" => Ok(Scheme::Ed25519),
            "hybrid-ed25519-mldsa65" => Ok(Scheme::HybridEd25519MlDsa65),
            other => Err(format!(
                "unsupported scheme '{other}'; expected ed25519 or hybrid-ed25519-mldsa65\n\n{}",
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
struct GeneratedKeys {
    validator_id: String,
    scheme: Scheme,
    public_key_hex: String,
    signing_key_hex: String,
    hybrid: Option<HybridKeys>,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let options = parse_args(env::args().skip(1))?;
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
    "Usage: cargo run -p citizen-validator-keygen -- --validator-id <ID> [--scheme <SCHEME>] [--output-json <PATH>]\n\
\n\
Options:\n\
  --validator-id <ID>    Validator identifier to tag in output\n\
  --scheme <SCHEME>      ed25519 (default) or hybrid-ed25519-mldsa65\n\
  --output-json <PATH>   Optional JSON output file (written with 0600 permissions on Unix)\n\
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
    fn generates_ed25519_keys_by_default() {
        let keys = generate_keys("validator-alpha", Scheme::Ed25519);
        assert_eq!(keys.scheme, Scheme::Ed25519);
        assert!(keys.hybrid.is_none());
        assert_eq!(keys.public_key_hex.len(), 64);
    }
}
