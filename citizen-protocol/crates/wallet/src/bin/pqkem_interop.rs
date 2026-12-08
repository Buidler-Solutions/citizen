use citizen_wallet::privacy::{
    unwrap_dek_hybrid_for_reader, wrap_dek_hybrid_for_reader, ReaderKeyring,
};
use serde_json::{json, Value};
use std::io::Read;
use x25519_dalek::{PublicKey, StaticSecret};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("read request from stdin");
    let request: Value = serde_json::from_str(&input).expect("request must be valid json");

    match handle(&request) {
        Ok(response) => println!("{response}"),
        Err(err) => {
            eprintln!("pqkem_interop error: {err}");
            std::process::exit(1);
        }
    }
}

fn handle(request: &Value) -> Result<Value, String> {
    match field(request, "operation")? {
        "keyring" => {
            let keyring = ReaderKeyring::generate();
            Ok(json!({
                "x25519_secret_hex": keyring.x25519_secret_hex(),
                "x25519_public_key_hex": keyring.x25519_public_key_hex(),
                "mlkem_public_key_hex": keyring.mlkem_public_key_hex(),
                "mlkem_private_key_hex": keyring.mlkem_private_key_hex(),
            }))
        }
        "wrap" => {
            let dek = hex_bytes(field(request, "dek_hex")?)?;
            let author_secret = x25519_secret(field(request, "author_x25519_secret_hex")?)?;
            let reader_public = x25519_public(field(request, "reader_x25519_public_key_hex")?)?;
            let wrapped = wrap_dek_hybrid_for_reader(
                &dek,
                &author_secret,
                &reader_public,
                field(request, "reader_mlkem_public_key_hex")?,
                field(request, "wrap_context")?,
                field(request, "reader_did")?,
            )
            .map_err(|err| format!("wrap failed: {err}"))?;
            Ok(json!({ "wrapped_dek_hex": wrapped }))
        }
        "unwrap" => {
            let keyring = ReaderKeyring::from_secrets(
                field(request, "reader_x25519_secret_hex")?,
                field(request, "reader_mlkem_seed_hex")?,
            )
            .map_err(|err| format!("invalid reader keyring: {err}"))?;
            let author_public = x25519_public(field(request, "author_x25519_public_key_hex")?)?;
            let dek = unwrap_dek_hybrid_for_reader(
                field(request, "wrapped_dek_hex")?,
                &keyring,
                &author_public,
                field(request, "wrap_context")?,
                field(request, "reader_did")?,
            )
            .map_err(|err| format!("unwrap failed: {err}"))?;
            Ok(json!({ "dek_hex": hex::encode(dek) }))
        }
        other => Err(format!("unsupported operation: {other}")),
    }
}

fn field<'a>(request: &'a Value, name: &str) -> Result<&'a str, String> {
    request
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string field `{name}`"))
}

fn hex_bytes(encoded: &str) -> Result<Vec<u8>, String> {
    hex::decode(encoded).map_err(|err| format!("invalid hex: {err}"))
}

fn x25519_secret(encoded: &str) -> Result<StaticSecret, String> {
    let bytes: [u8; 32] = hex_bytes(encoded)?
        .try_into()
        .map_err(|_| "x25519 secret must be 32 bytes".to_string())?;
    Ok(StaticSecret::from(bytes))
}

fn x25519_public(encoded: &str) -> Result<PublicKey, String> {
    let bytes: [u8; 32] = hex_bytes(encoded)?
        .try_into()
        .map_err(|_| "x25519 public key must be 32 bytes".to_string())?;
    Ok(PublicKey::from(bytes))
}
