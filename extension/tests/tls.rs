//! The client against a real `ghf-server` over HTTPS: post-quantum key
//! exchange on both sides, and an ML-DSA certificate from a private CA.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::*;

/// Write an ML-DSA-65 CA and a `127.0.0.1` certificate it signed into
/// `dir`. Returns the CA, certificate and key paths.
fn ml_dsa_pki(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let alg = &rcgen::PKCS_ML_DSA_65;
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca =
        rcgen::CertifiedIssuer::self_signed(ca_params, rcgen::KeyPair::generate_for(alg).unwrap())
            .unwrap();
    let key = rcgen::KeyPair::generate_for(alg).unwrap();
    let leaf = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let paths = (
        dir.join("ca.pem"),
        dir.join("cert.pem"),
        dir.join("key.pem"),
    );
    fs::write(&paths.0, ca.pem()).unwrap();
    fs::write(&paths.1, leaf.pem()).unwrap();
    fs::write(&paths.2, key.serialize_pem()).unwrap();
    paths
}

fn tls_server(root: &Path) -> (Server, PathBuf) {
    let (ca, cert, key) = ml_dsa_pki(root);
    let server = Server::start(
        root,
        &[
            "--tls-cert",
            cert.to_str().unwrap(),
            "--tls-key",
            key.to_str().unwrap(),
        ],
    );
    (server, ca)
}

fn init_args(server: &Server) -> Vec<&str> {
    vec![
        "init",
        "--server",
        &server.url,
        "--repository",
        "acme/proj",
        "--trust",
    ]
}

#[test]
fn syncs_over_post_quantum_tls_with_an_ml_dsa_private_ca() {
    let root = tempdir("tls-ok");
    let (server, ca) = tls_server(&root);
    assert!(server.url.starts_with("https://"));
    let (_, work) = repo(&root);
    let m = connected(&root, "a", &server).with("GHF_CA_CERT", ca.to_str().unwrap());
    m.hf(&work, &init_args(&server)).ok();
    fs::write(work.join("a.txt"), "hello").unwrap();
    m.hf(&work, &["checkpoint"]).ok();
    m.hf(&work, &["sync"]).ok();
}

#[test]
fn an_untrusted_private_ca_is_refused_with_a_hint() {
    let root = tempdir("tls-ca");
    let (server, _ca) = tls_server(&root);
    let (_, work) = repo(&root);
    let m = connected(&root, "a", &server);
    let r = m.hf(&work, &init_args(&server));
    assert_eq!(r.err_code(), "E_SERVER", "{}", r.stdout);
    assert!(r.stdout.contains("GHF_CA_CERT"), "{}", r.stdout);
}

#[test]
fn a_missing_ca_file_is_a_config_error() {
    let root = tempdir("tls-cafile");
    let (server, _ca) = tls_server(&root);
    let (_, work) = repo(&root);
    let m =
        connected(&root, "a", &server).with("GHF_CA_CERT", root.join("nope.pem").to_str().unwrap());
    let r = m.hf(&work, &init_args(&server));
    assert_eq!(r.err_code(), "E_CONFIG", "{}", r.stdout);
}

#[test]
fn allowing_classical_still_negotiates_with_a_default_server() {
    let root = tempdir("tls-classical");
    let (server, ca) = tls_server(&root);
    let (_, work) = repo(&root);
    let m = connected(&root, "a", &server)
        .with("GHF_CA_CERT", ca.to_str().unwrap())
        .with("GHF_TLS_ALLOW_CLASSICAL", "1");
    m.hf(&work, &init_args(&server)).ok();
}

/// One machine, two servers with different private CAs, each saved with
/// `trust --ca-cert`. A server's saved CA wins over `GHF_CA_CERT`.
#[test]
fn each_server_keeps_its_own_saved_ca() {
    let root = tempdir("tls-per-server");
    let (ra, rb) = (root.join("a"), root.join("b"));
    fs::create_dir_all(&ra).unwrap();
    fs::create_dir_all(&rb).unwrap();
    let (sa, ca_a) = tls_server(&ra);
    let (sb, ca_b) = tls_server(&rb);
    let (_, work_a) = repo(&ra);
    let (_, work_b) = repo(&rb);
    let m = Machine::new(&root, "m").with("GHF_TOKEN", &sa.token);

    // Server A: init and trust in one step.
    let mut args = init_args(&sa);
    args.extend(["--ca-cert", ca_a.to_str().unwrap()]);
    assert_eq!(m.hf(&work_a, &args).ok()["trusted"], true);
    // Server B: init, then trust with its CA.
    m.hf(
        &work_b,
        &["init", "--server", &sb.url, "--repository", "acme/proj"],
    )
    .ok();
    let r = m.hf(&work_b, &["trust", "--ca-cert", ca_b.to_str().unwrap()]);
    assert_eq!(r.ok()["ca_cert"], true);

    // The saved CA is a copy: the files can go.
    fs::remove_file(&ca_a).unwrap();
    fs::remove_file(&ca_b).unwrap();

    fs::write(work_a.join("a.txt"), "a").unwrap();
    m.hf(&work_a, &["checkpoint"]).ok();
    m.hf(&work_a, &["sync"]).ok();
    // B's own token, and a GHF_CA_CERT naming the wrong CA, which B ignores.
    let wrong = root.join("wrong.pem");
    fs::copy(ra.join("ca.pem").with_file_name("cert.pem"), &wrong).unwrap();
    let mb = m
        .with("GHF_TOKEN", &sb.token)
        .with("GHF_CA_CERT", wrong.to_str().unwrap());
    fs::write(work_b.join("b.txt"), "b").unwrap();
    mb.hf(&work_b, &["checkpoint"]).ok();
    mb.hf(&work_b, &["sync"]).ok();
}

#[test]
fn init_ca_cert_needs_trust() {
    let root = tempdir("tls-init-ca");
    let (server, ca) = tls_server(&root);
    let (_, work) = repo(&root);
    let m = connected(&root, "a", &server);
    let out = m
        .cmd(&work)
        .args([
            "init",
            "--server",
            &server.url,
            "--ca-cert",
            ca.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--trust"));
}
