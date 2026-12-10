use std::path::PathBuf;

use citizen_pq_certgen::{generate_localnet, GeneratedChain};

fn usage() -> ! {
    eprintln!(
        "citizen-pq-certgen: ML-DSA-65 certificate chains for the QUIC transport\n\
         \n\
         Usage:\n\
         \x20 pq-certgen localnet [--out DIR] [--fresh]\n\
         \n\
         Generates the localnet CA and validator leaf certificates (ML-DSA-65,\n\
         FIPS 204) that the QUIC listener presents. Existing certificates are\n\
         kept unless --fresh is passed. Default output directory:\n\
         config/localnet/certs"
    );
    std::process::exit(1);
}

fn parse_args() -> (PathBuf, bool) {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("localnet") => {}
        _ => usage(),
    }
    let mut out = PathBuf::from("config/localnet/certs");
    let mut fresh = false;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--fresh" => fresh = true,
            "--out" => match args.next() {
                Some(dir) => out = PathBuf::from(dir),
                None => usage(),
            },
            other => {
                eprintln!("unknown argument: {other}");
                usage();
            }
        }
    }
    (out, fresh)
}

fn main() {
    let (out_dir, fresh) = parse_args();
    match generate_localnet(&out_dir, fresh) {
        Ok(chain) => report(&chain, fresh),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}

fn report(chain: &GeneratedChain, fresh: bool) {
    let verb = if fresh { "regenerated" } else { "ready" };
    println!(
        "[pq-certgen] localnet ML-DSA-65 chain {verb} in {}",
        chain.out_dir.display()
    );
    println!("[pq-certgen]   CA:      {}", chain.ca_cert_der.display());
    for (cert, key) in chain.leaf_certs_der.iter().zip(&chain.leaf_keys_der) {
        println!(
            "[pq-certgen]   leaf:    {} (+ {})",
            cert.display(),
            key.file_name().and_then(|name| name.to_str()).unwrap_or("")
        );
    }
    println!(
        "[pq-certgen] certificate signature algorithm: ML-DSA-65 (FIPS 204); \
         QUIC key exchange: X25519MLKEM768 (rustls pq-tls provider)"
    );
}
