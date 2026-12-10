//! Proves the QUIC TLS handshake completes with an ML-DSA-65 certificate
//! chain: the client verifies the ML-DSA CA signature on the leaf and the
//! ML-DSA CertificateVerify signature, so a passing handshake means no
//! classical signature algorithm was needed.
//!
//! The configs are built with an explicit aws-lc-rs provider, exactly like
//! `citizen-network` does. quinn's convenience constructors pick their own
//! provider internally and prefer *ring* when both features are compiled in,
//! which cannot carry ML-DSA keys or X25519MLKEM768.

use std::fs;
use std::sync::Arc;

use citizen_pq_certgen::generate_localnet;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::rustls::crypto::aws_lc_rs;
use quinn::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use quinn::rustls::{RootCertStore, SignatureScheme};

fn provider() -> Arc<quinn::rustls::crypto::CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

#[tokio::test]
async fn ml_dsa_certificates_complete_a_quic_handshake() {
    assert!(
        aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .mapping
            .iter()
            .any(|(scheme, _)| *scheme == SignatureScheme::ML_DSA_65),
        "aws-lc-rs provider must advertise ML_DSA_65"
    );

    let out_dir = std::env::temp_dir().join(format!(
        "citizen-pq-certgen-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .subsec_nanos()
    ));
    let _ = fs::remove_dir_all(&out_dir);
    let chain = generate_localnet(&out_dir, true).expect("generate localnet chain");

    let ca_der = CertificateDer::from(fs::read(&chain.ca_cert_der).expect("read CA"));
    let leaf_der = CertificateDer::from(fs::read(&chain.leaf_certs_der[0]).expect("read leaf"));
    let leaf_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        fs::read(&chain.leaf_keys_der[0]).expect("read leaf key"),
    ));

    let mut roots = RootCertStore::empty();
    roots.add(ca_der).expect("trust the ML-DSA CA");

    let rustls_server = quinn::rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&quinn::rustls::version::TLS13])
        .expect("tls13")
        .with_no_client_auth()
        .with_single_cert(vec![leaf_der], leaf_key)
        .expect("load the ML-DSA leaf key");
    let quic_server = QuicServerConfig::try_from(rustls_server).expect("quic server config");
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_server));
    let server = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
        .expect("server endpoint");
    let addr = server.local_addr().expect("local addr");

    let accept = tokio::spawn(async move {
        let incoming = server.accept().await.expect("incoming connection");
        let connection = incoming.await.expect("handshake");
        let mut stream = connection.accept_uni().await.expect("uni stream");
        stream.read_to_end(64).await.expect("read payload")
    });

    let rustls_client = quinn::rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&quinn::rustls::version::TLS13])
        .expect("tls13")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let quic_client = QuicClientConfig::try_from(rustls_client).expect("quic client config");
    let client_config = quinn::ClientConfig::new(Arc::new(quic_client));

    let client =
        quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
    let connection = client
        .connect_with(client_config, addr, "citizen.local")
        .expect("start connection")
        .await
        .expect("handshake must verify the ML-DSA-65 chain");
    assert!(connection.peer_identity().is_some());

    let mut send = connection.open_uni().await.expect("open stream");
    send.write_all(b"pq-transport").await.expect("write");
    send.finish().expect("finish");

    let echoed = accept.await.expect("accept task");
    assert_eq!(echoed, b"pq-transport");

    let _ = fs::remove_dir_all(&out_dir);
}
