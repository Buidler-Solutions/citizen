//! Generates the ML-DSA-65 certificate chain used by the QUIC transport.
//!
//! The transport already negotiates the hybrid X25519MLKEM768 key exchange
//! through rustls and aws-lc-rs. The remaining classical algorithm was
//! certificate authentication: the localnet CA and leaf certificates were
//! Ed25519. With an ML-DSA-65 chain, rustls signs the TLS 1.3 handshake
//! (CertificateVerify) with an ML-DSA key and webpki verifies the ML-DSA
//! chain, so no classical signature algorithm remains in the handshake.
//!
//! Output filenames match the ones the previous openssl script produced, so
//! the localnet configs keep pointing at `config/localnet/certs`.

use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, SanType, PKCS_ML_DSA_65,
};

pub const CA_COMMON_NAME: &str = "citizen-localnet-ca";
pub const LEAF_COMMON_NAMES: [&str; 5] = [
    "validator-alpha",
    "validator-beta",
    "validator-gamma",
    "validator-delta",
    "validator-epsilon",
];
pub const LEAF_DNS_SANS: [&str; 2] = ["citizen.local", "citizen"];
pub const LEAF_IP_SANS: [IpAddr; 1] = [IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))];

#[derive(Debug)]
pub struct GeneratedChain {
    pub out_dir: PathBuf,
    pub ca_cert_der: PathBuf,
    pub ca_key_der: PathBuf,
    pub leaf_certs_der: Vec<PathBuf>,
    pub leaf_keys_der: Vec<PathBuf>,
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::write(path, bytes).map_err(|err| format!("write {}: {err}", path.display()))
}

fn ca_params() -> Result<CertificateParams, String> {
    let mut params =
        CertificateParams::new(Vec::<String>::new()).map_err(|err| err.to_string())?;
    params
        .distinguished_name
        .push(DnType::CommonName, CA_COMMON_NAME);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
    ];
    Ok(params)
}

fn leaf_params(common_name: &str) -> Result<CertificateParams, String> {
    let dns_sans: Vec<String> = LEAF_DNS_SANS.iter().map(|name| (*name).to_string()).collect();
    let mut params = CertificateParams::new(dns_sans).map_err(|err| err.to_string())?;
    for ip in LEAF_IP_SANS {
        params.subject_alt_names.push(SanType::IpAddress(ip));
    }
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    Ok(params)
}

/// Writes the localnet CA and validator leaf certificates under `out_dir`.
///
/// Skips regeneration when the CA already exists unless `fresh` is set, which
/// mirrors the previous script's behaviour for `run_solo.sh`/`run_triolet.sh`
/// while `run_localnet.sh --fresh` still rotates the chain.
pub fn generate_localnet(out_dir: &Path, fresh: bool) -> Result<GeneratedChain, String> {
    fs::create_dir_all(out_dir).map_err(|err| format!("create {}: {err}", out_dir.display()))?;

    let ca_der = out_dir.join("ca.der");
    let ca_key_der = out_dir.join("ca.key.der");
    if !fresh && ca_der.exists() && ca_key_der.exists() {
        let leaf_certs_der = LEAF_COMMON_NAMES
            .iter()
            .map(|name| out_dir.join(format!("{name}.der")))
            .collect();
        let leaf_keys_der = LEAF_COMMON_NAMES
            .iter()
            .map(|name| out_dir.join(format!("{name}.key.der")))
            .collect();
        return Ok(GeneratedChain {
            out_dir: out_dir.to_path_buf(),
            ca_cert_der: ca_der,
            ca_key_der,
            leaf_certs_der,
            leaf_keys_der,
        });
    }

    let ca_key = KeyPair::generate_for(&PKCS_ML_DSA_65).map_err(|err| err.to_string())?;
    let ca_parameters = ca_params()?;
    let ca_certificate = ca_parameters
        .self_signed(&ca_key)
        .map_err(|err| err.to_string())?;

    write_file(&ca_key_der, &ca_key.serialize_der())?;
    write_file(&ca_der, ca_certificate.der())?;
    write_file(&out_dir.join("ca.crt"), ca_certificate.pem().as_bytes())?;

    let issuer = Issuer::from_params(&ca_parameters, &ca_key);

    let mut leaf_certs_der = Vec::with_capacity(LEAF_COMMON_NAMES.len());
    let mut leaf_keys_der = Vec::with_capacity(LEAF_COMMON_NAMES.len());
    for name in LEAF_COMMON_NAMES {
        let leaf_key = KeyPair::generate_for(&PKCS_ML_DSA_65).map_err(|err| err.to_string())?;
        let parameters = leaf_params(name)?;
        let certificate = parameters
            .signed_by(&leaf_key, &issuer)
            .map_err(|err| err.to_string())?;

        let cert_path = out_dir.join(format!("{name}.der"));
        let key_path = out_dir.join(format!("{name}.key.der"));
        write_file(&key_path, &leaf_key.serialize_der())?;
        write_file(&cert_path, certificate.der())?;
        write_file(
            &out_dir.join(format!("{name}.crt")),
            certificate.pem().as_bytes(),
        )?;
        leaf_certs_der.push(cert_path);
        leaf_keys_der.push(key_path);
    }

    Ok(GeneratedChain {
        out_dir: out_dir.to_path_buf(),
        ca_cert_der: ca_der,
        ca_key_der,
        leaf_certs_der,
        leaf_keys_der,
    })
}
