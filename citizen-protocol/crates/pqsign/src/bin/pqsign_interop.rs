use citizen_pqsign::{
    sign_hybrid, verify_hybrid, HybridSigningKey, HybridVerifyingKey,
};
use serde_json::{json, Value};
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("read request from stdin");
    let request: Value = serde_json::from_str(&input).expect("request must be valid json");

    match handle(&request) {
        Ok(response) => println!("{response}"),
        Err(err) => {
            eprintln!("pqsign_interop error: {err}");
            std::process::exit(1);
        }
    }
}

fn handle(request: &Value) -> Result<Value, String> {
    match field(request, "operation")? {
        "sign" => {
            let key = HybridSigningKey::from_seeds(
                field(request, "ed25519_seed_hex")?,
                field(request, "mldsa_seed_hex")?,
            )
            .map_err(|err| format!("invalid signing key: {err}"))?;
            let signature = sign_hybrid(
                &key,
                field(request, "domain")?,
                field(request, "message_utf8")?.as_bytes(),
            );
            Ok(json!({ "signature": signature }))
        }
        "verify" => {
            let verifying_key = HybridVerifyingKey::from_public_keys(
                field(request, "ed25519_public_key_hex")?,
                field(request, "mldsa_public_key_hex")?,
            )
            .map_err(|err| format!("invalid verifying key: {err}"))?;
            let valid = verify_hybrid(
                &verifying_key,
                field(request, "domain")?,
                field(request, "message_utf8")?.as_bytes(),
                field(request, "signature")?,
            )
            .is_ok();
            Ok(json!({ "valid": valid }))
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
