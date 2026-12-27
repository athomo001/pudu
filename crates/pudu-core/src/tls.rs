//! TLS común: certificado validado con las raíces del sistema o, si no, fijado por el usuario.

use std::sync::{Arc, Mutex};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::ssh::SshError;

/// Motivo por el que se rechazó un certificado, para preguntar al usuario.
pub(crate) type Rejected = Arc<Mutex<Option<SshError>>>;

/// Varias dependencias traen proveedores distintos: hay que elegir uno.
pub(crate) fn init() {
    // Falla solo si ya estaba instalado.
    let _ = default_provider().install_default();
}

pub(crate) fn fingerprint(cert: &[u8]) -> String {
    let digest = Sha256::digest(cert);
    let hex: Vec<String> = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("SHA256:{}", hex.join(""))
}

/// Acepta el certificado si es el fijado; si no, anota por qué se rechaza.
pub(crate) fn check_pin(
    endpoint: &str,
    pinned: Option<&str>,
    cert: &[u8],
    rejected: &Rejected,
) -> bool {
    let found = fingerprint(cert);
    if pinned == Some(found.as_str()) {
        return true;
    }
    let host = format!("tls:{endpoint}");
    let error = match pinned {
        Some(_) => SshError::KeyChanged {
            host,
            fingerprint: found,
        },
        None => SshError::UnknownHost {
            host,
            fingerprint: found.clone(),
            key: found,
        },
    };
    if let Ok(mut slot) = rejected.lock() {
        *slot = Some(error);
    }
    false
}

#[derive(Debug)]
struct Pinning {
    system: Arc<WebPkiServerVerifier>,
    endpoint: String,
    pinned: Option<String>,
    rejected: Rejected,
}

impl ServerCertVerifier for Pinning {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.system
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            .or_else(|error| {
                check_pin(
                    &self.endpoint,
                    self.pinned.as_deref(),
                    end_entity,
                    &self.rejected,
                )
                .then(ServerCertVerified::assertion)
                .ok_or(error)
            })
    }

    // Las firmas se comprueban siempre: fijar un certificado no las omite.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.system.supported_verify_schemes()
    }
}

/// `endpoint` es `host:puerto`; `pinned`, la huella que el vault tiene para él.
pub(crate) fn config(
    endpoint: &str,
    pinned: Option<String>,
    rejected: Rejected,
) -> Result<ClientConfig, SshError> {
    init();
    let fail = |e: rustls::Error| SshError::Command(format!("TLS: {e}"));
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let system =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), default_provider().into())
            .build()
            .map_err(|e| SshError::Command(format!("Certificados del sistema: {e}")))?;
    let verifier = Pinning {
        system,
        endpoint: endpoint.into(),
        pinned,
        rejected,
    };
    Ok(
        ClientConfig::builder_with_provider(default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(fail)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
    )
}

/// Si el fallo fue por el certificado, ese motivo vale más que el error genérico.
pub(crate) fn reason(rejected: &Rejected, error: impl std::fmt::Display) -> SshError {
    let stored = rejected.lock().ok().and_then(|mut slot| slot.take());
    stored.unwrap_or_else(|| SshError::Command(error.to_string()))
}
