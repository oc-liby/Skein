//! Node identity, certificate lifecycle, enrollment tokens, and relay tickets.
//!
//! Long-term node identity is an Ed25519 key pair generated locally. The node
//! id is derived deterministically from the raw public key:
//! `node_` + first 16 bytes of SHA-256(public_key), rendered as 32 lowercase
//! hex characters. Certificates bind that identity and are signed by the
//! user's self-hosted node CA.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rand::RngCore;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, PKCS_ED25519, PublicKeyData, SanType,
    SigningKey,
};
use ring::signature::{self, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use skein_types::{ErrorCode, NetworkId, NodeId, RelayTicketClaims, SkeinError, SkeinResult};

// Proof-of-possession contexts are wire protocol domains and stay stable across the rename.
pub const POP_CONTEXT: &[u8] = b"vela-enroll-pop-v1\0";
pub const RENEW_POP_CONTEXT: &[u8] = b"vela-renew-pop-v1\0";
pub const NODE_ID_DERIVATION_VERSION: u8 = 1;

fn crypto_error(context: &str, error: impl std::fmt::Display) -> SkeinError {
    SkeinError::new(
        ErrorCode::Internal,
        format!("cryptographic operation failed ({context}): {error}"),
    )
}

fn rcgen_time(value: DateTime<Utc>) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp(value.timestamp())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

fn invalid_crypto(message: impl Into<String>) -> SkeinError {
    SkeinError::new(ErrorCode::AuthFailed, message)
}

pub fn derive_node_id(raw_public_key: &[u8]) -> SkeinResult<NodeId> {
    let digest = Sha256::digest(raw_public_key);
    let value = format!("node_{}", hex::encode(&digest[..16]));
    NodeId::parse(&value).map_err(|error| SkeinError::internal(error.to_string()))
}

/// Deterministic, valid DNS name used as the preferred TLS SNI/server-name
/// for a node certificate. Node identity is still verified by recomputing
/// `node_id` from the certificate public key, so this name is not a trust
/// anchor.
pub fn certificate_dns_name(node_id: &NodeId) -> String {
    format!("{}.skein.local", node_id.as_str().replace('_', "-"))
}

/// Legacy Vela DNS name retained as a secondary SAN so old clients can still
/// connect to newly issued node certificates.
pub fn legacy_certificate_dns_name(node_id: &NodeId) -> String {
    format!("{}.vela.local", node_id.as_str().replace('_', "-"))
}

/// DNS names placed in new node certificates. Both are retained so old and
/// new clients can verify the same certificate.
pub fn certificate_dns_names(node_id: &NodeId) -> Vec<String> {
    vec![
        certificate_dns_name(node_id),
        legacy_certificate_dns_name(node_id),
    ]
}

fn with_local_server_name_aliases(dns_names: &[String]) -> Vec<String> {
    let mut names = dns_names.to_vec();
    let has_skein = names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("skein.local"));
    let has_vela = names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("vela.local"));
    if has_skein && !has_vela {
        names.push("vela.local".to_owned());
    } else if has_vela && !has_skein {
        names.push("skein.local".to_owned());
    }
    names
}

pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

pub fn random_hex(len: usize) -> String {
    hex::encode(random_bytes(len))
}

pub fn random_nonce() -> String {
    random_hex(16)
}

pub fn write_private_file(path: &Path, contents: &[u8]) -> SkeinResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create private directory {}: {error}",
                parent.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    std::fs::write(path, contents).map_err(|error| {
        SkeinError::unavailable(format!("cannot write {}: {error}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(
            |error| {
                SkeinError::unavailable(format!(
                    "cannot set private permissions on {}: {error}",
                    path.display()
                ))
            },
        )?;
    }
    Ok(())
}

/// A locally generated node key pair. Private key material is only ever
/// serialized into local 0600 files; snapshots and events never include it.
pub struct NodeIdentity {
    key_pair: KeyPair,
    key_pem: String,
    raw_public_key: Vec<u8>,
    public_key_spki_der: Vec<u8>,
    node_id: NodeId,
}

impl std::fmt::Debug for NodeIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NodeIdentity")
            .field("node_id", &self.node_id)
            .field("public_key_bytes", &self.raw_public_key.len())
            .finish()
    }
}

impl NodeIdentity {
    pub fn generate() -> SkeinResult<Self> {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|error| crypto_error("generate ed25519 key", error))?;
        Self::from_key_pair(key_pair)
    }

    pub fn from_key_pem(key_pem: &str) -> SkeinResult<Self> {
        let key_pair = KeyPair::from_pem(key_pem)
            .map_err(|error| invalid_crypto(format!("invalid node private key: {error}")))?;
        Self::from_key_pair(key_pair)
    }

    fn from_key_pair(key_pair: KeyPair) -> SkeinResult<Self> {
        let raw_public_key = key_pair.der_bytes().to_vec();
        if raw_public_key.len() != 32 {
            return Err(SkeinError::validation(
                "node identity must use an Ed25519 key pair",
            ));
        }
        let public_key_spki_der = key_pair.subject_public_key_info();
        let node_id = derive_node_id(&raw_public_key)?;
        let key_pem = key_pair.serialize_pem();
        Ok(Self {
            key_pair,
            key_pem,
            raw_public_key,
            public_key_spki_der,
            node_id,
        })
    }

    pub fn load_or_generate(path: &Path) -> SkeinResult<Self> {
        if path.is_file() {
            let pem = std::fs::read_to_string(path).map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot read node identity {}: {error}",
                    path.display()
                ))
            })?;
            return Self::from_key_pem(&pem);
        }
        let identity = Self::generate()?;
        identity.save(path)?;
        Ok(identity)
    }

    pub fn save(&self, path: &Path) -> SkeinResult<()> {
        write_private_file(path, self.key_pem.as_bytes())
    }

    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    pub fn raw_public_key(&self) -> &[u8] {
        &self.raw_public_key
    }

    pub fn public_key_spki_der(&self) -> &[u8] {
        &self.public_key_spki_der
    }

    pub fn public_key_base64(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.raw_public_key)
    }

    /// Builds a PKCS#10 CSR bound to this node identity. The CSR signature
    /// proves possession of the private key; the separate PoP signature binds
    /// the enrollment token and requested node metadata.
    pub fn build_csr(&self, network_id: &NetworkId, tenant_id: &str) -> SkeinResult<String> {
        let mut params = CertificateParams::new(certificate_dns_names(&self.node_id))
            .map_err(|error| crypto_error("build CSR parameters", error))?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, self.node_id.as_str());
        params
            .distinguished_name
            .push(DnType::OrganizationName, tenant_id);
        params
            .distinguished_name
            .push(DnType::OrganizationalUnitName, network_id.as_str());
        let csr = params
            .serialize_request(&self.key_pair)
            .map_err(|error| crypto_error("sign CSR", error))?;
        csr.pem()
            .map_err(|error| crypto_error("encode CSR PEM", error))
    }

    pub fn sign_pop(
        &self,
        token_hash: &str,
        network_id: &NetworkId,
        node_name: &str,
    ) -> SkeinResult<String> {
        let message = pop_message(token_hash, network_id, node_name);
        let signature = self
            .key_pair
            .sign(&message)
            .map_err(|error| crypto_error("sign proof of possession", error))?;
        Ok(URL_SAFE_NO_PAD.encode(signature))
    }

    pub fn sign_renew_pop(&self, public_key_base64: &str) -> SkeinResult<String> {
        let message = renew_pop_message(self.node_id(), public_key_base64);
        let signature = self
            .key_pair
            .sign(&message)
            .map_err(|error| crypto_error("sign renewal proof of possession", error))?;
        Ok(URL_SAFE_NO_PAD.encode(signature))
    }

    pub fn public_key_from_base64(value: &str) -> SkeinResult<Vec<u8>> {
        let bytes = URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|error| invalid_crypto(format!("invalid base64 public key: {error}")))?;
        if bytes.len() != 32 {
            return Err(invalid_crypto(format!(
                "Ed25519 public key must be 32 bytes, got {}",
                bytes.len()
            )));
        }
        Ok(bytes)
    }
}

pub fn pop_message(token_hash: &str, network_id: &NetworkId, node_name: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(
        POP_CONTEXT.len() + token_hash.len() + network_id.as_str().len() + node_name.len() + 2,
    );
    message.extend_from_slice(POP_CONTEXT);
    message.extend_from_slice(token_hash.as_bytes());
    message.push(0);
    message.extend_from_slice(network_id.as_str().as_bytes());
    message.push(0);
    message.extend_from_slice(node_name.as_bytes());
    message
}

pub fn verify_pop(
    raw_public_key: &[u8],
    token_hash: &str,
    network_id: &NetworkId,
    node_name: &str,
    signature_base64: &str,
) -> SkeinResult<()> {
    let signature = URL_SAFE_NO_PAD
        .decode(signature_base64)
        .map_err(|error| invalid_crypto(format!("invalid PoP signature encoding: {error}")))?;
    let message = pop_message(token_hash, network_id, node_name);
    UnparsedPublicKey::new(&signature::ED25519, raw_public_key)
        .verify(&message, &signature)
        .map_err(|_| invalid_crypto("node proof of possession signature is invalid"))
}

pub fn renew_pop_message(node_id: &NodeId, public_key_base64: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(
        RENEW_POP_CONTEXT.len() + node_id.as_str().len() + public_key_base64.len() + 1,
    );
    message.extend_from_slice(RENEW_POP_CONTEXT);
    message.extend_from_slice(node_id.as_str().as_bytes());
    message.push(0);
    message.extend_from_slice(public_key_base64.as_bytes());
    message
}

pub fn verify_renew_pop(
    raw_public_key: &[u8],
    node_id: &NodeId,
    public_key_base64: &str,
    signature_base64: &str,
) -> SkeinResult<()> {
    let signature = URL_SAFE_NO_PAD
        .decode(signature_base64)
        .map_err(|error| invalid_crypto(format!("invalid renewal PoP encoding: {error}")))?;
    let message = renew_pop_message(node_id, public_key_base64);
    UnparsedPublicKey::new(&signature::ED25519, raw_public_key)
        .verify(&message, &signature)
        .map_err(|_| invalid_crypto("node renewal proof of possession is invalid"))
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Generates a one-time, short-lived enrollment token. Only the returned hash
/// is stored by the server; the bearer token is shown once to the operator.
pub fn generate_enrollment_token() -> (String, String, String) {
    let token_id = format!("tok_{}", random_hex(16));
    let token = format!("skein_enroll_{}", URL_SAFE_NO_PAD.encode(random_bytes(32)));
    let hash = hash_token(&token);
    (token_id, token, hash)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuedCertificate {
    pub cert_pem: String,
    pub key_pem: Option<String>,
    pub serial: String,
    pub not_after: DateTime<Utc>,
}

fn ca_params(common_name: &str) -> SkeinResult<CertificateParams> {
    let now = Utc::now();
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.not_before = rcgen_time(now - chrono::Duration::days(1));
    params.not_after = rcgen_time(now + chrono::Duration::days(3650));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    params.serial_number = Some(rcgen::SerialNumber::from(random_bytes(16)));
    Ok(params)
}

fn clean_certificate_pem(pem: &str) -> String {
    let mut output = pem.trim().to_owned();
    output.push('\n');
    output
}

/// Self-signed CA used to issue node and server certificates.
pub struct CertificateAuthority {
    cert_pem: String,
    key_pem: String,
    common_name: String,
}

impl std::fmt::Debug for CertificateAuthority {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CertificateAuthority")
            .field("common_name", &self.common_name)
            .finish()
    }
}

impl CertificateAuthority {
    pub fn generate(common_name: &str) -> SkeinResult<Self> {
        let key = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|error| crypto_error("generate CA key", error))?;
        let params = ca_params(common_name)?;
        let cert = params
            .self_signed(&key)
            .map_err(|error| crypto_error("self-sign CA", error))?;
        Ok(Self {
            cert_pem: clean_certificate_pem(&cert.pem()),
            key_pem: key.serialize_pem(),
            common_name: common_name.to_owned(),
        })
    }

    pub fn from_pem(cert_pem: &str, key_pem: &str) -> SkeinResult<Self> {
        let common_name = common_name_from_pem(cert_pem)?;
        KeyPair::from_pem(key_pem)
            .map_err(|error| invalid_crypto(format!("invalid CA private key: {error}")))?;
        Ok(Self {
            cert_pem: clean_certificate_pem(cert_pem),
            key_pem: key_pem.to_owned(),
            common_name,
        })
    }

    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    pub fn common_name(&self) -> &str {
        &self.common_name
    }

    fn issuer(&self) -> SkeinResult<rcgen::Issuer<'_, KeyPair>> {
        let key = KeyPair::from_pem(&self.key_pem)
            .map_err(|error| invalid_crypto(format!("load CA key: {error}")))?;
        let params = ca_params(&self.common_name)?;
        Ok(rcgen::Issuer::new(params, key))
    }

    /// Verifies the CSR signature, checks that the CSR public key derives the
    /// claimed `node_id`, and issues a short-lived node certificate.
    pub fn issue_node_certificate(
        &self,
        csr_pem: &str,
        node_id: &NodeId,
        tenant_id: &str,
        ttl: Duration,
    ) -> SkeinResult<IssuedCertificate> {
        self.issue_node_certificate_with_dns_names(
            csr_pem,
            node_id,
            tenant_id,
            ttl,
            &certificate_dns_names(node_id),
        )
    }

    pub(crate) fn issue_node_certificate_with_dns_names(
        &self,
        csr_pem: &str,
        node_id: &NodeId,
        tenant_id: &str,
        ttl: Duration,
        dns_names: &[String],
    ) -> SkeinResult<IssuedCertificate> {
        let mut csr = CertificateSigningRequestParams::from_pem(csr_pem)
            .map_err(|error| invalid_crypto(format!("invalid node CSR: {error}")))?;
        let raw_public_key = csr.public_key.der_bytes().to_vec();
        let derived = derive_node_id(&raw_public_key)?;
        if &derived != node_id {
            return Err(invalid_crypto(
                "CSR public key does not match the claimed node_id",
            ));
        }
        if raw_public_key.len() != 32 {
            return Err(invalid_crypto(
                "node certificate must use an Ed25519 public key",
            ));
        }
        let now = Utc::now();
        let serial = random_hex(16);
        csr.params.distinguished_name = rcgen::DistinguishedName::new();
        csr.params
            .distinguished_name
            .push(DnType::CommonName, node_id.as_str());
        csr.params
            .distinguished_name
            .push(DnType::OrganizationName, tenant_id);
        csr.params.subject_alt_names = dns_names
            .iter()
            .map(|name| {
                name.clone()
                    .try_into()
                    .map(SanType::DnsName)
                    .map_err(|error| crypto_error("encode node SAN", error))
            })
            .collect::<SkeinResult<Vec<_>>>()?;
        csr.params.is_ca = IsCa::NoCa;
        csr.params.not_before = rcgen_time(now - chrono::Duration::minutes(5));
        csr.params.not_after = rcgen_time(
            now + chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::hours(24)),
        );
        csr.params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        csr.params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        csr.params.serial_number = Some(rcgen::SerialNumber::from(random_bytes(16)));
        csr.params.use_authority_key_identifier_extension = true;
        let issuer = self.issuer()?;
        let cert = csr
            .signed_by(&issuer)
            .map_err(|error| crypto_error("issue node certificate", error))?;
        Ok(IssuedCertificate {
            cert_pem: clean_certificate_pem(&cert.pem()),
            key_pem: None,
            serial,
            not_after: now + chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::hours(24)),
        })
    }

    pub fn issue_server_certificate(
        &self,
        dns_names: &[String],
        ip_addresses: &[IpAddr],
        ttl_days: i64,
    ) -> SkeinResult<IssuedCertificate> {
        let dns_names = with_local_server_name_aliases(dns_names);
        self.issue_server_certificate_with_dns_names(&dns_names, ip_addresses, ttl_days)
    }

    pub(crate) fn issue_server_certificate_with_dns_names(
        &self,
        dns_names: &[String],
        ip_addresses: &[IpAddr],
        ttl_days: i64,
    ) -> SkeinResult<IssuedCertificate> {
        let key = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|error| crypto_error("generate server key", error))?;
        let now = Utc::now();
        let mut sans: Vec<SanType> = Vec::new();
        for name in dns_names {
            sans.push(SanType::DnsName(
                name.clone()
                    .try_into()
                    .map_err(|error| crypto_error("encode server DNS SAN", error))?,
            ));
        }
        for ip in ip_addresses {
            sans.push(SanType::IpAddress(*ip));
        }
        if sans.is_empty() {
            return Err(SkeinError::validation(
                "server certificate requires at least one DNS name or IP SAN",
            ));
        }
        let mut params = CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(
            DnType::CommonName,
            dns_names
                .first()
                .cloned()
                .unwrap_or_else(|| "skein-server".to_owned()),
        );
        params.subject_alt_names = sans;
        params.is_ca = IsCa::NoCa;
        params.not_before = rcgen_time(now - chrono::Duration::minutes(5));
        params.not_after = rcgen_time(now + chrono::Duration::days(ttl_days));
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.serial_number = Some(rcgen::SerialNumber::from(random_bytes(16)));
        params.use_authority_key_identifier_extension = true;
        let issuer = self.issuer()?;
        let cert = params
            .signed_by(&key, &issuer)
            .map_err(|error| crypto_error("issue server certificate", error))?;
        Ok(IssuedCertificate {
            cert_pem: clean_certificate_pem(&cert.pem()),
            key_pem: Some(key.serialize_pem()),
            serial: random_hex(16),
            not_after: now + chrono::Duration::days(ttl_days),
        })
    }

    /// Issues a client certificate for the operator/admin plane. The caller
    /// uses a separate admin CA so node certificates cannot administer the
    /// coordination server.
    pub fn issue_client_certificate(
        &self,
        common_name: &str,
        ttl_days: i64,
    ) -> SkeinResult<IssuedCertificate> {
        let key = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|error| crypto_error("generate admin key", error))?;
        let now = Utc::now();
        let mut params = CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.is_ca = IsCa::NoCa;
        params.not_before = rcgen_time(now - chrono::Duration::minutes(5));
        params.not_after = rcgen_time(now + chrono::Duration::days(ttl_days));
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.serial_number = Some(rcgen::SerialNumber::from(random_bytes(16)));
        params.use_authority_key_identifier_extension = true;
        let issuer = self.issuer()?;
        let cert = params
            .signed_by(&key, &issuer)
            .map_err(|error| crypto_error("issue client certificate", error))?;
        Ok(IssuedCertificate {
            cert_pem: clean_certificate_pem(&cert.pem()),
            key_pem: Some(key.serialize_pem()),
            serial: random_hex(16),
            not_after: now + chrono::Duration::days(ttl_days),
        })
    }
}

pub fn parse_certificates_pem(pem: &str) -> SkeinResult<Vec<Vec<u8>>> {
    let mut reader = std::io::Cursor::new(pem.as_bytes());
    let certs: Vec<Vec<u8>> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| SkeinError::validation(format!("invalid certificate PEM: {error}")))?
        .into_iter()
        .map(|cert| cert.as_ref().to_vec())
        .collect();
    if certs.is_empty() {
        return Err(SkeinError::validation(
            "PEM bundle does not contain a certificate",
        ));
    }
    Ok(certs)
}

pub fn parse_private_key_pem(pem: &str) -> SkeinResult<Vec<u8>> {
    let mut reader = std::io::Cursor::new(pem.as_bytes());
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|error| SkeinError::validation(format!("invalid private key PEM: {error}")))?
        .ok_or_else(|| SkeinError::validation("PEM bundle does not contain a private key"))?;
    Ok(key.secret_der().to_vec())
}

pub fn common_name_from_pem(cert_pem: &str) -> SkeinResult<String> {
    let certs = parse_certificates_pem(cert_pem)?;
    common_name_from_der(&certs[0])
}

pub fn common_name_from_der(cert_der: &[u8]) -> SkeinResult<String> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|error| invalid_crypto(format!("cannot parse certificate: {error}")))?;
    parsed
        .subject()
        .iter_common_name()
        .filter_map(|attr| attr.as_str().ok())
        .next()
        .map(str::to_owned)
        .ok_or_else(|| invalid_crypto("certificate is missing a common name"))
}

/// Derives the node id from a certificate public key and verifies that the
/// certificate common name binds the same identity.
pub fn node_id_from_cert_der(cert_der: &[u8]) -> SkeinResult<NodeId> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|error| invalid_crypto(format!("cannot parse peer certificate: {error}")))?;
    let raw = parsed.public_key().subject_public_key.data.as_ref();
    if raw.len() != 32 {
        return Err(invalid_crypto(
            "peer certificate does not contain an Ed25519 public key",
        ));
    }
    let node_id = derive_node_id(raw)?;
    let common_names: Vec<&str> = parsed
        .subject()
        .iter_common_name()
        .filter_map(|attr| attr.as_str().ok())
        .collect();
    if !common_names.contains(&node_id.as_str()) {
        return Err(invalid_crypto(
            "peer certificate common name does not match its public key identity",
        ));
    }
    Ok(node_id)
}

pub fn certificate_not_after(cert_der: &[u8]) -> SkeinResult<DateTime<Utc>> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|error| invalid_crypto(format!("cannot parse certificate: {error}")))?;
    let timestamp = parsed.validity().not_after.timestamp();
    DateTime::from_timestamp(timestamp, 0)
        .ok_or_else(|| invalid_crypto("certificate expiry is outside supported range"))
}

/// Extracts the DNS and IP subject alternative names from a PEM certificate.
/// Used by certificate rotation so a re-issued server certificate keeps the
/// same identities without requiring operators to repeat every SAN flag.
pub fn certificate_sans_from_pem(cert_pem: &str) -> SkeinResult<(Vec<String>, Vec<IpAddr>)> {
    let certs = parse_certificates_pem(cert_pem)?;
    let (_, parsed) = x509_parser::parse_x509_certificate(&certs[0])
        .map_err(|error| invalid_crypto(format!("cannot parse certificate: {error}")))?;
    let mut dns_names = Vec::new();
    let mut ips = Vec::new();
    if let Some(extension) = parsed
        .subject_alternative_name()
        .map_err(|error| invalid_crypto(format!("cannot parse certificate SAN: {error}")))?
    {
        for name in &extension.value.general_names {
            match name {
                x509_parser::extensions::GeneralName::DNSName(dns) => {
                    if !dns.is_empty() && !dns_names.iter().any(|existing| existing == dns) {
                        dns_names.push((*dns).to_owned());
                    }
                }
                x509_parser::extensions::GeneralName::IPAddress(bytes) => {
                    let ip = match bytes.len() {
                        4 => Some(IpAddr::from([bytes[0], bytes[1], bytes[2], bytes[3]])),
                        16 => {
                            let mut raw = [0_u8; 16];
                            raw.copy_from_slice(bytes);
                            Some(IpAddr::from(raw))
                        }
                        _ => None,
                    };
                    if let Some(ip) = ip
                        && !ips.contains(&ip)
                    {
                        ips.push(ip);
                    }
                }
                _ => {}
            }
        }
    }
    Ok((dns_names, ips))
}

/// Signs and verifies short-lived relay tickets with Ed25519. The private key
/// stays on the coordination server; relay servers only receive the public key.
pub struct RelayTicketSigner {
    key_pair: KeyPair,
    key_pem: String,
    public_key_raw: Vec<u8>,
}

impl std::fmt::Debug for RelayTicketSigner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayTicketSigner")
            .field("public_key_bytes", &self.public_key_raw.len())
            .finish()
    }
}

impl RelayTicketSigner {
    pub fn generate() -> SkeinResult<Self> {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|error| crypto_error("generate relay ticket key", error))?;
        let public_key_raw = key_pair.der_bytes().to_vec();
        let key_pem = key_pair.serialize_pem();
        Ok(Self {
            key_pair,
            key_pem,
            public_key_raw,
        })
    }

    pub fn from_pem(key_pem: &str) -> SkeinResult<Self> {
        let key_pair = KeyPair::from_pem(key_pem)
            .map_err(|error| invalid_crypto(format!("invalid relay ticket key: {error}")))?;
        let public_key_raw = key_pair.der_bytes().to_vec();
        if public_key_raw.len() != 32 {
            return Err(invalid_crypto("relay ticket key must be an Ed25519 key"));
        }
        Ok(Self {
            key_pair,
            key_pem: key_pem.to_owned(),
            public_key_raw,
        })
    }

    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(&self.public_key_raw)
    }

    pub fn sign(&self, claims: &RelayTicketClaims) -> SkeinResult<String> {
        let payload = serde_json::to_vec(claims)
            .map_err(|error| SkeinError::internal(format!("encode relay ticket: {error}")))?;
        let signature = self
            .key_pair
            .sign(&payload)
            .map_err(|error| crypto_error("sign relay ticket", error))?;
        Ok(format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(payload),
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }
}

#[derive(Debug, Clone)]
pub struct RelayTicketVerifier {
    public_keys: Vec<Vec<u8>>,
}

impl RelayTicketVerifier {
    pub fn from_public_key_hex(value: &str) -> SkeinResult<Self> {
        Self::from_public_keys_hex(std::slice::from_ref(&value.to_owned()))
    }

    /// Builds a verifier that accepts tickets signed by any of the supplied
    /// public keys. Listing both the current and previous key enables a
    /// zero-downtime relay ticket key rotation window.
    pub fn from_public_keys_hex(values: &[String]) -> SkeinResult<Self> {
        let mut public_keys = Vec::new();
        for value in values {
            let trimmed = value.trim();
            let hex_value = trimmed
                .strip_prefix("skein-ed25519:")
                .or_else(|| trimmed.strip_prefix("vela-ed25519:"))
                .unwrap_or(trimmed);
            let public_key_raw = hex::decode(hex_value).map_err(|error| {
                invalid_crypto(format!("invalid relay ticket public key: {error}"))
            })?;
            if public_key_raw.len() != 32 {
                return Err(invalid_crypto("relay ticket public key must be 32 bytes"));
            }
            if !public_keys.contains(&public_key_raw) {
                public_keys.push(public_key_raw);
            }
        }
        if public_keys.is_empty() {
            return Err(invalid_crypto(
                "at least one relay ticket public key is required",
            ));
        }
        Ok(Self { public_keys })
    }

    pub fn from_public_key_file(path: &Path) -> SkeinResult<Self> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot read relay ticket public key {}: {error}",
                path.display()
            ))
        })?;
        Self::from_public_key_hex(&text)
    }

    pub fn from_public_key_files(current: &Path, previous: Option<&Path>) -> SkeinResult<Self> {
        let mut values = vec![std::fs::read_to_string(current).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot read relay ticket public key {}: {error}",
                current.display()
            ))
        })?];
        if let Some(previous) = previous
            && previous.is_file()
        {
            values.push(std::fs::read_to_string(previous).map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot read previous relay ticket public key {}: {error}",
                    previous.display()
                ))
            })?);
        }
        Self::from_public_keys_hex(&values)
    }

    pub fn verify(
        &self,
        ticket: &str,
        now: DateTime<Utc>,
        expected_relay_id: &str,
    ) -> SkeinResult<RelayTicketClaims> {
        let (payload_part, signature_part) = ticket
            .split_once('.')
            .ok_or_else(|| invalid_crypto("malformed relay ticket"))?;
        let payload = URL_SAFE_NO_PAD
            .decode(payload_part)
            .map_err(|error| invalid_crypto(format!("invalid relay ticket payload: {error}")))?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature_part)
            .map_err(|error| invalid_crypto(format!("invalid relay ticket signature: {error}")))?;
        let verified = self.public_keys.iter().any(|public_key| {
            UnparsedPublicKey::new(&signature::ED25519, public_key)
                .verify(&payload, &signature)
                .is_ok()
        });
        if !verified {
            return Err(invalid_crypto("relay ticket signature verification failed"));
        }
        let claims: RelayTicketClaims = serde_json::from_slice(&payload)
            .map_err(|error| invalid_crypto(format!("invalid relay ticket claims: {error}")))?;
        if claims.expires_at <= now {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "relay ticket has expired",
            ));
        }
        if claims.issued_at > now + chrono::Duration::seconds(30) {
            return Err(invalid_crypto("relay ticket is not yet valid"));
        }
        if claims.relay_id != expected_relay_id {
            return Err(invalid_crypto(
                "relay ticket is bound to a different relay instance",
            ));
        }
        if claims.node_a == claims.node_b {
            return Err(invalid_crypto("relay ticket must bind two distinct nodes"));
        }
        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::NetworkId;

    #[test]
    fn identity_derives_stable_node_id_and_verifies_pop() {
        let identity = NodeIdentity::generate().unwrap();
        let node_id = identity.node_id().clone();
        assert_eq!(node_id.as_str().len(), 5 + 32);
        let network_id = NetworkId::new();
        let token_hash = hash_token("skein_enroll_test");
        let signature = identity
            .sign_pop(&token_hash, &network_id, "node-a")
            .unwrap();
        verify_pop(
            identity.raw_public_key(),
            &token_hash,
            &network_id,
            "node-a",
            &signature,
        )
        .unwrap();
        assert!(
            verify_pop(
                identity.raw_public_key(),
                &token_hash,
                &network_id,
                "node-b",
                &signature
            )
            .is_err()
        );
    }

    #[test]
    fn ca_issues_node_certificate_bound_to_node_id() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let network_id = NetworkId::new();
        let csr = identity.build_csr(&network_id, "tenant-a").unwrap();
        let issued = ca
            .issue_node_certificate(
                &csr,
                identity.node_id(),
                "tenant-a",
                Duration::from_secs(3600),
            )
            .unwrap();
        let certs = parse_certificates_pem(&issued.cert_pem).unwrap();
        assert_eq!(
            node_id_from_cert_der(&certs[0]).unwrap(),
            *identity.node_id()
        );
        assert!(issued.not_after > Utc::now());
    }

    #[test]
    fn node_certificate_includes_current_and_legacy_local_sans() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let network_id = NetworkId::new();
        let csr = identity.build_csr(&network_id, "tenant-a").unwrap();
        let issued = ca
            .issue_node_certificate(
                &csr,
                identity.node_id(),
                "tenant-a",
                Duration::from_secs(3600),
            )
            .unwrap();
        let (dns_names, _) = certificate_sans_from_pem(&issued.cert_pem).unwrap();
        assert!(dns_names.contains(&certificate_dns_name(identity.node_id())));
        assert!(dns_names.contains(&legacy_certificate_dns_name(identity.node_id())));
        assert_eq!(dns_names.len(), 2);
    }

    #[test]
    fn server_certificate_keeps_both_local_name_aliases() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        for names in [
            vec!["localhost".to_owned(), "skein.local".to_owned()],
            vec!["localhost".to_owned(), "vela.local".to_owned()],
        ] {
            let issued = ca.issue_server_certificate(&names, &[], 7).unwrap();
            let (dns_names, _) = certificate_sans_from_pem(&issued.cert_pem).unwrap();
            assert!(dns_names.contains(&"skein.local".to_owned()));
            assert!(dns_names.contains(&"vela.local".to_owned()));
        }
    }

    #[test]
    fn csr_for_other_identity_is_rejected() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let other = NodeIdentity::generate().unwrap();
        let network_id = NetworkId::new();
        let csr = identity.build_csr(&network_id, "tenant-a").unwrap();
        assert!(
            ca.issue_node_certificate(&csr, other.node_id(), "tenant-a", Duration::from_secs(60))
                .is_err()
        );
    }

    #[test]
    fn relay_ticket_round_trip_and_tampering_rejected() {
        let signer = RelayTicketSigner::generate().unwrap();
        let verifier = RelayTicketVerifier::from_public_key_hex(&signer.public_key_hex()).unwrap();
        let now = Utc::now();
        let claims = RelayTicketClaims {
            ticket_id: "tkt_test".to_owned(),
            network_id: NetworkId::new(),
            tenant_id: "tenant-a".to_owned(),
            relay_id: "relay-a".to_owned(),
            relay_url: "quic://127.0.0.1:7444".to_owned(),
            relay_session_id: "rs_test".to_owned(),
            node_a: NodeId::new(),
            node_b: NodeId::new(),
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(60),
            max_bytes: 1024,
            max_duration_s: 60,
            bandwidth_bps: 1024,
            nonce: random_nonce(),
        };
        let ticket = signer.sign(&claims).unwrap();
        let verified = verifier.verify(&ticket, now, "relay-a").unwrap();
        assert_eq!(verified, claims);
        assert!(verifier.verify(&ticket, now, "relay-b").is_err());
        let mut tampered = ticket.clone();
        tampered.push('x');
        assert!(verifier.verify(&tampered, now, "relay-a").is_err());
        assert!(
            verifier
                .verify(&ticket, now + chrono::Duration::seconds(120), "relay-a")
                .is_err()
        );
    }

    #[test]
    fn relay_ticket_public_key_accepts_current_and_legacy_prefixes() {
        let signer = RelayTicketSigner::generate().unwrap();
        for prefix in ["skein-ed25519:", "vela-ed25519:", ""] {
            let value = format!("{prefix}{}", signer.public_key_hex());
            assert!(RelayTicketVerifier::from_public_key_hex(&value).is_ok());
        }
    }

    #[test]
    fn enrollment_tokens_are_random_and_stored_as_hashes() {
        let (token_id, token, hash) = generate_enrollment_token();
        assert!(token_id.starts_with("tok_"));
        assert!(token.starts_with("skein_enroll_"));
        assert_eq!(hash.len(), 64);
        assert!(!hash.contains(&token[..16]));
        assert_eq!(hash_token(&token), hash);
        let (_, second, second_hash) = generate_enrollment_token();
        assert_ne!(token, second);
        assert_ne!(hash, second_hash);
    }
}
