use super::*;

impl DocumentStore {
    pub fn cached_system_trust_anchors() -> &'static [zpdf::trust::TrustAnchor] {
        static ANCHORS: std::sync::OnceLock<Vec<zpdf::trust::TrustAnchor>> =
            std::sync::OnceLock::new();
        ANCHORS.get_or_init(Self::load_system_trust_anchors)
    }

    /// Load trusted root certificates from the OS (e.g. Windows ROOT & CA stores)
    pub fn load_system_trust_anchors() -> Vec<zpdf::trust::TrustAnchor> {
        #[cfg(windows)]
        {
            use windows::Win32::Security::Cryptography::{
                CertCloseStore, CertEnumCertificatesInStore, CertFreeCertificateContext,
                CertOpenSystemStoreW,
            };
            use windows::core::w;

            let mut anchors = Vec::new();
            for store_name in [w!("ROOT"), w!("CA")] {
                // SAFETY: `store_name` is a static null-terminated UTF-16 string.
                // `CertEnumCertificatesInStore` returns either null or a valid `CERT_CONTEXT`
                // pointer whose `pbCertEncoded` / `cbCertEncoded` we check before slicing,
                // and each returned context is freed either by the next enumeration step
                // or by `CertFreeCertificateContext` after the loop.
                unsafe {
                    if let Ok(store) = CertOpenSystemStoreW(None, store_name) {
                        let mut p_ctx = CertEnumCertificatesInStore(store, None);
                        while !p_ctx.is_null() {
                            // A truncated store entry can carry a null
                            // `pbCertEncoded`; `slice::from_raw_parts` requires a
                            // non-null, aligned pointer even for a zero-length
                            // slice, so skip it rather than invoke UB.
                            let ptr = (*p_ctx).pbCertEncoded;
                            let len = (*p_ctx).cbCertEncoded as usize;
                            if !ptr.is_null() && len > 0 {
                                let cert_slice = std::slice::from_raw_parts(ptr, len);
                                let mut parsed = zpdf::trust::parse_trust_anchors(cert_slice);
                                anchors.append(&mut parsed);
                            }
                            // `CertEnumCertificatesInStore` frees the
                            // `CERT_CONTEXT` handed to it as
                            // `pPrevCertificateContext` and returns the next
                            // one, so advancing the cursor *is* the release.
                            // Freeing it as well is a double free: the
                            // enumerator then hands back a dangling pointer
                            // that the next iteration dereferences.
                            p_ctx = CertEnumCertificatesInStore(store, Some(p_ctx));
                        }
                        // The cursor returned by the final call is not consumed
                        // by any later call, so it is the one that must be
                        // released here — one leaked context per store per call
                        // before this.
                        let _ = CertFreeCertificateContext(Some(p_ctx as *const _));
                        let _ = CertCloseStore(Some(store), 0);
                    }
                }
            }
            anchors
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    /// Evaluate X.509 certificate chain trust against given anchors
    pub fn evaluate_signature_trust(
        cms_blob: Option<&[u8]>,
        anchors: &[zpdf::trust::TrustAnchor],
    ) -> (bool, Option<String>, Vec<String>) {
        if let Some(cms) = cms_blob {
            let status = zpdf::trust::verify_certificate_chain(cms, anchors, None);
            match status {
                zpdf::trust::ChainStatus::Trusted(cns) => {
                    let chain_str = cns.join(" → ");
                    (true, Some(format!("Trusted Root CA ({chain_str})")), cns)
                }
                zpdf::trust::ChainStatus::Untrusted(msg) => (
                    false,
                    Some(format!("Untrusted Root / Self-Signed: {msg}")),
                    Vec::new(),
                ),
                zpdf::trust::ChainStatus::Unsupported(msg) => (
                    false,
                    Some(format!("Unsupported Certificate: {msg}")),
                    Vec::new(),
                ),
            }
        } else {
            (false, Some("No CMS contents".to_string()), Vec::new())
        }
    }

    /// Extract signature information and evaluate trust chains
    /// Signatures of `doc`, each checked against the OS trust store.
    ///
    /// The trust store (every certificate in the Windows ROOT and CA stores,
    /// parsed) is only loaded when the document actually carries a signature.
    /// Loading it unconditionally put that scan on the path of every open,
    /// for the large majority of files that are not signed.
    pub(super) fn extract_signatures_internal(
        doc: &PdfDocument,
    ) -> Vec<crate::models::SignatureInfo> {
        let sigs = doc.signatures();
        if sigs.is_empty() {
            return Vec::new();
        }
        let anchors = Self::cached_system_trust_anchors();
        sigs.into_iter()
            .map(|sig| {
                let (is_trusted, trust_status, cert_chain) =
                    Self::evaluate_signature_trust(sig.cms_blob.as_deref(), anchors);
                let revocation_status = Some(format!("{:?}", sig.revocation));
                let byte_range_intact = sig.coverage.covers_whole_document;
                crate::models::SignatureInfo {
                    field_name: sig.field_name,
                    signer_name: sig.signer_common_name.or(sig.name),
                    signing_time: sig.signing_time,
                    location: sig.location,
                    reason: sig.reason,
                    digest_verified: matches!(sig.digest, zpdf::DigestStatus::Verified),
                    crypto_valid: matches!(sig.crypto, zpdf::CryptoStatus::Valid),
                    is_trusted,
                    trust_status,
                    cert_chain,
                    revocation_status,
                    byte_range_intact,
                    sub_filter: sig.sub_filter,
                    has_timestamp: sig.has_timestamp,
                    has_dss: sig.has_dss,
                    cert_count: sig.cert_count,
                    bytes_after_signature: sig.coverage.bytes_after_signature,
                }
            })
            .collect()
    }

    pub fn decrypt_pdf(
        input_path: &str,
        output_path: &str,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let data = read_input_capped(input_path)?;
        let file = zpdf::PdfFile::parse_with_password(data, password.unwrap_or("").as_bytes())
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        let out_bytes = rewrite_pdf(
            &file,
            &RewriteOptions {
                encrypt: None,
                ..Default::default()
            },
        )
        .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &out_bytes)?;
        Ok(output_path.to_string())
    }

    pub fn encrypt_pdf(
        &self,
        input_path: &str,
        output_path: &str,
        user_pass: &str,
        owner_pass: &str,
        algorithm: &str,
    ) -> PdfResult<String> {
        self.encrypt_pdf_with_permissions(
            input_path,
            output_path,
            user_pass,
            owner_pass,
            algorithm,
            crate::models::EncryptionPermissions::default(),
        )
    }

    pub fn encrypt_pdf_with_permissions(
        &self,
        input_path: &str,
        output_path: &str,
        user_pass: &str,
        owner_pass: &str,
        algorithm: &str,
        permissions: crate::models::EncryptionPermissions,
    ) -> PdfResult<String> {
        let data = read_input_capped(input_path)?;
        let pass = self.password_for_path(input_path);
        let pdf = zpdf::PdfFile::parse_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        let mut enc_config = if algorithm.eq_ignore_ascii_case("rc4") {
            zpdf_writer::EncryptionConfig::rc4_128(user_pass, owner_pass)
        } else {
            zpdf_writer::EncryptionConfig::aes256(user_pass, owner_pass)
        };
        enc_config.permissions = zpdf_writer::Permissions {
            print: permissions.print,
            modify: permissions.modify,
            copy: permissions.copy,
            annotate: permissions.annotate,
        };
        let opts = RewriteOptions {
            encrypt: Some(enc_config),
            ..Default::default()
        };
        let out_bytes = rewrite_pdf(&pdf, &opts).map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &out_bytes)?;
        Ok(output_path.to_string())
    }

    /// Convert a PDF to PDF/A-1b, 2b, or 3b archival conformance using `zpdf_writer::PdfaConvertConfig`.
    pub fn convert_to_pdfa(
        &self,
        input_path: &str,
        output_path: &str,
        profile_str: &str,
    ) -> PdfResult<String> {
        let profile = match profile_str.to_ascii_lowercase().as_str() {
            "a1b" | "pdfa-1b" | "1b" => zpdf_writer::PdfaProfile::A1b,
            "a3b" | "pdfa-3b" | "3b" => zpdf_writer::PdfaProfile::A3b,
            _ => zpdf_writer::PdfaProfile::A2b,
        };
        let data = read_input_capped(input_path)?;
        let pass = self.password_for_path(input_path);
        let pdf = zpdf::PdfFile::parse_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        let opts = RewriteOptions {
            pdfa: Some(zpdf_writer::PdfaConvertConfig {
                profile,
                icc: None,
                fallback_font: None,
            }),
            ..Default::default()
        };
        let out_bytes = rewrite_pdf(&pdf, &opts).map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &out_bytes)?;
        Ok(output_path.to_string())
    }

    pub fn validate_conformance(
        &self,
        path: &str,
        profile_str: &str,
    ) -> PdfResult<crate::models::ConformanceReport> {
        let data = read_input_capped(path)?;
        let pass = self.password_for_path(path);
        let pdf = zpdf::PdfFile::parse_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        let normalized = profile_str.to_lowercase().replace(['-', '/', '_', ' '], "");
        match normalized.as_str() {
            "pdfa1b" | "1b" | "a1b" => {
                let profile = zpdf::pdfa::Profile::A1b;
                let report = zpdf::pdfa::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|(part, conf)| vec![("pdfaid".to_string(), format!("{part}/{conf}"))])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfA,
                    profile: "PDF/A-1b".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfa2b" | "2b" | "a2b" => {
                let profile = zpdf::pdfa::Profile::A2b;
                let report = zpdf::pdfa::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|(part, conf)| vec![("pdfaid".to_string(), format!("{part}/{conf}"))])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfA,
                    profile: "PDF/A-2b".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfa3b" | "3b" | "a3b" => {
                let profile = zpdf::pdfa::Profile::A3b;
                let report = zpdf::pdfa::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|(part, conf)| vec![("pdfaid".to_string(), format!("{part}/{conf}"))])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfA,
                    profile: "PDF/A-3b".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfx1a" | "1a" | "x1a" => {
                let profile = zpdf::pdfx::Profile::X1a;
                let report = zpdf::pdfx::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|val| vec![("GTS_PDFXVersion".to_string(), val.clone())])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfX,
                    profile: "PDF/X-1a".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfx3" | "x3" => {
                let profile = zpdf::pdfx::Profile::X3;
                let report = zpdf::pdfx::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|val| vec![("GTS_PDFXVersion".to_string(), val.clone())])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfX,
                    profile: "PDF/X-3".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfx4" | "x4" => {
                let profile = zpdf::pdfx::Profile::X4;
                let report = zpdf::pdfx::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|val| vec![("GTS_PDFXVersion".to_string(), val.clone())])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfX,
                    profile: "PDF/X-4".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfx6" | "x6" => {
                let profile = zpdf::pdfx::Profile::X6;
                let report = zpdf::pdfx::validate(&pdf, profile);
                let conforms = report.conforms();
                let claimed = report
                    .claimed
                    .as_ref()
                    .map(|val| vec![("GTS_PDFXVersion".to_string(), val.clone())])
                    .unwrap_or_default();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfX,
                    profile: "PDF/X-6".to_string(),
                    conforms,
                    claimed,
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfua1" | "ua1" => {
                let profile = zpdf::pdfua::Profile::Ua1;
                let report = zpdf::pdfua::validate(&pdf, profile);
                let conforms = report.conforms();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfUa,
                    profile: "PDF/UA-1".to_string(),
                    conforms,
                    claimed: Vec::new(),
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            "pdfua2" | "ua2" => {
                let profile = zpdf::pdfua::Profile::Ua2;
                let report = zpdf::pdfua::validate(&pdf, profile);
                let conforms = report.conforms();
                Ok(crate::models::ConformanceReport {
                    family: crate::models::ConformanceFamily::PdfUa,
                    profile: "PDF/UA-2".to_string(),
                    conforms,
                    claimed: Vec::new(),
                    violations: report
                        .violations
                        .into_iter()
                        .map(|v| crate::models::PdfaViolation {
                            rule: v.rule.to_string(),
                            message: v.message,
                        })
                        .collect(),
                })
            }
            _ => Err(PdfError::OpenFailed(format!(
                "Unsupported conformance profile: '{profile_str}'"
            ))),
        }
    }

    pub fn verify_signature_trust(
        &self,
        doc_id: DocumentId,
        trust_anchors_bytes: &[u8],
    ) -> PdfResult<Vec<crate::models::SigTrustResult>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let custom_anchors;
        let anchors: &[zpdf::trust::TrustAnchor] = if trust_anchors_bytes.is_empty() {
            Self::cached_system_trust_anchors()
        } else {
            custom_anchors = zpdf::trust::parse_trust_anchors(trust_anchors_bytes);
            &custom_anchors
        };
        let sigs = doc.signatures();
        let mut results = Vec::new();
        for sig in sigs {
            let status = if let Some(ref cms) = sig.cms_blob {
                let chain_status = zpdf::trust::verify_certificate_chain(cms, anchors, None);
                match chain_status {
                    zpdf::trust::ChainStatus::Trusted(cns) => {
                        format!("Trusted: {}", cns.join(" -> "))
                    }
                    zpdf::trust::ChainStatus::Untrusted(msg) => format!("Untrusted: {msg}"),
                    zpdf::trust::ChainStatus::Unsupported(msg) => format!("Unsupported: {msg}"),
                }
            } else {
                "No CMS contents".to_string()
            };
            results.push(crate::models::SigTrustResult {
                field_name: sig.field_name.clone(),
                status,
            });
        }
        Ok(results)
    }

    /// Apply a cryptographic PKCS#8 digital signature from `cert_path` to the
    /// document identified by `doc_id`, writing the signed output to `output_path`.
    /// The `cert_path` should be a DER-encoded PKCS#8 private key file; the
    /// matching X.509 certificate DER must also be readable at `cert_path.der`.
    pub fn sign_with_certificate(
        &self,
        doc_id: DocumentId,
        cert_path: &str,
        output_path: &str,
    ) -> PdfResult<String> {
        self.sign_with_certificate_options(
            doc_id,
            cert_path,
            output_path,
            true,
            false,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sign_with_certificate_options(
        &self,
        doc_id: DocumentId,
        cert_path: &str,
        output_path: &str,
        visible: bool,
        pades: bool,
        reason: Option<&str>,
        location: Option<&str>,
        tsa_url: Option<&str>,
    ) -> PdfResult<String> {
        let path = self
            .paths
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;
        let doc_bytes = read_document_bytes_shared(path)?;
        let key_bytes = std::fs::read(cert_path).map_err(|e| PdfError::IoError(e.to_string()))?;
        let cert_der_path = std::path::Path::new(cert_path).with_extension("x509");
        let cert_der_bytes = std::fs::read(&cert_der_path).map_err(|e| {
            PdfError::IoError(format!(
                "the signing certificate is missing. Expected the X.509 DER certificate \
                 beside the private key at {}. ({e})",
                cert_der_path.display()
            ))
        })?;

        let key =
            SigningKey::from_pkcs8_der(&key_bytes).map_err(|e| PdfError::IoError(e.to_string()))?;
        let timestamp: Option<Box<dyn zpdf_writer::sign::TimestampRequester>> = tsa_url
            .filter(|u| !u.trim().is_empty())
            .map(|u| Box::new(UreqTimestampRequester::new(u.trim().to_string())) as _);
        let opts = SignatureOptions {
            reason: Some(reason.unwrap_or("Signed with PDFbull").to_string()),
            location: Some(
                location
                    .unwrap_or("PDFbull Desktop Application")
                    .to_string(),
            ),
            subfilter: if pades {
                zpdf_writer::SubFilter::EtsiCAdESDetached
            } else {
                zpdf_writer::SubFilter::AdbePkcs7Detached
            },
            appearance: if visible {
                Some(AppearanceSpec::default())
            } else {
                None
            },
            timestamp,
            ..SignatureOptions::default()
        };
        let pass = self.password_for_doc(doc_id);
        let writer = IncrementalWriter::from_shared_with_password(doc_bytes, pass)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        let signed_bytes = writer
            .sign(&cert_der_bytes, &key, &opts)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &signed_bytes)?;
        tracing::info!("Signed document {} -> {}", path, output_path);
        Ok(output_path.to_string())
    }
}
