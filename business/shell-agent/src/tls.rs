//! `wss://` 的信任配置（中台走 https 且证书是自签时才用得上）。
//!
//! 与设备客户端 `core/tls.rs` 同一套思路：`SHELL_AGENT_CA_FILE` 指向的 PEM 里
//! 每一张证书都允许被中台原样出示（逐字节钉死），同时塞进根证书库，让公网 CA /
//! 正规签发链按标准校验继续工作。
//!
//! ⛔ 不做「跳过校验」：终端令牌走这条连接上行，信任任意证书等于把它交给中间人。

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::path::Path;
use std::sync::Arc;
use tokio_tungstenite::Connector;

/// 构建连接器：没配 CA 文件时返回 `None`（走 tungstenite 的默认根证书）。
pub fn build(ca_file: Option<&Path>) -> Result<Option<Connector>, String> {
    let Some(path) = ca_file else {
        return Ok(None);
    };
    Ok(Some(Connector::Rustls(Arc::new(build_config(path)?))))
}

fn build_config(path: &Path) -> Result<rustls::ClientConfig, String> {
    let pem = std::fs::read(path).map_err(|error| {
        format!(
            "读不到 {path:?}：{error}（把中台的 tls/server.crt 拷到现场，或删掉 SHELL_AGENT_CA_FILE 走公共根证书）"
        )
    })?;
    let mut pinned: Vec<CertificateDer<'static>> = Vec::new();
    let mut reader = pem.as_slice();
    for cert in rustls_pemfile::certs(&mut reader) {
        pinned.push(cert.map_err(|error| format!("{path:?} 不是 PEM 证书：{error}"))?);
    }
    if pinned.is_empty() {
        return Err(format!("{path:?} 里没有 BEGIN CERTIFICATE 段"));
    }

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in &pinned {
        let _ = roots.add(cert.clone());
    }
    let webpki = WebPkiServerVerifier::builder(Arc::new(roots))
        .build()
        .map_err(|error| format!("构造标准链校验器失败：{error}"))?;
    // 与 tokio-tungstenite 的 `rustls-tls-webpki-roots` 用同一个 provider（ring）；
    // 高版本 rustls 把这个构造函数标了 deprecated（PQ 算法那套），这里刻意保持 ring。
    #[allow(deprecated)]
    let provider = CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));

    Ok(rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
            pinned,
            webpki,
            provider,
        }))
        .with_no_client_auth())
}

/// 「出示的证书就是 `SHELL_AGENT_CA_FILE` 里那张」→ 放行；其余交给标准链校验。
#[derive(Debug)]
struct PinnedVerifier {
    pinned: Vec<CertificateDer<'static>>,
    webpki: Arc<WebPkiServerVerifier>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if self.pinned.iter().any(|cert| cert == end_entity) {
            return Ok(ServerCertVerified::assertion());
        }
        self.webpki
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
